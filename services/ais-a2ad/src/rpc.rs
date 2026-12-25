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
            // 入站写操作：默认拒绝语义在 daemon.inbound 内。
            match d.inbound(from_agent, "sendTask", params.clone()) {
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
}