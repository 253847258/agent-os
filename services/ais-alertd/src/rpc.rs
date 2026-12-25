// ais-alertd 的 RPC 服务端：把 AlertDaemon 以 JSON socket 暴露。
//
// 方法（监控源 / consoled / 编排器调用）：
//   reportAlert(source, metric, severity, message) -> { alertId, count, severity }
//   proposeHeal(approvalId, alertId, description, risk) -> { decision, approvalId? }
//   approveHeal(approvalId) -> { status }
//   denyHeal(approvalId) -> { status }
//   recordOutcome(approvalId, success) -> { circuit }
//   getPendingHeals() -> { items: [...] }
//   getAlerts() -> { items: [...] }
//   getCircuit(source) -> { state }

use crate::{AlertDaemon, Decision, Severity};
use ais_rpc::{RpcError, serve};
use std::sync::{Arc, Mutex};

pub fn serve_rpc(daemon: AlertDaemon, socket_path: &str) -> std::io::Result<()> {
    let daemon = Arc::new(Mutex::new(daemon));
    serve(socket_path, move |req| {
        let mut d = daemon.lock().expect("alertd lock");
        dispatch(&mut d, &req.method, &req.params)
    })
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn dispatch(
    d: &mut AlertDaemon,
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
        "reportAlert" => {
            let source = str_param(params, "source")?;
            let metric = str_param(params, "metric")?;
            let severity = match str_param(params, "severity")? {
                "info" => Severity::Info,
                "warning" => Severity::Warning,
                "critical" => Severity::Critical,
                other => return Err(RpcError { code: "InvalidParams".into(), message: format!("未知严重度：{other}") }),
            };
            let message = str_param(params, "message")?;
            let alert = d.report(source, metric, severity, message, now_ms());
            Ok(serde_json::json!({
                "alertId": alert.alert_id,
                "count": alert.count,
                "severity": alert.severity.as_str(),
            }))
        }
        "proposeHeal" => {
            let approval_id = str_param(params, "approvalId")?;
            let alert_id = str_param(params, "alertId")?;
            let description = str_param(params, "description")?;
            let risk = match str_param(params, "risk")? {
                "L0" => ais_core::Risk::L0,
                "L1" => ais_core::Risk::L1,
                "L2" => ais_core::Risk::L2,
                "L3" => ais_core::Risk::L3,
                other => return Err(RpcError { code: "InvalidParams".into(), message: format!("未知风险：{other}") }),
            };
            // 可选修复命令清单（S3 深度联动：每条命令另经 sshguard 命令审批）。
            let commands: Vec<String> = params
                .get("commands")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|c| c.as_str().map(|s| s.to_string())).collect())
                .unwrap_or_default();
            let (decision, command_approvals) = d.propose_heal_with_commands(
                approval_id,
                alert_id,
                description,
                risk,
                commands,
                now_ms(),
            );
            match decision {
                Decision::Pending { approval_id } => Ok(serde_json::json!({
                    "decision": "pending", "approvalId": approval_id, "commandApprovals": command_approvals,
                })),
                Decision::Approved => Ok(serde_json::json!({ "decision": "approved" })),
                Decision::Denied => Ok(serde_json::json!({ "decision": "denied", "reason": "circuit-open-or-denied" })),
            }
        }
        "approveHeal" => {
            let approval_id = str_param(params, "approvalId")?;
            match d.approve(approval_id, now_ms()) {
                Decision::Approved => Ok(serde_json::json!({ "status": "approved" })),
                Decision::Denied => Err(RpcError { code: "Denied".into(), message: "已驳回或熔断中，不可批准".into() }),
                other => Err(RpcError { code: "InvalidState".into(), message: format!("不可批准：{other:?}") }),
            }
        }
        "denyHeal" => {
            let approval_id = str_param(params, "approvalId")?;
            d.deny(approval_id);
            Ok(serde_json::json!({ "status": "denied" }))
        }
        "recordOutcome" => {
            let approval_id = str_param(params, "approvalId")?;
            let success = params.get("success").and_then(|v| v.as_bool()).unwrap_or(false);
            d.record_outcome(approval_id, success, now_ms());
            Ok(serde_json::json!({ "ok": true }))
        }
        "getPendingHeals" => {
            let items: Vec<_> = d
                .pending_actions()
                .iter()
                .map(|a| {
                    serde_json::json!({
                        "approvalId": a.approval_id,
                        "alertId": a.alert_id,
                        "description": a.description,
                        "risk": risk_name(a.risk),
                    })
                })
                .collect();
            Ok(serde_json::json!({ "items": items }))
        }
        "getAlerts" => {
            let items: Vec<_> = d
                .alerts()
                .iter()
                .map(|a| {
                    serde_json::json!({
                        "alertId": a.alert_id,
                        "source": a.source,
                        "metric": a.metric,
                        "severity": a.severity.as_str(),
                        "message": a.message,
                        "firstSeenMs": a.first_seen_ms,
                        "count": a.count,
                    })
                })
                .collect();
            Ok(serde_json::json!({ "items": items }))
        }
        "getCircuit" => {
            let source = str_param(params, "source")?;
            Ok(serde_json::json!({ "state": d.circuit_state(source, now_ms()).as_str() }))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alert_heal_roundtrip_over_socket() {
        let path = std::env::temp_dir().join(format!("ais-alertd-{}.sock", std::process::id()));
        let path_s = path.to_string_lossy().to_string();
        let _ = std::fs::remove_file(&path_s);
        let serve_path = path_s.clone();
        let handle = std::thread::spawn(move || {
            let _ = serve_rpc(AlertDaemon::new(), &serve_path);
        });
        for _ in 0..100 {
            if std::path::Path::new(&path_s).exists() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        // 上报 → 自愈提议 → 批准。
        let r = ais_rpc::call(&path_s, "reportAlert", serde_json::json!({
            "source": "prometheus", "metric": "disk_full", "severity": "critical", "message": "磁盘 95%"
        })).unwrap();
        assert_eq!(r["severity"], "critical");

        let alert_id = r["alertId"].as_str().unwrap().to_string();
        let r = ais_rpc::call(&path_s, "proposeHeal", serde_json::json!({
            "approvalId": "h1", "alertId": alert_id,
            "description": "清理日志", "risk": "L1"
        })).unwrap();
        assert_eq!(r["decision"], "pending");

        let r = ais_rpc::call(&path_s, "approveHeal", serde_json::json!({"approvalId": "h1"})).unwrap();
        assert_eq!(r["status"], "approved");

        // 执行失败回填 → 熔断计数。
        ais_rpc::call(&path_s, "recordOutcome", serde_json::json!({"approvalId": "h1", "success": false})).unwrap();
        let r = ais_rpc::call(&path_s, "getCircuit", serde_json::json!({"source": "prometheus"})).unwrap();
        assert!(r["state"] == "closed" || r["state"] == "halfOpen", "1 次失败未达阈值(默认3)");

        let _ = handle;
        let _ = std::fs::remove_file(&path_s);
    }
}