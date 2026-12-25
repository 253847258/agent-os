//! ais-rpc 客户端轻封装：把工作台操作映射到 agentd 的 JSON socket 方法。
//!
//! 协议与方法见 docs/ADR-0010、docs/CONSOLE-GTK4.md §3。本模块**不依赖 gtk4**，
//! 在默认（无 gtk4）构建下也会编译，确保 `ais-rpc` 依赖被实际使用（无 unused 警告），
//! 并可直接被后续 `src/ui/*.rs` 与测试复用。
//!
//! 审批判定权仍在宿主（agentd）；本模块只做「发请求 / 收结果」的运输，不判定。

// 骨架阶段：`Backend` 及方法面向后续 `src/ui/*.rs`（对话/时间线/审批视图）消费，
// 尚未被引用。模块级 `allow(dead_code)` 让「本机未接 UI」时 `cargo test --workspace`
// 保持零 warning；UI 图层接入后此标注可移除。
#![allow(dead_code)]

use serde_json::{json, Value};

/// agentd 的 Unix socket 默认路径（对齐 config.schema.json，可经 `AIS_AGENTD_SOCK` 覆盖）。
pub const DEFAULT_SOCKET: &str = "/run/ais/agentd.sock";

/// 工作台回端门面：持有 socket 路径，封装 `ais_rpc::call`。
#[derive(Debug, Clone)]
pub struct Backend {
    socket: String,
}

impl Backend {
    /// 以默认 socket 路径构造（可经 `AIS_AGENTD_SOCK` 环境变量覆盖）。
    pub fn new() -> Self {
        let socket = std::env::var("AIS_AGENTD_SOCK")
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| DEFAULT_SOCKET.to_string());
        Self::with_socket(socket)
    }

    /// 以自定义 socket 路径构造（测试 / 多实例场景）。
    pub fn with_socket(socket: String) -> Self {
        Backend { socket }
    }

    /// 探测 agentd socket 是否可连（不发起 RPC，仅 TCP/Unix 连接试探）。
    ///
    /// 用于 GUI 启动时判断「已连接后端」还是「降级演示模式」。连接成功即关闭，
    /// 避免在 agentd 尚未 ready 时误发请求。
    pub fn probe(&self) -> bool {
        use std::os::unix::net::UnixStream;
        UnixStream::connect(&self.socket).is_ok()
    }

    /// 发起任务 → 返回 `taskId`。params 对齐 contracts/agentd.yaml `submitTask(TaskSpec)`。
    pub fn submit_task(&self, intent: &str, role: &str) -> Result<String, String> {
        let r = ais_rpc::call(
            &self.socket,
            "submitTask",
            json!({ "intent": intent, "role": role }),
        )?;
        r.get("taskId")
            .and_then(Value::as_str)
            .map(|s| s.to_string())
            .ok_or_else(|| "submitTask 响应缺少 taskId".to_string())
    }

    /// 查询任务状态 → 返回 `TaskStatus`（enum 见 agentd.yaml）。
    pub fn get_status(&self, task_id: &str) -> Result<Value, String> {
        ais_rpc::call(&self.socket, "getStatus", json!({ "taskId": task_id }))
    }

    /// 拉取任务审计事件 → `[AuditEvent]`（调用方追加进 `ConsoleState::append_timeline`）。
    pub fn list_events(&self, task_id: &str) -> Result<Value, String> {
        ais_rpc::call(&self.socket, "listEvents", json!({ "taskId": task_id }))
    }

    /// 发起审批请求（宿主侧发出，console 展示）→ 返回 `requestId`。
    pub fn request_approval(
        &self,
        task_id: &str,
        summary: &str,
        approvals_required: u32,
    ) -> Result<String, String> {
        let r = ais_rpc::call(
            &self.socket,
            "requestApproval",
            json!({ "taskId": task_id, "summary": summary, "approvalsRequired": approvals_required }),
        )?;
        r.get("requestId")
            .and_then(Value::as_str)
            .map(|s| s.to_string())
            .ok_or_else(|| "requestApproval 响应缺少 requestId".to_string())
    }

    /// 授/驳审批 → 返回 `ok`。签名与验签在宿主进行，此处仅运输凭证。
    pub fn grant_approval(
        &self,
        request_id: &str,
        nonce: &str,
        approver: &str,
        signed_at_ms: u64,
        signature: &str,
    ) -> Result<Value, String> {
        ais_rpc::call(
            &self.socket,
            "grantApproval",
            json!({
                "requestId": request_id,
                "nonce": nonce,
                "approver": approver,
                "signedAtMs": signed_at_ms,
                "signature": signature,
            }),
        )
    }

    // ---------- M9-P4 终端能力：BOT / skills / 任务图（print & JSON 模式数据源） ----------

    /// 列出全部 BOT（print/JSON 模式的 `bots` 子命令）。
    pub fn list_bots(&self) -> Result<Value, String> {
        ais_rpc::call(&self.socket, "listBots", json!({}))
    }

    /// 列出全部技能（`skills` 子命令）。
    pub fn list_skills(&self) -> Result<Value, String> {
        ais_rpc::call(&self.socket, "listSkills", json!({}))
    }

    /// 任务图快照（`tasks` 子命令）。
    pub fn task_graph(&self) -> Result<Value, String> {
        ais_rpc::call(&self.socket, "getTaskGraph", json!({}))
    }

    /// 向 BOT 提消息（`bot <id> <input>` 子命令）。
    pub fn bot_message(&self, bot_id: &str, request_id: &str, input: &str) -> Result<String, String> {
        let r = ais_rpc::call(
            &self.socket,
            "botMessage",
            json!({ "botId": bot_id, "requestId": request_id, "input": input, "risk": "L1" }),
        )?;
        r.get("taskId")
            .and_then(Value::as_str)
            .map(|s| s.to_string())
            .ok_or_else(|| "botMessage 响应缺少 taskId".to_string())
    }

    /// 创建 BOT（`bot new <name>` 子命令）。
    pub fn create_bot(&self, name: &str, risk_budget: &str) -> Result<String, String> {
        let r = ais_rpc::call(
            &self.socket,
            "createBot",
            json!({ "name": name, "riskBudget": risk_budget }),
        )?;
        r.get("botId")
            .and_then(Value::as_str)
            .map(|s| s.to_string())
            .ok_or_else(|| "createBot 响应缺少 botId".to_string())
    }
}

impl Default for Backend {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backend_uses_default_socket() {
        let b = Backend::new();
        assert_eq!(b.socket, DEFAULT_SOCKET);
    }

    #[test]
    fn backend_accepts_custom_socket() {
        let b = Backend::with_socket("/tmp/test.sock".to_string());
        assert_eq!(b.socket, "/tmp/test.sock");
    }

    #[test]
    fn backend_probe_returns_false_when_socket_missing() {
        // 指向一个不存在的路径：应探测失败（本机测试无需真实 agentd）。
        let b = Backend::with_socket("/tmp/ais-nonexistent-9f8e7d.sock".to_string());
        assert!(!b.probe(), "不存在的 socket 应探测失败");
    }
}