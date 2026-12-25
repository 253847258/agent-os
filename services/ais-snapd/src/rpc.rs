// ais-snapd 的 RPC 服务端：把 JSON socket 协议接到快照/回滚执行上下文。
// 对齐 contracts/snapd.yaml 的 rpc 方法（camelCase 命名）。
//
// 已实现：snapshot / ensureSnapshot / applyChange / rollback / listSnapshots。
// 有状态组件用 `Arc<Mutex<ExecutionContext>>` 包住，串行化所有变更与回滚。

use crate::{EnsureOutcome, ExecutionContext, ExecutionOutcome, Package, PackageRegistry, RollbackOutcome};
use ais_rpc::{serve, RpcError};
use std::sync::{Arc, Mutex};

/// 把 `ExecutionContext` 以 RPC 服务暴露在 `socket_path`。
/// 返回 `io::Error` 表示 socket 绑定失败；其余错误经 handler 转成 RPC 错误响应。
pub fn serve_rpc(
    ctx: ExecutionContext,
    packages: PackageRegistry,
    socket_path: &str,
) -> std::io::Result<()> {
    let ctx = Arc::new(Mutex::new(ctx));
    let packages = Arc::new(Mutex::new(packages));
    serve(socket_path, move |req| {
        let mut c = ctx.lock().expect("snapd ctx lock");
        let mut pkgs = packages.lock().expect("snapd packages lock");
        dispatch(&mut c, &mut pkgs, &req.method, &req.params)
    })
}

/// 方法分发：按 method 名路由到 `ExecutionContext` 的对应操作。
fn dispatch(
    c: &mut ExecutionContext,
    pkgs: &mut PackageRegistry,
    method: &str,
    params: &serde_json::Value,
) -> Result<serde_json::Value, RpcError> {
    match method {
        // M9-P3 签名包（复刻 Pi packages + 审批启用）。
        "installPackage" => {
            let package: Package =
                serde_json::from_value(params.get("package").cloned().unwrap_or(serde_json::Value::Null))
                    .map_err(|e| RpcError { code: "InvalidParams".into(), message: format!("package 解析失败：{e}") })?;
            let signature = params.get("signature").and_then(|v| v.as_str()).unwrap_or("");
            let status = pkgs.install(package, signature);
            Ok(serde_json::json!({ "status": status.as_str() }))
        }
        "approvePackage" => {
            let name = str_param(params, "name")?;
            let version = str_param(params, "version")?;
            Ok(serde_json::json!({ "status": pkgs.approve(&name, &version).as_str() }))
        }
        "rejectPackage" => {
            let name = str_param(params, "name")?;
            let version = str_param(params, "version")?;
            Ok(serde_json::json!({ "status": pkgs.reject(&name, &version).as_str() }))
        }
        "getPendingPackages" => {
            let items: Vec<_> = pkgs
                .pending()
                .iter()
                .map(|p| serde_json::json!({
                    "name": p.name, "version": p.version,
                    "skills": p.skills, "tools": p.tools,
                    "publisherFingerprint": p.publisher_fingerprint,
                }))
                .collect();
            Ok(serde_json::json!({ "items": items }))
        }
        "getActivePackages" => {
            let items: Vec<_> = pkgs
                .active()
                .iter()
                .map(|p| serde_json::json!({
                    "name": p.name, "version": p.version,
                    "skills": p.skills, "tools": p.tools,
                }))
                .collect();
            Ok(serde_json::json!({ "items": items }))
        }
        "trustPublisher" => {
            let fingerprint = str_param(params, "fingerprint")?;
            pkgs.trust_publisher(&fingerprint);
            Ok(serde_json::json!({ "ok": true }))
        }
        "snapshot" => {
            let (id, path, before_hash, ts, task_id) = parse_snapshot_fields(params, "*")?;
            let snap_id = c.snapshot(id, &path, before_hash, ts, task_id);
            Ok(serde_json::json!({ "snapshotId": snap_id, "path": path }))
        }
        "ensureSnapshot" => {
            let path = str_param(params, "path")?;
            match c.ensure_snapshot(&path) {
                EnsureOutcome::Ready(snap) => Ok(serde_json::json!({
                    "ready": true,
                    "snapshotId": snap.id,
                    "path": snap.path,
                    "beforeHash": snap.before_hash,
                    "ts": snap.ts,
                    "version": snap.version,
                    "checksum": snap.checksum,
                })),
                EnsureOutcome::Rejected { path } => Ok(serde_json::json!({
                    "ready": false,
                    "path": path,
                })),
            }
        }
        "applyChange" => {
            // 上层经 apply_change 注入的变更闭包是无副作用的：成功即写当前状态，
            // 失败则自动回滚到最近快照。此处以“是否显式失败”来驱动两种去向。
            let path = str_param(params, "path")?;
            let task_id = str_param(params, "taskId")?;
            let new_hash = str_param(params, "newHash")?;
            let fail = params.get("fail").and_then(|v| v.as_bool()).unwrap_or(false);
            let out = if fail {
                c.apply_change(&path, &task_id, |_| Err("apply 显式失败".to_string()))
            } else {
                c.apply_change(&path, &task_id, |_| Ok(new_hash))
            };
            match out {
                ExecutionOutcome::Applied => Ok(serde_json::json!({ "outcome": "applied", "path": path })),
                ExecutionOutcome::RolledBack { to_snapshot } => Ok(serde_json::json!({
                    "outcome": "rolled_back",
                    "path": path,
                    "toSnapshot": to_snapshot,
                })),
                ExecutionOutcome::PreconditionFailed { reason } => Ok(serde_json::json!({
                    "outcome": "precondition_failed",
                    "path": path,
                    "reason": reason,
                })),
            }
        }
        "rollback" => {
            let path = str_param(params, "path")?;
            match c.rollback(&path) {
                RollbackOutcome::Restored { snapshot_id } => Ok(serde_json::json!({
                    "outcome": "restored",
                    "path": path,
                    "snapshotId": snapshot_id,
                })),
                RollbackOutcome::NoSnapshot { path } => Err(RpcError {
                    code: "NotFound".into(),
                    message: format!("无可用快照：{path}"),
                }),
                RollbackOutcome::InvalidTransition { current, target } => Err(RpcError {
                    code: "InvalidTransition".into(),
                    message: format!("状态机禁止该回滚：{current:?} -> {target:?}"),
                }),
                RollbackOutcome::ChecksumMismatch { expected, actual } => Err(RpcError {
                    code: "ChecksumMismatch".into(),
                    message: format!("回滚校验和不一致：expected={expected} actual={actual}"),
                }),
            }
        }
        "listSnapshots" => {
            let mut items: Vec<serde_json::Value> = c
                .store()
                .list()
                .iter()
                .map(|s| {
                    serde_json::json!({
                        "id": s.id,
                        "path": s.path,
                        "beforeHash": s.before_hash,
                        "ts": s.ts,
                        "version": s.version,
                        "checksum": s.checksum,
                        "taskId": s.task_id,
                    })
                })
                .collect();
            // 稳定顺序：按 ts 升序再由 id 兜底，便于测试断言。
            items.sort_by(|a, b| {
                let tsa = a["ts"].as_u64().unwrap_or(0);
                let tsb = b["ts"].as_u64().unwrap_or(0);
                tsa.cmp(&tsb).then_with(|| {
                    a["id"].as_str().unwrap_or("").cmp(b["id"].as_str().unwrap_or(""))
                })
            });
            Ok(serde_json::json!({ "snapshots": items }))
        }
        other => Err(RpcError {
            code: "MethodNotFound".into(),
            message: format!("未知方法：{other}"),
        }),
    }
}

/// 解析 `snapshot` 方法的参数；`default_id` 在调用方未提供 id 时兜底。
fn parse_snapshot_fields(
    params: &serde_json::Value,
    default_id: &str,
) -> Result<(String, String, String, u64, String), RpcError> {
    let id = params
        .get("id")
        .and_then(|v| v.as_str())
        .unwrap_or(default_id)
        .to_string();
    let path = params
        .get("path")
        .and_then(|v| v.as_str())
        .ok_or_else(|| RpcError {
            code: "InvalidParams".into(),
            message: "缺少 path".into(),
        })?
        .to_string();
    let before_hash = params
        .get("beforeHash")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    let ts = params.get("ts").and_then(|v| v.as_u64()).unwrap_or(0);
    let task_id = params
        .get("taskId")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string();
    Ok((id, path, before_hash, ts, task_id))
}

/// 取一个必填字符串参数。
fn str_param(params: &serde_json::Value, key: &str) -> Result<String, RpcError> {
    params
        .get(key)
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| RpcError {
            code: "InvalidParams".into(),
            message: format!("缺少 {key}"),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 端到端 roundtrip：起 socket 服务端 → 客户端确保/记录快照 → listSnapshots 非空。
    #[test]
    fn ensure_and_list_roundtrip() {
        let path = std::env::temp_dir().join(format!("ais-snapd-rpc-{}.sock", std::process::id()));
        let path_s = path.to_string_lossy().to_string();
        let _ = std::fs::remove_file(&path_s);

        let serve_path = path_s.clone();
        let handle = std::thread::spawn(move || {
            let _ = serve_rpc(ExecutionContext::new(), PackageRegistry::new(), &serve_path);
        });
        // 等 socket 就绪。
        for _ in 0..100 {
            if std::path::Path::new(&path_s).exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        // ensureSnapshot：初始无快照 → 返回 ready=false。
        let missing = ais_rpc::call(&path_s, "ensureSnapshot", serde_json::json!({ "path": "/etc/ais/app.conf" }))
            .expect("ensureSnapshot 应成功");
        assert_eq!(missing["ready"], false);

        // snapshot：建立一条快照。
        let snap = ais_rpc::call(&path_s, "snapshot", serde_json::json!({
            "id": "s1",
            "path": "/etc/ais/app.conf",
            "beforeHash": "before",
            "ts": 1,
            "taskId": "task-1"
        }))
        .expect("snapshot 应成功");
        assert_eq!(snap["snapshotId"], "s1");

        // ensureSnapshot：已有快照 → 返回 ready=true 且命中 s1。
        let ready = ais_rpc::call(&path_s, "ensureSnapshot", serde_json::json!({ "path": "/etc/ais/app.conf" }))
            .expect("ensureSnapshot 应成功");
        assert_eq!(ready["ready"], true);
        assert_eq!(ready["snapshotId"], "s1");

        // listSnapshots：应返回非空列表。
        let list = ais_rpc::call(&path_s, "listSnapshots", serde_json::json!({}))
            .expect("listSnapshots 应成功");
        let arr = list["snapshots"].as_array().expect("snapshots 应为数组");
        assert!(!arr.is_empty(), "listSnapshots 应非空");
        assert_eq!(arr[0]["id"], "s1");

        let _ = handle;
        let _ = std::fs::remove_file(&path_s);
    }

    /// applyChange 成功落盘；失败则自动回滚，随后 rollback 走幂等短路。
    #[test]
    fn apply_and_rollback_roundtrip() {
        let path = std::env::temp_dir().join(format!("ais-snapd-rpc-{}-rollback.sock", std::process::id()));
        let path_s = path.to_string_lossy().to_string();
        let _ = std::fs::remove_file(&path_s);

        let serve_path = path_s.clone();
        let handle = std::thread::spawn(move || {
            let _ = serve_rpc(ExecutionContext::new(), PackageRegistry::new(), &serve_path);
        });
        for _ in 0..100 {
            if std::path::Path::new(&path_s).exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        let _ = ais_rpc::call(&path_s, "snapshot", serde_json::json!({
            "id": "s1", "path": "/etc/ais/app.conf", "beforeHash": "before", "ts": 1, "taskId": "t1"
        }))
        .expect("snapshot 应成功");

        // 变更失败 → 自动回滚到 s1。
        let applied = ais_rpc::call(&path_s, "applyChange", serde_json::json!({
            "path": "/etc/ais/app.conf", "taskId": "t1", "newHash": "after", "fail": true
        }))
        .expect("applyChange 应成功");
        assert_eq!(applied["outcome"], "rolled_back");
        assert_eq!(applied["toSnapshot"], "s1");

        // 显式 rollback 同一 path → 幂等 Restored。
        let rb = ais_rpc::call(&path_s, "rollback", serde_json::json!({ "path": "/etc/ais/app.conf" }))
            .expect("rollback 应成功");
        assert_eq!(rb["outcome"], "restored");
        assert_eq!(rb["snapshotId"], "s1");

        let _ = handle;
        let _ = std::fs::remove_file(&path_s);
    }

    /// 未知方法返回 MethodNotFound 错误。
    #[test]
    fn unknown_method_returns_error() {
        let path = std::env::temp_dir().join(format!("ais-snapd-rpc-{}-unknown.sock", std::process::id()));
        let path_s = path.to_string_lossy().to_string();
        let _ = std::fs::remove_file(&path_s);
        let serve_path = path_s.clone();
        let handle = std::thread::spawn(move || {
            let _ = serve_rpc(ExecutionContext::new(), PackageRegistry::new(), &serve_path);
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