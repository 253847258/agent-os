// ais-sshguard 的 RPC 服务端：把 CommandGuard 以 JSON socket 暴露。
//
// 方法（SSH 会话层 / consoled 调用）：
//   openSession(sessionId) -> ok
//   closeSession(sessionId) -> ok
//   checkCommand(sessionId, seq, command) -> { decision, approvalId?, risk }
//   approveCommand(approvalId) -> { status }
//   denyCommand(approvalId) -> { status }
//   getPending() -> { items: [...] }
//   getRecords() -> { items: [...] }   # 审计流（含直通的 L0）

use crate::{classify, CommandGuard, Decision};
use ais_rpc::{RpcError, serve};
use std::sync::{Arc, Mutex};

pub fn serve_rpc(guard: CommandGuard, socket_path: &str) -> std::io::Result<()> {
    let guard = Arc::new(Mutex::new(guard));
    serve(socket_path, move |req| {
        let mut g = guard.lock().expect("sshguard lock");
        dispatch(&mut g, &req.method, &req.params)
    })
}

fn dispatch(
    g: &mut CommandGuard,
    method: &str,
    params: &serde_json::Value,
) -> Result<serde_json::Value, RpcError> {
    fn str_param<'a>(params: &'a serde_json::Value, key: &str) -> Result<&'a str, RpcError> {
        params.get(key).and_then(|v| v.as_str()).ok_or_else(|| RpcError {
            code: "InvalidParams".into(),
            message: format!("缺少 {key}"),
        })
    }
    match method {
        "openSession" => {
            let id = str_param(params, "sessionId")?;
            g.open_session(id);
            Ok(serde_json::json!({ "ok": true }))
        }
        "closeSession" => {
            let id = str_param(params, "sessionId")?;
            g.close_session(id);
            Ok(serde_json::json!({ "ok": true }))
        }
        "checkCommand" => {
            let session = str_param(params, "sessionId")?;
            let seq = params.get("seq").and_then(|v| v.as_u64()).ok_or_else(|| RpcError {
                code: "InvalidParams".into(),
                message: "缺少 seq".into(),
            })?;
            let command = str_param(params, "command")?;
            let decision = g.check_command(session, seq, command);
            let risk = classify(command);
            Ok(match decision {
                Decision::Allowed => serde_json::json!({
                    "decision": "allowed", "risk": risk_name(risk),
                }),
                Decision::Pending { approval_id } => serde_json::json!({
                    "decision": "pending", "risk": risk_name(risk), "approvalId": approval_id,
                }),
                Decision::Approved => serde_json::json!({ "decision": "approved", "risk": risk_name(risk) }),
                Decision::Denied => serde_json::json!({ "decision": "denied", "risk": risk_name(risk) }),
            })
        }
        "approveCommand" => {
            let approval_id = str_param(params, "approvalId")?;
            Ok(match g.approve(approval_id) {
                Decision::Approved => serde_json::json!({ "status": "approved" }),
                Decision::Denied => {
                    return Err(RpcError { code: "Denied".into(), message: "会话已关闭或已驳回，不可批准".into() })
                }
                other => return Err(RpcError { code: "InvalidState".into(), message: format!("不可批准：{other:?}") }),
            })
        }
        "denyCommand" => {
            let approval_id = str_param(params, "approvalId")?;
            g.deny(approval_id);
            Ok(serde_json::json!({ "status": "denied" }))
        }
        "getPending" => {
            let items: Vec<_> = g
                .pending()
                .iter()
                .map(|c| {
                    serde_json::json!({
                        "approvalId": c.approval_id,
                        "sessionId": c.session_id,
                        "seq": c.seq,
                        "command": c.command,
                        "risk": risk_name(c.risk),
                    })
                })
                .collect();
            Ok(serde_json::json!({ "items": items }))
        }
        "getRecords" => {
            let items: Vec<_> = g
                .records()
                .iter()
                .map(|c| {
                    serde_json::json!({
                        "approvalId": c.approval_id,
                        "sessionId": c.session_id,
                        "seq": c.seq,
                        "command": c.command,
                        "risk": risk_name(c.risk),
                        "decision": decision_name(&c.decision),
                    })
                })
                .collect();
            Ok(serde_json::json!({ "items": items }))
        }
        other => Err(RpcError { code: "MethodNotFound".into(), message: format!("未知方法：{other}") }),
    }
}

fn risk_name(r: ais_core::Risk) -> &'static str {
    match r {
        ais_core::Risk::L0 => "L0",
        ais_core::Risk::L1 => "L1",
        ais_core::Risk::L2 => "L2",
        ais_core::Risk::L3 => "L3",
    }
}

fn decision_name(d: &Decision) -> &'static str {
    match d {
        Decision::Allowed => "allowed",
        Decision::Pending { .. } => "pending",
        Decision::Approved => "approved",
        Decision::Denied => "denied",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 端到端：socket 服务端 + 客户端命令审批流。
    #[test]
    fn command_approval_roundtrip() {
        let path = std::env::temp_dir().join(format!("ais-sshguard-{}.sock", std::process::id()));
        let path_s = path.to_string_lossy().to_string();
        let _ = std::fs::remove_file(&path_s);

        let serve_path = path_s.clone();
        let handle = std::thread::spawn(move || {
            let _ = serve_rpc(CommandGuard::new(), &serve_path);
        });
        for _ in 0..100 {
            if std::path::Path::new(&path_s).exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        // 开会话 + 只读命令直通。
        ais_rpc::call(&path_s, "openSession", serde_json::json!({ "sessionId": "s1" })).unwrap();
        let r = ais_rpc::call(&path_s, "checkCommand", serde_json::json!({"sessionId": "s1", "seq": 1, "command": "ls /tmp"})).unwrap();
        assert_eq!(r["decision"], "allowed");

        // 写命令 → pending。
        let r = ais_rpc::call(&path_s, "checkCommand", serde_json::json!({"sessionId": "s1", "seq": 2, "command": "systemctl restart nginx"})).unwrap();
        assert_eq!(r["decision"], "pending");
        assert_eq!(r["risk"], "L2");
        let approval_id = r["approvalId"].as_str().unwrap().to_string();

        // 批准。
        let r = ais_rpc::call(&path_s, "approveCommand", serde_json::json!({"approvalId": approval_id})).unwrap();
        assert_eq!(r["status"], "approved");

        // 审计流含全部（allowed + approved）。
        let records = ais_rpc::call(&path_s, "getRecords", serde_json::json!({})).unwrap();
        assert_eq!(records["items"].as_array().unwrap().len(), 2);

        let _ = handle;
        let _ = std::fs::remove_file(&path_s);
    }
}