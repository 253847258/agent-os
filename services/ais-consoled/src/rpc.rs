// ais-consoled 的 RPC 服务端：把 JSON socket 协议接到 AuthorizationBroker。
// 对齐 ais-agentd 的 rpc.rs 模式（camelCase 方法名、ais_rpc::serve 绑 socket、
// Arc<Mutex<...>> 持有状态结构、错误用 ais_rpc::RpcError）。
//
// 已实现：issueToken / check / checkInject / checkEgress / revoke。

use crate::{AuthorizationBroker, AuthError, Capability, TokenRequest, check_egress};
use ais_rpc::{RpcError, serve};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// 把 `AuthorizationBroker` 以 RPC 服务暴露在 `socket_path`。
/// 返回 `io::Error` 表示 socket 绑定失败；其余错误经 handler 转成 RPC 错误响应。
pub fn serve_rpc(broker: AuthorizationBroker, socket_path: &str) -> std::io::Result<()> {
    let broker = Arc::new(Mutex::new(broker));
    serve(socket_path, move |req| {
        let mut b = broker.lock().expect("broker lock");
        dispatch(&mut b, &req.method, &req.params)
    })
}

/// 方法分发：按 method 名路由到 AuthorizationBroker 的对应操作。
fn dispatch(
    b: &mut AuthorizationBroker,
    method: &str,
    params: &serde_json::Value,
) -> Result<serde_json::Value, RpcError> {
    match method {
        "issueToken" => {
            let req = parse_token_request(params)?;
            match b.issue(req) {
                Ok(tok) => Ok(serde_json::json!({
                    "sessionId": tok.session_id,
                    "capabilities": tok.capabilities,
                    "expiresAt": tok.expires_at,
                    "nonce": tok.nonce,
                })),
                Err(e) => Err(auth_err(e)),
            }
        }
        "check" => {
            let session_id = str_param(params, "sessionId")?;
            let cap = capability_param(params, "capability")?;
            let nonce = str_param(params, "nonce")?;
            match b.check(session_id, cap, nonce) {
                Ok(()) => Ok(serde_json::json!({ "allowed": true })),
                Err(e) => Err(auth_err(e)),
            }
        }
        "checkInject" => {
            let session_id = str_param(params, "sessionId")?;
            let nonce = str_param(params, "nonce")?;
            match b.check_inject(session_id, nonce) {
                Ok(()) => Ok(serde_json::json!({ "allowed": true })),
                Err(e) => Err(auth_err(e)),
            }
        }
        "checkEgress" => {
            let target = str_param(params, "target")?;
            let allowlist = params
                .get("allowlist")
                .and_then(|v| v.as_array())
                .map(|arr| {
                    arr.iter()
                        .filter_map(|v| v.as_str())
                        .collect::<Vec<&str>>()
                })
                .unwrap_or_default();
            let allowed = check_egress(target, &allowlist);
            Ok(serde_json::json!({ "allowed": allowed }))
        }
        "revoke" => {
            let session_id = str_param(params, "sessionId")?;
            b.revoke(session_id);
            Ok(serde_json::json!({ "ok": true }))
        }
        other => Err(RpcError { code: "MethodNotFound".into(), message: format!("未知方法：{other}") }),
    }
}

/// 解析 `TokenRequest`：`sessionId` / `capabilities`（字符串能力名数组）/
/// `ttlMs`（毫秒） / `nonce`。
fn parse_token_request(params: &serde_json::Value) -> Result<TokenRequest, RpcError> {
    let session_id = str_param(params, "sessionId")?.to_string();
    let nonce = str_param(params, "nonce")?.to_string();

    let capabilities = params
        .get("capabilities")
        .and_then(|v| v.as_array())
        .ok_or_else(|| RpcError {
            code: "InvalidParams".into(),
            message: "缺少 capabilities 数组".into(),
        })?
        .iter()
        .map(|v| {
            let name = v.as_str().ok_or_else(|| RpcError {
                code: "InvalidParams".into(),
                message: "capabilities 必须是字符串数组".into(),
            })?;
            parse_capability(name)
        })
        .collect::<Result<Vec<Capability>, RpcError>>()?;

    // ttlMs（毫秒）；缺省 60s。
    let ttl_ms = params.get("ttlMs").and_then(|v| v.as_u64()).unwrap_or(60_000);
    let ttl = Duration::from_millis(ttl_ms);

    Ok(TokenRequest { session_id, capabilities, ttl, nonce })
}

/// 解析单个能力名（camelCase），未知则报 InvalidParams。
fn parse_capability(name: &str) -> Result<Capability, RpcError> {
    match name {
        "screenCapture" | "ScreenCapture" => Ok(Capability::ScreenCapture),
        "inputInject" | "InputInject" => Ok(Capability::InputInject),
        "clipboardRead" | "ClipboardRead" => Ok(Capability::ClipboardRead),
        other => Err(RpcError {
            code: "InvalidParams".into(),
            message: format!("未知能力：{other}"),
        }),
    }
}

/// 从 `params` 取 capability 字段并解析（供 `check` 使用）。
fn capability_param(params: &serde_json::Value, key: &str) -> Result<Capability, RpcError> {
    let name = params.get(key).and_then(|v| v.as_str()).ok_or_else(|| RpcError {
        code: "InvalidParams".into(),
        message: format!("缺少 {key}"),
    })?;
    parse_capability(name)
}

/// 从 `params` 取必填字符串字段。
fn str_param<'a>(params: &'a serde_json::Value, key: &str) -> Result<&'a str, RpcError> {
    params.get(key).and_then(|v| v.as_str()).ok_or_else(|| RpcError {
        code: "InvalidParams".into(),
        message: format!("缺少 {key}"),
    })
}

/// 把 `AuthError` 映射为 RPC 错误：code 用枚举短名，message 用 Display。
fn auth_err(e: AuthError) -> RpcError {
    let code = match e {
        AuthError::UnknownSession => "UnknownSession",
        AuthError::Expired => "Expired",
        AuthError::Forbidden(_) => "Forbidden",
        AuthError::InvalidTtl => "InvalidTtl",
        AuthError::NonceConflict => "NonceConflict",
        AuthError::InvalidNonce => "InvalidNonce",
    };
    RpcError { code: code.into(), message: e.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 端到端 roundtrip：issue 一个 token → check 放行。
    #[test]
    fn issue_then_check_roundtrip() {
        let path = std::env::temp_dir().join(format!("ais-consoled-rpc-{}.sock", std::process::id()));
        let path_s = path.to_string_lossy().to_string();
        let _ = std::fs::remove_file(&path_s);

        let serve_path = path_s.clone();
        let handle = std::thread::spawn(move || {
            let broker = AuthorizationBroker::new();
            let _ = serve_rpc(broker, &serve_path);
        });
        // 等 socket 就绪。
        for _ in 0..100 {
            if std::path::Path::new(&path_s).exists() { break; }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        // issueToken：授权屏幕捕获，nonce "nonce-r1"。
        let issued = ais_rpc::call(&path_s, "issueToken", serde_json::json!({
            "sessionId": "sess-r1",
            "capabilities": ["screenCapture"],
            "ttlMs": 60000,
            "nonce": "nonce-r1"
        })).expect("issueToken 应成功");
        assert_eq!(issued["sessionId"], "sess-r1");
        assert_eq!(issued["nonce"], "nonce-r1");
        let capabilities = issued["capabilities"].as_u64().expect("capabilities 为掩码数值");
        // bit_index 0 → 掩码位 0 置位。
        assert_eq!(capabilities & 1, 1);

        // check：屏幕捕获放行。
        let check = ais_rpc::call(&path_s, "check", serde_json::json!({
            "sessionId": "sess-r1",
            "capability": "screenCapture",
            "nonce": "nonce-r1"
        })).expect("check 应成功");
        assert_eq!(check["allowed"], true);

        // checkInject：未授权注入 → 默认拒绝（错误，code=Forbidden）。
        let inj = ais_rpc::call(&path_s, "checkInject", serde_json::json!({
            "sessionId": "sess-r1",
            "nonce": "nonce-r1"
        })).expect_err("未授权注入应返回错误");
        assert!(inj.contains("Forbidden"), "实际: {inj}");

        // revoke 后 check 应报 UnknownSession。
        ais_rpc::call(&path_s, "revoke", serde_json::json!({ "sessionId": "sess-r1" }))
            .expect("revoke 应成功");
        let after = ais_rpc::call(&path_s, "check", serde_json::json!({
            "sessionId": "sess-r1",
            "capability": "screenCapture",
            "nonce": "nonce-r1"
        })).expect_err("已回收会话应报错");
        assert!(after.contains("UnknownSession"), "实际: {after}");

        let _ = handle;
        let _ = std::fs::remove_file(&path_s);
    }

    /// checkEgress：命中白名单放行、未命中默认拒绝。
    #[test]
    fn check_egress_roundtrip() {
        let path = std::env::temp_dir().join(format!("ais-consoled-rpc-{}-egress.sock", std::process::id()));
        let path_s = path.to_string_lossy().to_string();
        let _ = std::fs::remove_file(&path_s);
        let serve_path = path_s.clone();
        let handle = std::thread::spawn(move || {
            let broker = AuthorizationBroker::new();
            let _ = serve_rpc(broker, &serve_path);
        });
        for _ in 0..100 {
            if std::path::Path::new(&path_s).exists() { break; }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        let allowed = ais_rpc::call(&path_s, "checkEgress", serde_json::json!({
            "target": "api.example.com",
            "allowlist": ["api.example.com", "cdn.example.com:443"]
        })).expect("checkEgress 应成功");
        assert_eq!(allowed["allowed"], true);

        let denied = ais_rpc::call(&path_s, "checkEgress", serde_json::json!({
            "target": "evil.example.net",
            "allowlist": ["api.example.com"]
        })).expect("checkEgress 应成功");
        assert_eq!(denied["allowed"], false);

        let _ = handle;
        let _ = std::fs::remove_file(&path_s);
    }

    /// 未知方法返回 MethodNotFound 错误。
    #[test]
    fn unknown_method_returns_error() {
        let path = std::env::temp_dir().join(format!("ais-consoled-rpc-{}-unknown.sock", std::process::id()));
        let path_s = path.to_string_lossy().to_string();
        let _ = std::fs::remove_file(&path_s);
        let serve_path = path_s.clone();
        let handle = std::thread::spawn(move || {
            let broker = AuthorizationBroker::new();
            let _ = serve_rpc(broker, &serve_path);
        });
        for _ in 0..100 {
            if std::path::Path::new(&path_s).exists() { break; }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let err = ais_rpc::call(&path_s, "noSuchMethod", serde_json::json!({})).expect_err("应返回错误");
        assert!(err.contains("MethodNotFound"), "实际: {err}");
        let _ = handle;
        let _ = std::fs::remove_file(&path_s);
    }
}
