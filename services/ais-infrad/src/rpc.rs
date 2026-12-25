// ais-infrad 的 RPC 服务端：把 InfraDaemon 以 JSON socket 暴露。
//
// 方法（consoled / 编排器调用）：
//   proposePlan(plan) -> { status: proposed }      # 校验失败返回错误
//   getPlanStatus(planId) -> { status }
//   setPlanStatus(planId, status) -> { status }    # 宿主审批链回填（本服务不判定）
//   getPendingPlans() -> { items: [...] }

use crate::{InfraDaemon, InfraPlan, PlanStatus};
use ais_rpc::{RpcError, serve};
use std::sync::{Arc, Mutex};

pub fn serve_rpc(daemon: InfraDaemon, socket_path: &str) -> std::io::Result<()> {
    let daemon = Arc::new(Mutex::new(daemon));
    serve(socket_path, move |req| {
        let mut d = daemon.lock().expect("infrad lock");
        dispatch(&mut d, &req.method, &req.params)
    })
}

fn dispatch(
    d: &mut InfraDaemon,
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
        "proposePlan" => {
            let plan: InfraPlan =
                serde_json::from_value(params.get("plan").cloned().unwrap_or(serde_json::Value::Null))
                    .map_err(|e| RpcError { code: "InvalidParams".into(), message: format!("plan 解析失败：{e}") })?;
            match d.propose(plan) {
                Ok(status) => Ok(serde_json::json!({ "status": status.as_str() })),
                Err(e) => Err(RpcError { code: "InvalidPlan".into(), message: e.to_string() }),
            }
        }
        "getPlanStatus" => {
            let plan_id = str_param(params, "planId")?;
            match d.status(plan_id) {
                Some(s) => Ok(serde_json::json!({ "status": s.as_str() })),
                None => Err(RpcError { code: "NotFound".into(), message: format!("计划不存在：{plan_id}") }),
            }
        }
        "setPlanStatus" => {
            let plan_id = str_param(params, "planId")?;
            let status = str_param(params, "status")?;
            let st = match status {
                "draft" => PlanStatus::Draft,
                "proposed" => PlanStatus::Proposed,
                "approved" => PlanStatus::Approved,
                "applied" => PlanStatus::Applied,
                "rejected" => PlanStatus::Rejected,
                other => {
                    return Err(RpcError { code: "InvalidParams".into(), message: format!("未知状态：{other}") })
                }
            };
            match d.set_status(plan_id, st) {
                Some(s) => Ok(serde_json::json!({ "status": s.as_str() })),
                None => Err(RpcError { code: "NotFound".into(), message: format!("计划不存在：{plan_id}") }),
            }
        }
        "getPendingPlans" => {
            let items: Vec<_> = d
                .pending()
                .iter()
                .map(|p| serde_json::json!({
                    "planId": p.plan_id,
                    "targetHost": p.target_host,
                    "provider": p.provider,
                    "version": p.version,
                    "resources": p.resources.iter().map(|r| serde_json::json!({
                        "name": r.name,
                        "kind": r.kind.as_str(),
                        "action": r.action.as_str(),
                        "risk": match r.risk {
                            ais_core::Risk::L0 => "L0", ais_core::Risk::L1 => "L1",
                            ais_core::Risk::L2 => "L2", ais_core::Risk::L3 => "L3",
                        },
                        "reversible": r.reversible,
                        "idempotent": r.idempotent,
                    })).collect::<Vec<_>>(),
                }))
                .collect();
            Ok(serde_json::json!({ "items": items }))
        }
        other => Err(RpcError { code: "MethodNotFound".into(), message: format!("未知方法：{other}") }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan_json(plan_id: &str) -> serde_json::Value {
        serde_json::json!({
            "plan": {
                "planId": plan_id,
                "targetHost": "self",
                "provider": "local",
                "version": 1,
                "resources": [
                    { "name": "nginx", "kind": "package", "action": "create", "risk": "L1", "reversible": true, "idempotent": true },
                ]
            }
        })
    }

    #[test]
    fn propose_and_query_roundtrip() {
        let mut d = InfraDaemon::new();
        let r = dispatch(&mut d, "proposePlan", &plan_json("p1")).unwrap();
        assert_eq!(r["status"], "proposed");

        let s = dispatch(&mut d, "getPlanStatus", &serde_json::json!({"planId": "p1"})).unwrap();
        assert_eq!(s["status"], "proposed");

        // 非法计划（不可回滚销毁）→ 错误。
        let bad = serde_json::json!({
            "plan": {
                "planId": "p2", "targetHost": "self", "provider": "local", "version": 1,
                "resources": [
                    { "name": "sdb1", "kind": "disk", "action": "destroy", "risk": "L3", "reversible": false, "idempotent": true },
                ]
            }
        });
        let err = dispatch(&mut d, "proposePlan", &bad).unwrap_err();
        assert!(err.message.contains("不可回滚"), "实际: {}", err.message);
    }

    #[test]
    fn status_backfill_and_pending_list() {
        let mut d = InfraDaemon::new();
        dispatch(&mut d, "proposePlan", &plan_json("p1")).unwrap();
        dispatch(&mut d, "proposePlan", &plan_json("p2")).unwrap();

        let pending = dispatch(&mut d, "getPendingPlans", &serde_json::json!({})).unwrap();
        assert_eq!(pending["items"].as_array().unwrap().len(), 2);

        dispatch(&mut d, "setPlanStatus", &serde_json::json!({"planId": "p1", "status": "approved"})).unwrap();
        let pending = dispatch(&mut d, "getPendingPlans", &serde_json::json!({})).unwrap();
        assert_eq!(pending["items"].as_array().unwrap().len(), 1);
    }
}