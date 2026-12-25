// ais-otad 的 RPC 服务端：把 JSON socket 协议接到 Otad 升级引擎。
// 对齐 contracts/otad.yaml 的 rpc 方法（camelCase 命名）。
//
// 已实现：state / snapshot / verify / rollback。
// - `state` 返回当前 UpgradeState；
// - `snapshot` 返回当前槽位状态快照（active/standby/failed/triedBoot/bootAttempts）；
// - `verify` 校验更新清单（签名/哈希/槽位约束 + 源槽是否当前 Active）；
// - `rollback` 丢弃已 staged 内容回到 Verified。

use crate::{Otad, SlotId, SlotStore, SlotStates, StoreError, UpdateManifest, VerifyError};
use ais_rpc::{serve, RpcError};
use std::sync::{Arc, Mutex};

/// 把 `Otad` 以 RPC 服务暴露在 `socket_path`。
/// 返回 `io::Error` 表示 socket 绑定失败；其余错误经 handler 转成 RPC 错误响应。
pub fn serve_rpc<S>(otad: Otad<S>, socket_path: &str) -> std::io::Result<()>
where
    S: SlotStore + Send + 'static,
{
    let otad = Arc::new(Mutex::new(otad));
    serve(socket_path, move |req| {
        let mut o = otad.lock().expect("otad lock");
        dispatch(&mut o, &req.method, &req.params)
    })
}

/// 方法分发：按 method 名路由到 Otad 的对应操作。
fn dispatch<S: SlotStore + Send + 'static>(
    o: &mut Otad<S>,
    method: &str,
    params: &serde_json::Value,
) -> Result<serde_json::Value, RpcError> {
    match method {
        "state" => Ok(serde_json::json!(state_name(o.state()))),
        "snapshot" => {
            let s = o.snapshot();
            Ok(snapshot_to_json(&s))
        }
        "verify" => {
            let (manifest, actual) = parse_manifest(params)?;
            o.verify(&manifest, &actual).map_err(|e| rpc_verify(&e))?;
            Ok(serde_json::json!({ "state": "verified" }))
        }
        "rollback" => {
            o.rollback().map_err(|e| rpc_verify(&e))?;
            Ok(serde_json::json!({ "state": "verified" }))
        }
        other => Err(RpcError {
            code: "MethodNotFound".into(),
            message: format!("未知方法：{other}"),
        }),
    }
}

/// 解析 verify 的 params：更新清单 + 实际镜像哈希。
fn parse_manifest(params: &serde_json::Value) -> Result<(UpdateManifest, String), RpcError> {
    let version = params
        .get("version")
        .and_then(|v| v.as_str())
        .ok_or_else(|| missing("version"))?;
    let sha256 = params
        .get("sha256")
        .and_then(|v| v.as_str())
        .ok_or_else(|| missing("sha256"))?;
    let signature = params
        .get("signature")
        .and_then(|v| v.as_str())
        .ok_or_else(|| missing("signature"))?;
    let from_slot = parse_slot(params.get("fromSlot"))?;
    let to_slot = parse_slot(params.get("toSlot"))?;
    let actual_sha256 = params
        .get("actualSha256")
        .and_then(|v| v.as_str())
        .ok_or_else(|| missing("actualSha256"))?;

    let manifest = UpdateManifest {
        version: version.to_string(),
        sha256: sha256.to_string(),
        signature: signature.to_string(),
        from_slot,
        to_slot,
    };
    Ok((manifest, actual_sha256.to_string()))
}

/// 解析物理槽位："A"/"B"（大小写敏感）。
fn parse_slot(v: Option<&serde_json::Value>) -> Result<SlotId, RpcError> {
    match v.and_then(|v| v.as_str()) {
        Some("A") => Ok(SlotId::A),
        Some("B") => Ok(SlotId::B),
        other => Err(RpcError {
            code: "InvalidParams".into(),
            message: format!("槽位取值必须为 \"A\" 或 \"B\"，实际：{:?}", other.map(|s| s)),
        }),
    }
}

/// 槽位状态快照 → JSON。`SlotStates` 未派生 Serialize，这里手工拼装。
fn snapshot_to_json(s: &SlotStates) -> serde_json::Value {
    serde_json::json!({
        "active": slot_name(s.active),
        "standby": slot_name(s.standby),
        "failed": s.failed.map(slot_name),
        "triedBoot": s.tried_boot,
        "bootAttempts": s.boot_attempts,
    })
}

fn slot_name(s: SlotId) -> &'static str {
    match s {
        SlotId::A => "A",
        SlotId::B => "B",
    }
}

/// 升级阶段 → 协议用的小写字面量（对齐 contracts/otad.yaml）。
fn state_name(s: &crate::UpgradeState) -> &'static str {
    use crate::UpgradeState::*;
    match s {
        Idle => "idle",
        Verified => "verified",
        Staged => "staged",
        Activated => "activated",
        Booted => "booted",
        RolledBack => "rolledBack",
    }
}

fn missing(field: &str) -> RpcError {
    RpcError { code: "InvalidParams".into(), message: format!("缺少 {field}") }
}

fn rpc_verify(e: &VerifyError) -> RpcError {
    RpcError { code: format!("{e:?}"), message: e.to_string() }
}

/// 内存实现的可注入 SlotStore：RPC 接线用（生产应替为分区标志后端）。
///
/// lib.rs 的测试里虽有一个 `MemoryStore`，但它是 `#[cfg(test)]` 内部类型，无法在
/// 非测试代码里引用；这里提供一个等价的最小内存实现，供 `serve_rpc` 实例化具体
/// 类型（`Otad` 是泛型 `<S: SlotStore>`，需要一个具体 store 才能接线）。
#[derive(Debug, Clone)]
pub struct MemorySlotStore {
    states: SlotStates,
}

impl MemorySlotStore {
    /// 以 `active` 为当前 Active 槽构造初始快照（另一枚为 Standby）。
    pub fn new(active: SlotId) -> Self {
        MemorySlotStore { states: SlotStates::initial(active) }
    }
}

impl SlotStore for MemorySlotStore {
    fn read(&self) -> SlotStates {
        self.states
    }
    fn write(&mut self, states: SlotStates) -> Result<(), StoreError> {
        self.states = states;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 端到端 roundtrip：起 socket 服务端 → 客户端 state 返回当前 UpgradeState。
    #[test]
    fn state_roundtrip() {
        let path =
            std::env::temp_dir().join(format!("ais-otad-rpc-{}.sock", std::process::id()));
        let path_s = path.to_string_lossy().to_string();
        let _ = std::fs::remove_file(&path_s);

        let serve_path = path_s.clone();
        let handle = std::thread::spawn(move || {
            let otad = Otad::new(MemorySlotStore::new(SlotId::A));
            let _ = serve_rpc(otad, &serve_path);
        });
        for _ in 0..100 {
            if std::path::Path::new(&path_s).exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        // state：初始应为 Idle。
        let state = ais_rpc::call(&path_s, "state", serde_json::json!({}))
            .expect("state 应成功");
        assert_eq!(state, "idle");

        // snapshot：初始快照 A=Active、B=Standby。
        let snap = ais_rpc::call(&path_s, "snapshot", serde_json::json!({}))
            .expect("snapshot 应成功");
        assert_eq!(snap["active"], "A");
        assert_eq!(snap["standby"], "B");
        assert_eq!(snap["failed"], serde_json::Value::Null);
        assert_eq!(snap["triedBoot"], false);
        assert_eq!(snap["bootAttempts"], 0);

        let _ = handle;
        let _ = std::fs::remove_file(&path_s);
    }

    /// verify：合法清单（源 A 目标 B）应推进到 verified。
    #[test]
    fn verify_roundtrip() {
        let path =
            std::env::temp_dir().join(format!("ais-otad-rpc-verify-{}.sock", std::process::id()));
        let path_s = path.to_string_lossy().to_string();
        let _ = std::fs::remove_file(&path_s);
        let serve_path = path_s.clone();
        let handle = std::thread::spawn(move || {
            let otad = Otad::new(MemorySlotStore::new(SlotId::A));
            let _ = serve_rpc(otad, &serve_path);
        });
        for _ in 0..100 {
            if std::path::Path::new(&path_s).exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        let verified = ais_rpc::call(
            &path_s,
            "verify",
            serde_json::json!({
                "version": "1.2.3",
                "sha256": "abc123",
                "signature": "s".repeat(64),
                "fromSlot": "A",
                "toSlot": "B",
                "actualSha256": "abc123"
            }),
        )
        .expect("verify 应成功");
        assert_eq!(verified["state"], "verified");

        let state = ais_rpc::call(&path_s, "state", serde_json::json!({})).expect("state");
        assert_eq!(state, "verified");

        let _ = handle;
        let _ = std::fs::remove_file(&path_s);
    }

    /// rollback：未做任何操作时（Idle）应返回错误。
    #[test]
    fn rollback_when_idle_errors() {
        let path = std::env::temp_dir()
            .join(format!("ais-otad-rpc-rollback-{}.sock", std::process::id()));
        let path_s = path.to_string_lossy().to_string();
        let _ = std::fs::remove_file(&path_s);
        let serve_path = path_s.clone();
        let handle = std::thread::spawn(move || {
            let otad = Otad::new(MemorySlotStore::new(SlotId::A));
            let _ = serve_rpc(otad, &serve_path);
        });
        for _ in 0..100 {
            if std::path::Path::new(&path_s).exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let err =
            ais_rpc::call(&path_s, "rollback", serde_json::json!({})).expect_err("应返回错误");
        assert!(err.contains("IllegalState"), "实际: {err}");
        let _ = handle;
        let _ = std::fs::remove_file(&path_s);
    }

    /// 未知方法返回 MethodNotFound 错误。
    #[test]
    fn unknown_method_returns_error() {
        let path = std::env::temp_dir()
            .join(format!("ais-otad-rpc-unknown-{}.sock", std::process::id()));
        let path_s = path.to_string_lossy().to_string();
        let _ = std::fs::remove_file(&path_s);
        let serve_path = path_s.clone();
        let handle = std::thread::spawn(move || {
            let otad = Otad::new(MemorySlotStore::new(SlotId::A));
            let _ = serve_rpc(otad, &serve_path);
        });
        for _ in 0..100 {
            if std::path::Path::new(&path_s).exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let err = ais_rpc::call(&path_s, "noSuchMethod", serde_json::json!({}))
            .expect_err("应返回错误");
        assert!(err.contains("MethodNotFound"), "实际: {err}");
        let _ = handle;
        let _ = std::fs::remove_file(&path_s);
    }
}
