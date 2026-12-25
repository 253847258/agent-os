// ais-policyd 的 RPC 服务端：把 `ApprovalGate` 以 JSON socket 服务暴露。
// 对齐 ais-agentd 的 rpc.rs 模板模式：`serve_rpc` 绑 socket、`dispatch` 按方法分发、
// `Arc<Mutex<...>>` 包有状态结构、方法名 camelCase、错误用 `ais_rpc::RpcError`。
//
// 已实现：checkBinding / verifyGrant / sufficient / now。
// 其中 verifyGrant / sufficient 是有状态（consumed_nonces），用 Arc<Mutex<ApprovalGate>> 共享。

use crate::{now_ms, ApprovalGate, ApprovalGrant, ApprovalRequest, VerifyError};
use ais_rpc::{serve, RpcError};
use std::sync::{Arc, Mutex};

/// 把 `ApprovalGate` 暴露在 `socket_path`。
/// 返回 `io::Error` 表示 socket 绑定失败；其余错误经 handler 转成 RPC 错误响应。
pub fn serve_rpc(gate: ApprovalGate, socket_path: &str) -> std::io::Result<()> {
    let gate = Arc::new(Mutex::new(gate));
    serve(socket_path, move |req| {
        let mut g = gate.lock().expect("gate lock");
        dispatch(&mut g, &req.method, &req.params)
    })
}

/// 方法分发：按 method 名路由到 ApprovalGate 的对应操作。
fn dispatch(
    g: &mut ApprovalGate,
    method: &str,
    params: &serde_json::Value,
) -> Result<serde_json::Value, RpcError> {
    match method {
        // M9-P5 actor 权限域（BOT 纵深防御）。
        "setActorBudget" => {
            let actor = str_field(params, "actor")?;
            let risk = match str_field(params, "risk")? {
                "L0" => ais_core::Risk::L0, "L1" => ais_core::Risk::L1,
                "L2" => ais_core::Risk::L2, "L3" => ais_core::Risk::L3,
                other => return Err(RpcError { code: "InvalidParams".into(), message: format!("未知风险：{other}") }),
            };
            g.set_actor_budget(actor, risk);
            Ok(serde_json::json!({ "ok": true }))
        }
        "checkActorRisk" => {
            let actor = str_field(params, "actor")?;
            let risk = match str_field(params, "risk")? {
                "L0" => ais_core::Risk::L0, "L1" => ais_core::Risk::L1,
                "L2" => ais_core::Risk::L2, "L3" => ais_core::Risk::L3,
                other => return Err(RpcError { code: "InvalidParams".into(), message: format!("未知风险：{other}") }),
            };
            match g.check_actor_risk(actor, risk) {
                Ok(()) => Ok(serde_json::json!({ "allowed": true })),
                Err(e) => Ok(serde_json::json!({ "allowed": false, "reason": format!("{e:?}") })),
            }
        }
        "checkBinding" => {
            let req = parse_request(params)?;
            let plan_hash = str_field(params, "planHash")?;
            let commands_hash = str_field(params, "commandsHash")?;
            let host_fp = str_field(params, "hostFingerprint")?;
            let ok = ApprovalGate::check_binding(&req, plan_hash, commands_hash, host_fp);
            Ok(serde_json::json!({ "binding": ok }))
        }
        "verifyGrant" => {
            let req = parse_request(params)?;
            let grant = parse_grant(params.get("grant").ok_or_else(|| RpcError {
                code: "InvalidParams".into(),
                message: "缺少 grant".into(),
            })?)?;
            let now = params
                .get("nowMs")
                .and_then(|v| v.as_u64())
                .unwrap_or_else(now_ms);
            g.verify_grant(&req, &grant, now)
                .map_err(verify_err)?;
            Ok(serde_json::json!({ "ok": true }))
        }
        "sufficient" => {
            let req = parse_request(params)?;
            let mut grants: Vec<ApprovalGrant> = Vec::new();
            if let Some(arr) = params.get("grants").and_then(|v| v.as_array()) {
                for item in arr {
                    grants.push(parse_grant(item)?);
                }
            }
            let refs: Vec<&ApprovalGrant> = grants.iter().collect();
            ApprovalGate::sufficient(&req, &refs).map_err(verify_err)?;
            Ok(serde_json::json!({ "sufficient": true }))
        }
        "now" => Ok(serde_json::json!({ "nowMs": now_ms() })),
        other => Err(RpcError {
            code: "MethodNotFound".into(),
            message: format!("未知方法：{other}"),
        }),
    }
}

/// 解析审批请求体。请求字段以嵌套的 `request` 对象传入。
fn parse_request(params: &serde_json::Value) -> Result<ApprovalRequest, RpcError> {
    let r = params.get("request").ok_or_else(|| RpcError {
        code: "InvalidParams".into(),
        message: "缺少 request".into(),
    })?;
    Ok(ApprovalRequest {
        id: str_field(r, "id")?.to_string(),
        task_id: str_field(r, "taskId")?.to_string(),
        plan_version: r
            .get("planVersion")
            .and_then(|v| v.as_u64())
            .unwrap_or(0) as u32,
        plan_hash: str_field(r, "planHash")?.to_string(),
        commands_hash: str_field(r, "commandsHash")?.to_string(),
        host_fingerprint: str_field(r, "hostFingerprint")?.to_string(),
        approvals_required: r
            .get("approvalsRequired")
            .and_then(|v| v.as_u64())
            .unwrap_or(1) as u8,
        created_at_ms: r.get("createdAtMs").and_then(|v| v.as_u64()).unwrap_or(0),
        expires_at_ms: r.get("expiresAtMs").and_then(|v| v.as_u64()).unwrap_or(0),
        nonce: str_field(r, "nonce")?.to_string(),
    })
}

/// 解析审批授予体（要么是 params 顶层的 grant，要么是 grants 数组里的元素）。
fn parse_grant(params: &serde_json::Value) -> Result<ApprovalGrant, RpcError> {
    Ok(ApprovalGrant {
        request_id: str_field(params, "requestId")?.to_string(),
        nonce: str_field(params, "nonce")?.to_string(),
        approver: str_field(params, "approver")?.to_string(),
        signed_at_ms: params
            .get("signedAtMs")
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        signature: str_field(params, "signature")?.to_string(),
    })
}

/// 从对象取值并转为字符串 slice，缺省返回 InvalidParams 错误。
fn str_field<'a>(obj: &'a serde_json::Value, key: &str) -> Result<&'a str, RpcError> {
    obj.get(key).and_then(|v| v.as_str()).ok_or_else(|| RpcError {
        code: "InvalidParams".into(),
        message: format!("缺少 {key}"),
    })
}

/// 把 `VerifyError` 转成 RPC 错误（code 用 Debug 名，方便客户端断言）。
fn verify_err(e: VerifyError) -> RpcError {
    RpcError {
        code: format!("{e:?}"),
        message: format!("{e:?}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn serve_gate(socket_path: &str) -> std::thread::JoinHandle<()> {
        let path = socket_path.to_string();
        std::thread::spawn(move || {
            let _ = serve_rpc(ApprovalGate::new(), &path);
        })
    }

    fn req_value(expires_ms: u64, required: u8) -> serde_json::Value {
        serde_json::json!({
            "id": "r1", "taskId": "t1", "planVersion": 1,
            "planHash": "ph", "commandsHash": "ch", "hostFingerprint": "fp",
            "approvalsRequired": required, "createdAtMs": 0,
            "expiresAtMs": expires_ms, "nonce": "n1"
        })
    }

    fn grant_value(approver: &str) -> serde_json::Value {
        serde_json::json!({
            "requestId": "r1", "nonce": "n1", "approver": approver,
            "signedAtMs": 0, "signature": "sig-0123456789abcdef"
        })
    }

    /// 端到端 roundtrip：起 socket → checkBinding 返回 true → verifyGrant 放行。
    #[test]
    fn check_binding_and_verify_grant_roundtrip() {
        let path = std::env::temp_dir().join(format!("ais-policyd-rpc-{}.sock", std::process::id()));
        let path_s = path.to_string_lossy().to_string();
        let _ = std::fs::remove_file(&path_s);

        let handle = serve_gate(&path_s);
        for _ in 0..100 {
            if std::path::Path::new(&path_s).exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        // checkBinding：请求哈希/命令哈希/主机指纹一致 → true。
        let binding = ais_rpc::call(&path_s, "checkBinding", serde_json::json!({
            "request": req_value(u64::MAX, 1),
            "planHash": "ph", "commandsHash": "ch", "hostFingerprint": "fp"
        }))
        .expect("checkBinding 应成功");
        assert_eq!(binding["binding"], true);

        // verifyGrant：合法授予（签名 >= 16、nonce 一致、未过期）→ 放行 ok。
        let verified = ais_rpc::call(&path_s, "verifyGrant", serde_json::json!({
            "request": req_value(u64::MAX, 1),
            "grant": grant_value("alice"),
            "nowMs": 50
        }))
        .expect("verifyGrant 应成功");
        assert_eq!(verified["ok"], true);

        let _ = handle;
        let _ = std::fs::remove_file(&path_s);
    }

    /// now 返回当前时间戳的 nowMs 字段。
    #[test]
    fn now_returns_now_ms() {
        let path = std::env::temp_dir().join(format!("ais-policyd-rpc-{}-now.sock", std::process::id()));
        let path_s = path.to_string_lossy().to_string();
        let _ = std::fs::remove_file(&path_s);
        let handle = serve_gate(&path_s);
        for _ in 0..100 {
            if std::path::Path::new(&path_s).exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let now = ais_rpc::call(&path_s, "now", serde_json::json!({})).expect("now 应成功");
        assert!(now["nowMs"].as_u64().is_some());
        let _ = handle;
        let _ = std::fs::remove_file(&path_s);
    }

    /// 未知方法返回 MethodNotFound 错误。
    #[test]
    fn unknown_method_returns_error() {
        let path = std::env::temp_dir().join(format!("ais-policyd-rpc-{}-unknown.sock", std::process::id()));
        let path_s = path.to_string_lossy().to_string();
        let _ = std::fs::remove_file(&path_s);
        let handle = serve_gate(&path_s);
        for _ in 0..100 {
            if std::path::Path::new(&path_s).exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let err = ais_rpc::call(&path_s, "noSuchMethod", serde_json::json!({})).expect_err("应返回错误");
        assert!(err.contains("MethodNotFound"), "实际: {err}");
        let _ = handle;
        let _ = std::fs::remove_file(&path_s);
    }

    /// verifyGrant 的 nonce 重放拒绝路径：二次提交应报 NonceReused 错误。
    #[test]
    fn verify_grant_nonce_replay_rejected() {
        let path = std::env::temp_dir().join(format!("ais-policyd-rpc-{}-replay.sock", std::process::id()));
        let path_s = path.to_string_lossy().to_string();
        let _ = std::fs::remove_file(&path_s);
        let handle = serve_gate(&path_s);
        for _ in 0..100 {
            if std::path::Path::new(&path_s).exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let body = serde_json::json!({
            "request": req_value(u64::MAX, 1),
            "grant": grant_value("alice"),
            "nowMs": 50
        });
        assert!(ais_rpc::call(&path_s, "verifyGrant", body.clone()).is_ok());
        let err = ais_rpc::call(&path_s, "verifyGrant", body).expect_err("二次提交应被拒");
        assert!(err.contains("NonceReused"), "实际: {err}");
        let _ = handle;
        let _ = std::fs::remove_file(&path_s);
    }
}