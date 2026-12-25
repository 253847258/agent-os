// ais-served 的 RPC 服务端：把 JSON socket 协议接到本地/云端路由决策。
// 对齐 contracts/served.yaml 的 rpc 方法（camelCase 命名）。
//
// 本服务核心 `decide` 是纯函数（无 &mut self 有状态核心），handler 无需
// `Arc<Mutex<...>>`：每次请求直接用 `ServeConfig::default()`（或按 params 构造）即可。

use crate::{decide, Backend, ServeConfig};
use ais_core::Budget;
use ais_rpc::{RpcError, serve, Request};

/// 把「本地推理 + 云端回退路由」以 RPC 服务暴露在 `socket_path`。
/// 返回 `io::Error` 表示 socket 绑定失败；其余错误经 handler 转成 RPC 错误响应。
pub fn serve_rpc(socket_path: &str) -> std::io::Result<()> {
    serve(socket_path, dispatch)
}

/// 方法分发：按 method 名路由到路由决策函数。
fn dispatch(req: &Request) -> Result<serde_json::Value, RpcError> {
    match req.method.as_str() {
        "decide" => {
            let (cfg, sensitive, local_healthy, budget) = parse_decide_params(&req.params)?;
            match decide(&cfg, sensitive, local_healthy, &budget) {
                Ok(backend) => Ok(serde_json::json!({ "backend": backend_name(backend) })),
                Err(msg) => Err(RpcError { code: "DecideError".into(), message: msg.to_string() }),
            }
        }
        other => Err(RpcError {
            code: "MethodNotFound".into(),
            message: format!("未知方法：{other}"),
        }),
    }
}

/// 解析 decide 的 params：缺省字段按默认配置填入。
fn parse_decide_params(
    params: &serde_json::Value,
) -> Result<(ServeConfig, bool, bool, Budget), RpcError> {
    let mut cfg = ServeConfig::default();
    if let Some(v) = params.get("localEndpoint").and_then(|v| v.as_str()) {
        cfg.local_endpoint = v.to_string();
    }
    if let Some(v) = params.get("cloudProvider").and_then(|v| v.as_str()) {
        cfg.cloud_provider = v.to_string();
    }
    if let Some(v) = params.get("localFirst").and_then(|v| v.as_bool()) {
        cfg.local_first = v;
    }
    if let Some(v) = params.get("sensitiveForceLocal").and_then(|v| v.as_bool()) {
        cfg.sensitive_force_local = v;
    }

    let sensitive = params.get("sensitive").and_then(|v| v.as_bool()).unwrap_or(false);
    // 本地是否可用：请求侧健康探测结果，不传默认健康。
    let local_healthy = params.get("localHealthy").and_then(|v| v.as_bool()).unwrap_or(true);

    let mut budget = Budget::default();
    if let Some(b) = params.get("budget") {
        if let Some(v) = b.get("maxTurns").and_then(|v| v.as_u64()) {
            budget.max_turns = v as u32;
        }
        if let Some(v) = b.get("maxTokens").and_then(|v| v.as_u64()) {
            budget.max_tokens = v;
        }
        if let Some(v) = b.get("maxWallMs").and_then(|v| v.as_u64()) {
            budget.max_wall_ms = v;
        }
        if let Some(v) = b.get("maxFailures").and_then(|v| v.as_u64()) {
            budget.max_failures = v as u32;
        }
    }

    Ok((cfg, sensitive, local_healthy, budget))
}

fn backend_name(b: Backend) -> &'static str {
    match b {
        Backend::Local => "Local",
        Backend::Cloud => "Cloud",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 端到端 roundtrip：起 socket 服务端 → decide(sensitive=true) → {"backend":"Local"}。
    #[test]
    fn decide_roundtrip_returns_local_for_sensitive() {
        let path = std::env::temp_dir().join(format!("ais-served-rpc-{}.sock", std::process::id()));
        let path_s = path.to_string_lossy().to_string();
        let _ = std::fs::remove_file(&path_s);

        let serve_path = path_s.clone();
        let handle = std::thread::spawn(move || {
            let _ = serve_rpc(&serve_path);
        });
        for _ in 0..100 {
            if std::path::Path::new(&path_s).exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        let result = ais_rpc::call(&path_s, "decide", serde_json::json!({ "sensitive": true }))
            .expect("decide 应成功");
        assert_eq!(result["backend"], "Local");

        let _ = handle;
        let _ = std::fs::remove_file(&path_s);
    }

    /// 未知方法返回 MethodNotFound 错误。
    #[test]
    fn unknown_method_returns_error() {
        let path = std::env::temp_dir().join(format!("ais-served-rpc-{}-unknown.sock", std::process::id()));
        let path_s = path.to_string_lossy().to_string();
        let _ = std::fs::remove_file(&path_s);

        let serve_path = path_s.clone();
        let handle = std::thread::spawn(move || {
            let _ = serve_rpc(&serve_path);
        });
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
}
