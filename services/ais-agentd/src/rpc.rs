// ais-agentd 的 RPC 服务端：把 JSON socket 协议接到 AgentDaemon。
// 对齐 contracts/agentd.yaml 的 rpc 方法（camemCase 命名）。
//
// 已实现：submitTask / getStatus / requestApproval / grantApproval / cancelTask。
// listEvents 待审计事件表落地（M5+ 证据包）后补。

use crate::{AgentDaemon, SubmitError, TaskSpec, TaskStatus, WaitPolicy};
use ais_core::{Budget, Risk};
use ais_rpc::{RpcError, serve};
use std::sync::{Arc, Mutex};

fn risk_name(r: Risk) -> &'static str {
    match r {
        Risk::L0 => "L0",
        Risk::L1 => "L1",
        Risk::L2 => "L2",
        Risk::L3 => "L3",
    }
}

/// 把 `AgentDaemon` 以 RPC 服务暴露在 `socket_path`。
/// 返回 `io::Error` 表示 socket 绑定失败；其余错误经 handler 转成 RPC 错误响应。
pub fn serve_rpc(daemon: AgentDaemon, socket_path: &str) -> std::io::Result<()> {
    let daemon = Arc::new(Mutex::new(daemon));
    serve(socket_path, move |req| {
        let mut d = daemon.lock().expect("daemon lock");
        dispatch(&mut d, &req.method, &req.params)
    })
}

/// 方法分发：按 method 名路由到 AgentDaemon 的对应操作。
fn dispatch(
    d: &mut AgentDaemon,
    method: &str,
    params: &serde_json::Value,
) -> Result<serde_json::Value, RpcError> {
    match method {
        "submitTask" => {
            let spec = parse_task_spec(params)?;
            let id = d.submit(&spec);
            Ok(serde_json::json!({ "taskId": id }))
        }
        "getStatus" => {
            let task_id = params.get("taskId").and_then(|v| v.as_str()).ok_or_else(|| RpcError {
                code: "InvalidParams".into(),
                message: "缺少 taskId".into(),
            })?;
            match d.status(task_id) {
                Some(s) => Ok(serde_json::json!({ "status": status_name(s) })),
                None => Err(RpcError { code: "NotFound".into(), message: format!("任务不存在：{task_id}") }),
            }
        }
        "requestApproval" => {
            // 将任务置为 NeedsApproval（审批请求由 policyd 判定，这里仅登记状态）。
            let task_id = params.get("taskId").and_then(|v| v.as_str()).ok_or_else(|| RpcError {
                code: "InvalidParams".into(),
                message: "缺少 taskId".into(),
            })?;
            d.transition(task_id, TaskStatus::NeedsApproval)
                .map_err(|e| rpc_err(&e))?;
            Ok(serde_json::json!({ "requestId": format!("req-{task_id}") }))
        }
        "grantApproval" => {
            let task_id = params.get("taskId").and_then(|v| v.as_str()).ok_or_else(|| RpcError {
                code: "InvalidParams".into(),
                message: "缺少 taskId".into(),
            })?;
            d.approve(task_id);
            Ok(serde_json::json!({ "ok": true }))
        }
        "cancelTask" => {
            let task_id = params.get("taskId").and_then(|v| v.as_str()).ok_or_else(|| RpcError {
                code: "InvalidParams".into(),
                message: "缺少 taskId".into(),
            })?;
            d.transition(task_id, TaskStatus::Rejected)
                .map_err(|e| rpc_err(&e))?;
            Ok(serde_json::json!({ "ok": true }))
        }
        // M7 任务图：子任务下派（parentTaskId + spec + policy/background）与全图查询。
        "submitChildTask" => {
            let parent = params.get("parentTaskId").and_then(|v| v.as_str()).ok_or_else(|| RpcError {
                code: "InvalidParams".into(),
                message: "缺少 parentTaskId".into(),
            })?;
            let spec = parse_task_spec(params)?;
            let policy = match params.get("policy").and_then(|v| v.as_str()).unwrap_or("allSettled") {
                "allSettled" => WaitPolicy::AllSettled,
                "failFast" => WaitPolicy::FailFast,
                "any" => WaitPolicy::Any,
                other => return Err(RpcError { code: "InvalidParams".into(), message: format!("未知等待策略：{other}") }),
            };
            let background = params.get("background").and_then(|v| v.as_bool()).unwrap_or(false);
            let child = d.submit_child(parent, &spec, policy, background).map_err(|e| rpc_err(&e))?;
            Ok(serde_json::json!({ "childTaskId": child }))
        }
        "getTaskGraph" => {
            let nodes = d.task_graph().map_err(|e| rpc_err(&e))?;
            Ok(serde_json::json!({
                "nodes": nodes.iter().map(|n| serde_json::json!({
                    "taskId": n.task_id,
                    "status": status_name(n.status),
                    "owner": n.owner,
                    "policy": n.policy.map(|p| p.as_str()),
                    "background": n.background,
                })).collect::<Vec<_>>()
            }))
        }
        // M9-P1 BOT 与动态子智能体（复刻 Pi Durable BOT 语义）。
        "createBot" => {
            let name = params.get("name").and_then(|v| v.as_str()).ok_or_else(|| RpcError {
                code: "InvalidParams".into(),
                message: "缺少 name".into(),
            })?;
            let model = params.get("model").and_then(|v| v.as_str()).map(|s| s.to_string());
            let tools = params
                .get("tools")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|t| t.as_str().map(|s| s.to_string())).collect())
                .unwrap_or_default();
            let risk_budget = match params.get("riskBudget").and_then(|v| v.as_str()).unwrap_or("L2") {
                "L0" => Risk::L0, "L1" => Risk::L1, "L2" => Risk::L2, "L3" => Risk::L3,
                other => return Err(RpcError { code: "InvalidParams".into(), message: format!("未知风险预算：{other}") }),
            };
            let spec = crate::BotSpec { name: name.to_string(), model, tools, risk_budget };
            let bot_id = d.create_bot(spec).map_err(|e| RpcError { code: "BotError".into(), message: e.to_string() })?;
            Ok(serde_json::json!({ "botId": bot_id }))
        }
        "listBots" => {
            let bots = d.list_bots();
            Ok(serde_json::json!({
                "items": bots.iter().map(|b| serde_json::json!({
                    "botId": b.bot_id,
                    "name": b.name,
                    "model": b.model,
                    "tools": b.tools,
                    "riskBudget": risk_name(b.risk_budget),
                    "status": b.status.as_str(),
                    "anchorTaskId": b.anchor_task_id,
                })).collect::<Vec<_>>()
            }))
        }
        "stopBot" => {
            let bot_id = params.get("botId").and_then(|v| v.as_str()).ok_or_else(|| RpcError {
                code: "InvalidParams".into(),
                message: "缺少 botId".into(),
            })?;
            d.stop_bot(bot_id).map_err(|e| RpcError { code: "BotError".into(), message: e.to_string() })?;
            Ok(serde_json::json!({ "ok": true }))
        }
        "startBot" => {
            let bot_id = params.get("botId").and_then(|v| v.as_str()).ok_or_else(|| RpcError {
                code: "InvalidParams".into(),
                message: "缺少 botId".into(),
            })?;
            d.start_bot(bot_id).map_err(|e| RpcError { code: "BotError".into(), message: e.to_string() })?;
            Ok(serde_json::json!({ "ok": true }))
        }
        "botMessage" => {
            let bot_id = params.get("botId").and_then(|v| v.as_str()).ok_or_else(|| RpcError {
                code: "InvalidParams".into(),
                message: "缺少 botId".into(),
            })?;
            // requestId 为幂等键（replay-safe）；缺省时用输入哈希降级。
            let input = params.get("input").and_then(|v| v.as_str()).unwrap_or("");
            let request_id = params.get("requestId").and_then(|v| v.as_str()).unwrap_or(input);
            let risk = match params.get("risk").and_then(|v| v.as_str()).unwrap_or("L1") {
                "L0" => Risk::L0, "L1" => Risk::L1, "L2" => Risk::L2, "L3" => Risk::L3,
                other => return Err(RpcError { code: "InvalidParams".into(), message: format!("未知风险：{other}") }),
            };
            let task_id = d.bot_message(bot_id, request_id, input, risk)
                .map_err(|e| RpcError { code: "BotError".into(), message: e.to_string() })?;
            Ok(serde_json::json!({ "taskId": task_id }))
        }
        "abortTask" => {
            let task_id = params.get("taskId").and_then(|v| v.as_str()).ok_or_else(|| RpcError {
                code: "InvalidParams".into(),
                message: "缺少 taskId".into(),
            })?;
            let aborted = d.abort_task(task_id).map_err(|e| rpc_err(&e))?;
            Ok(serde_json::json!({ "aborted": aborted }))
        }
        // M9-P3 skills 注册表（对齐 Agent Skills 规范 + 信任审批）。
        "registerSkill" => {
            let skill_md = params.get("skillMd").and_then(|v| v.as_str()).ok_or_else(|| RpcError {
                code: "InvalidParams".into(),
                message: "缺少 skillMd".into(),
            })?;
            let skill = d.register_skill(skill_md)
                .map_err(|e| RpcError { code: "SkillError".into(), message: e.to_string() })?;
            Ok(serde_json::json!({ "name": skill.name, "trusted": skill.trusted }))
        }
        "listSkills" => {
            let skills = d.list_skills();
            Ok(serde_json::json!({
                "items": skills.iter().map(|s| serde_json::json!({
                    "name": s.name, "description": s.description, "trusted": s.trusted,
                })).collect::<Vec<_>>()
            }))
        }
        "loadSkill" => {
            let name = params.get("name").and_then(|v| v.as_str()).ok_or_else(|| RpcError {
                code: "InvalidParams".into(),
                message: "缺少 name".into(),
            })?;
            let skill = d.load_skill(name)
                .map_err(|e| RpcError { code: "SkillError".into(), message: e.to_string() })?;
            Ok(serde_json::json!({ "name": skill.name, "body": skill.body }))
        }
        "trustSkill" => {
            let name = params.get("name").and_then(|v| v.as_str()).ok_or_else(|| RpcError {
                code: "InvalidParams".into(),
                message: "缺少 name".into(),
            })?;
            d.trust_skill(name)
                .map_err(|e| RpcError { code: "SkillError".into(), message: e.to_string() })?;
            Ok(serde_json::json!({ "ok": true }))
        }
        "matchSkills" => {
            let text = params.get("text").and_then(|v| v.as_str()).unwrap_or("");
            Ok(serde_json::json!({ "matches": d.match_skills(text) }))
        }
        // M9-P3 工具注册表（复刻 Pi registerTool + 信任审批）。
        "registerTool" => {
            let tool: crate::ToolSpec =
                serde_json::from_value(params.get("tool").cloned().unwrap_or(serde_json::Value::Null))
                    .map_err(|e| RpcError { code: "InvalidParams".into(), message: format!("tool 解析失败：{e}") })?;
            let trusted = d.register_tool(tool)
                .map_err(|e| RpcError { code: "ToolError".into(), message: e.to_string() })?;
            Ok(serde_json::json!({ "trusted": trusted }))
        }
        "listTools" => {
            let tools = d.list_tools();
            Ok(serde_json::json!({
                "items": tools.iter().map(|(name, desc, risk, trusted)| serde_json::json!({
                    "name": name, "description": desc, "risk": risk_name(*risk), "trusted": trusted,
                })).collect::<Vec<_>>()
            }))
        }
        "trustTool" => {
            let name = params.get("name").and_then(|v| v.as_str()).ok_or_else(|| RpcError {
                code: "InvalidParams".into(),
                message: "缺少 name".into(),
            })?;
            d.trust_tool(name)
                .map_err(|e| RpcError { code: "ToolError".into(), message: e.to_string() })?;
            Ok(serde_json::json!({ "ok": true }))
        }
        // M9-P5 per-BOT 用量计量。
        "getBotUsage" => {
            let bot_id = params.get("botId").and_then(|v| v.as_str()).ok_or_else(|| RpcError {
                code: "InvalidParams".into(),
                message: "缺少 botId".into(),
            })?;
            let u = d.bot_usage(bot_id)
                .map_err(|e| RpcError { code: "BotError".into(), message: e.to_string() })?;
            Ok(serde_json::json!({
                "messages": u.messages,
                "subagents": u.subagents,
                "total": u.total(),
                "byRisk": { "L0": u.by_risk_l0, "L1": u.by_risk_l1, "L2": u.by_risk_l2, "L3": u.by_risk_l3 },
            }))
        }
        "spawnSubagent" => {
            let bot_id = params.get("botId").and_then(|v| v.as_str()).ok_or_else(|| RpcError {
                code: "InvalidParams".into(),
                message: "缺少 botId".into(),
            })?;
            let spec = parse_task_spec(params)?;
            let risk = match params.get("risk").and_then(|v| v.as_str()).unwrap_or("L1") {
                "L0" => Risk::L0, "L1" => Risk::L1, "L2" => Risk::L2, "L3" => Risk::L3,
                other => return Err(RpcError { code: "InvalidParams".into(), message: format!("未知风险：{other}") }),
            };
            let background = params.get("background").and_then(|v| v.as_bool()).unwrap_or(false);
            let child = d.spawn_subagent(bot_id, spec, risk, background)
                .map_err(|e| RpcError { code: "BotError".into(), message: e.to_string() })?;
            Ok(serde_json::json!({ "childTaskId": child }))
        }
        other => Err(RpcError { code: "MethodNotFound".into(), message: format!("未知方法：{other}") }),
    }
}

fn parse_task_spec(params: &serde_json::Value) -> Result<TaskSpec, RpcError> {
    let id = params.get("id").and_then(|v| v.as_str()).unwrap_or("auto");
    let idempotency_key = params.get("idempotencyKey").and_then(|v| v.as_str()).unwrap_or(id);
    let intent = params.get("intent").and_then(|v| v.as_str()).unwrap_or("");
    let role = params.get("role").and_then(|v| v.as_str()).unwrap_or("assistant");
    let host_fingerprint = params.get("hostFingerprint").and_then(|v| v.as_str()).unwrap_or("self");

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

    Ok(TaskSpec {
        id: id.to_string(),
        idempotency_key: idempotency_key.to_string(),
        intent: intent.to_string(),
        role: role.to_string(),
        host_fingerprint: host_fingerprint.to_string(),
        budget,
    })
}

fn rpc_err(e: &SubmitError) -> RpcError {
    RpcError { code: format!("{e:?}"), message: e.to_string() }
}

fn status_name(s: TaskStatus) -> &'static str {
    use TaskStatus::*;
    match s {
        Queued => "queued",
        Planning => "planning",
        NeedsApproval => "needs_approval",
        Executing => "executing",
        Verifying => "verifying",
        AwaitingHuman => "awaiting_human",
        RollingBack => "rolling_back",
        Completed => "completed",
        RolledBack => "rolled_back",
        Rejected => "rejected",
        Expired => "expired",
        Failed => "failed",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 端到端 roundtrip：起 socket 服务端 → 客户端 submitTask → getStatus。
    #[test]
    fn submit_and_status_roundtrip() {
        let path = std::env::temp_dir().join(format!("ais-agentd-rpc-{}.sock", std::process::id()));
        let path_s = path.to_string_lossy().to_string();
        let _ = std::fs::remove_file(&path_s);

        let serve_path = path_s.clone();
        let handle = std::thread::spawn(move || {
            let daemon = AgentDaemon::new();
            let _ = serve_rpc(daemon, &serve_path);
        });
        // 等 socket 就绪（connect 探测：文件存在 ≠ 服务已 bind，避免竞态）。
        for _ in 0..100 {
            if std::os::unix::net::UnixStream::connect(&path_s).is_ok() { break; }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        // submitTask
        let submitted = ais_rpc::call(&path_s, "submitTask", serde_json::json!({
            "id": "t1", "idempotencyKey": "k1", "intent": "安装 nginx", "role": "changer"
        })).expect("submitTask 应成功");
        let task_id = submitted["taskId"].as_str().unwrap().to_string();
        assert_eq!(task_id, "t1");

        // getStatus
        let status = ais_rpc::call(&path_s, "getStatus", serde_json::json!({ "taskId": task_id }))
            .expect("getStatus 应成功");
        assert_eq!(status["status"], "queued");

        let _ = handle;
        let _ = std::fs::remove_file(&path_s);
    }

    /// 未知方法返回 MethodNotFound 错误。
    #[test]
    fn unknown_method_returns_error() {
        let path = std::env::temp_dir().join(format!("ais-agentd-rpc-{}-unknown.sock", std::process::id()));
        let path_s = path.to_string_lossy().to_string();
        let _ = std::fs::remove_file(&path_s);
        let serve_path = path_s.clone();
        let handle = std::thread::spawn(move || {
            let daemon = AgentDaemon::new();
            let _ = serve_rpc(daemon, &serve_path);
        });
        for _ in 0..100 {
            if std::os::unix::net::UnixStream::connect(&path_s).is_ok() { break; }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let err = ais_rpc::call(&path_s, "noSuchMethod", serde_json::json!({})).expect_err("应返回错误");
        assert!(err.contains("MethodNotFound"), "实际: {err}");
        let _ = handle;
        let _ = std::fs::remove_file(&path_s);
    }
}