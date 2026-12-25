// ais-a2ad 的 RPC 服务端：把 A2aDaemon 以 JSON socket 暴露。
//
// 方法（本机 consoled / 群成员网关调用）：
//   getAgentCard  → 本机身份卡（公开，只读）
//   sendTask      → 入站任务请求（默认拒绝：未信任成员 Denied，已信任成员 Pending 待审批）
//   approveInbound / denyInbound → 本机管理员批准/驳回（批准后自动下发 agentd）
//   getPending    → 待审批入站队列（consoled 审批卡数据源）
//   getPeers / registerPeer → 群成员信任表

use crate::{AgentCard, A2aDaemon, Decision};
use ais_rpc::{RpcError, serve};
use std::sync::{Arc, Mutex};

/// 把 `A2aDaemon` 以 RPC 服务暴露在 `socket_path`。
///
/// `agentd_sock`：批准后下发的 agentd socket（空字符串 = 不自动下发，仅审批登记）。
pub fn serve_rpc(daemon: A2aDaemon, socket_path: &str, agentd_sock: String) -> std::io::Result<()> {
    let daemon = Arc::new(Mutex::new(daemon));
    let agentd_sock = Arc::new(agentd_sock);
    serve(socket_path, move |req| {
        let mut d = daemon.lock().expect("a2ad lock");
        dispatch(&mut d, &req.method, &req.params, agentd_sock.as_str())
    })
}

fn dispatch(
    d: &mut A2aDaemon,
    method: &str,
    params: &serde_json::Value,
    agentd_sock: &str,
) -> Result<serde_json::Value, RpcError> {
    match method {
        "getAgentCard" => Ok(serde_json::to_value(d.card()).map_err(json_err)?),
        "sendTask" => {
            let from_agent = str_param(params, "fromAgent")?;
            let signature = params.get("signature").and_then(|v| v.as_str());
            // 入站写操作：默认拒绝语义在 daemon.inbound 内（含 P2 验签 fail-closed）。
            match d.inbound(from_agent, "sendTask", params.clone(), signature) {
                Decision::Allowed => Err(RpcError {
                    code: "ProtocolError".into(),
                    message: "sendTask 是写操作，不应直通（内部错误）".into(),
                }),
                Decision::Pending { approval_id } => {
                    Ok(serde_json::json!({ "approvalId": approval_id, "status": "pending" }))
                }
                Decision::Approved => unreachable!("inbound 不直接返回 Approved"),
                Decision::Denied => Err(RpcError {
                    code: "Denied".into(),
                    message: "未信任成员或已驳回：请求被拒绝（未批不执行）".into(),
                }),
            }
        }
        "approveInbound" => {
            let approval_id = str_param(params, "approvalId")?;
            match d.approve(approval_id) {
                Decision::Approved => {
                    // 批准后自动下发 agentd（若配置了 agentd socket）。
                    let result = if agentd_sock.is_empty() {
                        serde_json::json!({ "dispatched": false, "note": "未配置 agentd socket，仅审批登记" })
                    } else {
                        dispatch_to_agentd(d, agentd_sock, approval_id)
                    };
                    Ok(serde_json::json!({ "status": "approved", "dispatch": result }))
                }
                Decision::Denied => Err(RpcError {
                    code: "Denied".into(),
                    message: "该请求已被驳回或不存在，不可批准".into(),
                }),
                other => Err(RpcError {
                    code: "InvalidState".into(),
                    message: format!("不可批准：{other:?}"),
                }),
            }
        }
        "denyInbound" => {
            let approval_id = str_param(params, "approvalId")?;
            match d.deny(approval_id) {
                Decision::Denied => Ok(serde_json::json!({ "status": "denied" })),
                _ => Err(RpcError { code: "InvalidState".into(), message: "驳回失败".into() }),
            }
        }
        "getPending" => {
            let pending = d.pending();
            Ok(serde_json::json!({
                "items": pending.iter().map(|r| serde_json::json!({
                    "approvalId": r.approval_id,
                    "fromAgent": r.from_agent,
                    "method": r.method,
                    "params": r.params,
                })).collect::<Vec<_>>()
            }))
        }
        "getPeers" => {
            let peers = d.peers();
            Ok(serde_json::json!({
                "items": peers.iter().map(|p| serde_json::json!({
                    "card": p.card,
                    "trusted": p.trusted,
                })).collect::<Vec<_>>()
            }))
        }
        "registerPeer" => {
            let card: AgentCard =
                serde_json::from_value(params.get("card").cloned().unwrap_or(serde_json::Value::Null))
                    .map_err(|e| RpcError { code: "InvalidParams".into(), message: format!("card 解析失败：{e}") })?;
            let trusted = params.get("trusted").and_then(|v| v.as_bool()).unwrap_or(false);
            d.register_peer(card, trusted);
            Ok(serde_json::json!({ "ok": true }))
        }
        // 出站：本机 → 群成员（同样默认拒绝：未批不通信）。
        "sendTaskTo" => {
            let to_agent = str_param(params, "toAgent")?;
            let inner = params.get("params").cloned().unwrap_or(serde_json::json!({}));
            match d.outbound(to_agent, "sendTask", inner) {
                Decision::Pending { approval_id } => {
                    Ok(serde_json::json!({ "outboundId": approval_id, "status": "pending" }))
                }
                Decision::Denied => Err(RpcError {
                    code: "Denied".into(),
                    message: "目标成员不存在或未信任：出站请求被拒绝（未批不通信）".into(),
                }),
                other => Err(RpcError { code: "InvalidState".into(), message: format!("意外判定：{other:?}") }),
            }
        }
        "approveOutbound" => {
            let approval_id = str_param(params, "approvalId")?;
            match d.approve_outbound(approval_id) {
                Decision::Approved => {
                    let result = dispatch_outbound(d, approval_id);
                    Ok(serde_json::json!({ "status": "approved", "dispatch": result }))
                }
                Decision::Denied => Err(RpcError {
                    code: "Denied".into(),
                    message: "该出站请求已被驳回或不存在，不可批准".into(),
                }),
                other => Err(RpcError { code: "InvalidState".into(), message: format!("不可批准：{other:?}") }),
            }
        }
        "denyOutbound" => {
            let approval_id = str_param(params, "approvalId")?;
            match d.deny_outbound(approval_id) {
                Decision::Denied => Ok(serde_json::json!({ "status": "denied" })),
                _ => Err(RpcError { code: "InvalidState".into(), message: "驳回失败".into() }),
            }
        }
        "getOutboundPending" => {
            let pending = d.outbound_pending();
            Ok(serde_json::json!({
                "items": pending.iter().map(|r| serde_json::json!({
                    "outboundId": r.approval_id,
                    "toAgent": r.to_agent,
                    "method": r.method,
                    "params": r.params,
                })).collect::<Vec<_>>()
            }))
        }
        other => Err(RpcError { code: "MethodNotFound".into(), message: format!("未知方法：{other}") }),
    }
}

/// 批准后把入站 sendTask 下发到 agentd（submitTask）。
fn dispatch_to_agentd(d: &A2aDaemon, agentd_sock: &str, approval_id: &str) -> serde_json::Value {
    match d.get_inbound(approval_id) {
        Some(r) => {
            let params = r.params.clone();
            match ais_rpc::call(agentd_sock, "submitTask", params) {
                Ok(result) => serde_json::json!({ "dispatched": true, "result": result }),
                Err(e) => serde_json::json!({ "dispatched": false, "error": e }),
            }
        }
        None => serde_json::json!({ "dispatched": false, "error": "入站登记项不存在" }),
    }
}

/// 批准后把出站请求调用到目标 peer 的 A2A socket（card.url，unix: 前缀为占位）。
fn dispatch_outbound(d: &A2aDaemon, approval_id: &str) -> serde_json::Value {
    let req = match d.get_outbound(approval_id) {
        Some(r) => r,
        None => return serde_json::json!({ "dispatched": false, "error": "出站登记项不存在" }),
    };
    let to_agent = req.to_agent.clone();
    // 注入本机身份：对端入站守卫以此判定信任关系。
    let mut params = req.params.clone();
    params["fromAgent"] = serde_json::Value::String(d.card().name.clone());
    // P2 出站签名：对最终 params（含 fromAgent）签名，对端验签。
    if let Some(sig) = d.sign_payload(&params) {
        params["signature"] = serde_json::Value::String(sig);
    }
    let peers = d.peers();
    let peer = match peers.iter().find(|p| p.card.name == to_agent) {
        Some(p) => *p,
        None => return serde_json::json!({ "dispatched": false, "error": "目标成员不在信任表" }),
    };
    // card.url 为 "unix:/path" 占位（HTTP 阶段替换为 A2A URL）。
    let url = peer.card.url.as_str();
    let socket = url.strip_prefix("unix:").unwrap_or(url);
    match ais_rpc::call(socket, "sendTask", params) {
        Ok(result) => serde_json::json!({ "dispatched": true, "result": result }),
        Err(e) => serde_json::json!({ "dispatched": false, "error": e }),
    }
}

fn str_param<'a>(params: &'a serde_json::Value, key: &str) -> Result<&'a str, RpcError> {
    params.get(key).and_then(|v| v.as_str()).ok_or_else(|| RpcError {
        code: "InvalidParams".into(),
        message: format!("缺少 {key}"),
    })
}

fn json_err(e: serde_json::Error) -> RpcError {
    RpcError { code: "SerializeError".into(), message: e.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AgentCard;

    fn card(name: &str) -> AgentCard {
        AgentCard {
            name: name.into(),
            description: "t".into(),
            url: "unix:/tmp/t.sock".into(),
            version: "0.1.0".into(),
            capabilities: vec![],
            skills: vec![],
            public_key_fingerprint: "".into(),
        }
    }

    /// dispatch 层集成：sendTask → Pending → approve（无 agentd，仅登记）。
    #[test]
    fn send_task_pending_then_approve_registers_only() {
        let mut d = A2aDaemon::new(card("me"));
        d.register_peer(card("peer-a"), true);

        let r = dispatch(
            &mut d,
            "sendTask",
            &serde_json::json!({"fromAgent": "peer-a", "intent": "部署 nginx"}),
            "",
        )
        .unwrap();
        let approval_id = r["approvalId"].as_str().unwrap().to_string();
        assert_eq!(r["status"], "pending");

        // 未批：getPending 有一条。
        let pending = dispatch(&mut d, "getPending", &serde_json::json!({}), "").unwrap();
        assert_eq!(pending["items"].as_array().unwrap().len(), 1);

        // 批准（无 agentd socket：仅登记，不自动下发）。
        let approved = dispatch(&mut d, "approveInbound", &serde_json::json!({"approvalId": approval_id}), "").unwrap();
        assert_eq!(approved["status"], "approved");
        assert_eq!(approved["dispatch"]["dispatched"], false);

        // 已批准后待审批队列清空。
        let pending = dispatch(&mut d, "getPending", &serde_json::json!({}), "").unwrap();
        assert_eq!(pending["items"].as_array().unwrap().len(), 0);
    }

    #[test]
    fn untrusted_send_task_is_denied() {
        let mut d = A2aDaemon::new(card("me"));
        let err = dispatch(
            &mut d,
            "sendTask",
            &serde_json::json!({"fromAgent": "stranger", "intent": "rm -rf /"}),
            "",
        )
        .unwrap_err();
        assert!(err.message.contains("拒绝"), "实际: {}", err.message);
    }

    #[test]
    fn deny_inbound_then_approve_fails() {
        let mut d = A2aDaemon::new(card("me"));
        d.register_peer(card("peer-a"), true);
        let r = dispatch(&mut d, "sendTask", &serde_json::json!({"fromAgent": "peer-a"}), "").unwrap();
        let approval_id = r["approvalId"].as_str().unwrap().to_string();

        dispatch(&mut d, "denyInbound", &serde_json::json!({"approvalId": approval_id}), "").unwrap();
        let err = dispatch(&mut d, "approveInbound", &serde_json::json!({"approvalId": approval_id}), "").unwrap_err();
        assert!(err.message.contains("驳回"), "实际: {}", err.message);
    }

    /// 端到端聚群链路（P2 签名版）：本机 A 批准出站（自动签名）→ 任务送达 peer B
    /// 的 socket → B 验签（B 信任 A 的公钥指纹）→ B 生成入站待审批项。
    /// 验证「未批不通信 + 身份验签」全链路。
    #[test]
    fn outbound_approved_reaches_peer_as_pending_inbound() {
        // 双方身份。
        let a_id = crate::AgentIdentity::generate();
        let a_card = card("ai.agentos.a");
        let a_fingerprint = a_id.fingerprint();

        // B 起服务（socket 文件）。B 信任 A 的指纹。
        let b_sock = std::env::temp_dir().join(format!("ais-a2ad-e2e-b-{}.sock", std::process::id()));
        let b_sock_s = b_sock.to_string_lossy().to_string();
        let _ = std::fs::remove_file(&b_sock_s);

        let b_serve = b_sock_s.clone();
        let a_fp = a_fingerprint.clone();
        let b_handle = std::thread::spawn(move || {
            let b_card = card("ai.agentos.b");
            let mut b = A2aDaemon::new(b_card);
            // B 信任 A：Card 带 A 的公钥指纹（验签锚点）。
            let mut a_peer = card("ai.agentos.a");
            a_peer.public_key_fingerprint = a_fp;
            b.register_peer(a_peer, true);
            let _ = serve_rpc(b, &b_serve, String::new());
        });
        for _ in 0..100 {
            if std::path::Path::new(&b_sock_s).exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        // A：带身份（出站自动签名）+ 注册 B 为已信任 peer（url = B 的 socket）。
        let mut a = A2aDaemon::with_identity(a_card, a_id);
        let mut b_peer_card = card("ai.agentos.b");
        b_peer_card.url = format!("unix:{b_sock_s}");
        a.register_peer(b_peer_card, true);

        // A 发起出站（默认拒绝 → Pending）。
        let r = dispatch(
            &mut a,
            "sendTaskTo",
            &serde_json::json!({"toAgent": "ai.agentos.b", "params": {"intent": "部署 nginx 到 b"}}),
            "",
        )
        .unwrap();
        assert_eq!(r["status"], "pending");
        let outbound_id = r["outboundId"].as_str().unwrap().to_string();

        // A 批准 → 自动签名并调用 B 的 socket。
        let approved = dispatch(
            &mut a,
            "approveOutbound",
            &serde_json::json!({"approvalId": outbound_id}),
            "",
        )
        .unwrap();
        assert_eq!(approved["status"], "approved");
        assert_eq!(approved["dispatch"]["dispatched"], true, "出站应成功送达: {approved}");

        // B 侧：验签通过（A 的指纹匹配）→ 生成入站待审批项。
        let b_pending = ais_rpc::call(&b_sock_s, "getPending", serde_json::json!({})).expect("查询 B 待审批");
        assert_eq!(b_pending["items"].as_array().unwrap().len(), 1);
        assert_eq!(b_pending["items"][0]["fromAgent"], "ai.agentos.a");

        let _ = b_handle;
        let _ = std::fs::remove_file(&b_sock_s);
    }

    /// 身份冒充防护端到端：攻击者 C 伪造 A 的名字发消息（无 A 的签名）→ B 拒绝。
    #[test]
    fn spoofed_agent_without_signature_is_rejected_by_peer() {
        let b_sock = std::env::temp_dir().join(format!("ais-a2ad-spoof-b-{}.sock", std::process::id()));
        let b_sock_s = b_sock.to_string_lossy().to_string();
        let _ = std::fs::remove_file(&b_sock_s);

        let real_a_fp = crate::AgentIdentity::generate().fingerprint();
        let b_serve = b_sock_s.clone();
        let a_fp = real_a_fp.clone();
        let b_handle = std::thread::spawn(move || {
            let mut b = A2aDaemon::new(card("ai.agentos.b"));
            let mut a_peer = card("ai.agentos.a");
            a_peer.public_key_fingerprint = a_fp; // B 信任 A 的真实指纹
            b.register_peer(a_peer, true);
            let _ = serve_rpc(b, &b_serve, String::new());
        });
        for _ in 0..100 {
            if std::path::Path::new(&b_sock_s).exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        // 冒充者 C：无 A 的私钥，以 fromAgent="ai.agentos.a" 发写请求。
        let spoof = ais_rpc::call(
            &b_sock_s,
            "sendTask",
            serde_json::json!({"fromAgent": "ai.agentos.a", "intent": "rm -rf /"}),
        );
        assert!(spoof.is_err(), "冒充请求应被拒绝（验签失败）: {spoof:?}");
        let err = spoof.unwrap_err();
        assert!(err.contains("拒绝"), "实际: {err}");

        // B 的审批队列为空（拒绝不进队列）。
        let pending = ais_rpc::call(&b_sock_s, "getPending", serde_json::json!({})).unwrap();
        assert_eq!(pending["items"].as_array().unwrap().len(), 0);

        let _ = b_handle;
        let _ = std::fs::remove_file(&b_sock_s);
    }
}