//! ais-alertd：告警与自愈守护（M9-S3 告警自愈的安全核心）。
//!
//! 对齐规划书《PI BOT 调研与适配度规划书》§5 L5 层（ongrid 模式：告警→根因→修复）：
//! 监控源（Prometheus/主机探针）上报告警 → 本服务去重/分级 → 自愈动作提议 →
//! **默认拒绝**，须本机管理员批准后才执行。连续自愈失败触发**熔断**（open），
//! 冷却后 half-open 试探——对齐 ais-core 的 circuit 语义，防止坏修复风暴。
//!
//! 安全语义（Agent OS 红线，无绕过通道）：
//! 1. 自愈动作默认拒绝：提议 → Pending，批准才执行，驳回不可再批；
//! 2. 熔断：同源自愈连续失败达阈值 → 熔断（新动作直接拒绝），冷却后恢复；
//! 3. 告警去重：(source, metric) 冷却窗口内合并为同一告警；
//! 4. 幂等：同一 (alert_id, action_seq) 重复提议返回同一判定。

pub mod rpc;

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// 告警严重度。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Info,
    Warning,
    Critical,
}

impl Severity {
    pub fn as_str(&self) -> &'static str {
        match self {
            Severity::Info => "info",
            Severity::Warning => "warning",
            Severity::Critical => "critical",
        }
    }
}

/// 一条告警记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlertRecord {
    pub alert_id: String,
    /// 监控源（如 prometheus / host-probe）。
    pub source: String,
    /// 指标/指纹（如 cpu_usage / disk_full / service_down:nginx）。
    pub metric: String,
    pub severity: Severity,
    pub message: String,
    pub first_seen_ms: u64,
    /// 合并的重复上报次数。
    pub count: u64,
}

/// 自愈动作判定。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Decision {
    /// 已批准：可执行。
    Approved,
    /// 需审批：默认拒绝，未批不执行。
    Pending { approval_id: String },
    /// 已驳回 / 熔断拒绝：不可执行。
    Denied,
}

/// 自愈动作登记项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HealAction {
    pub approval_id: String,
    pub alert_id: String,
    /// 动作描述（如「重启 nginx 服务」）。
    pub description: String,
    /// 动作风险（对齐 ais-core Risk）。
    pub risk: ais_core::Risk,
    /// 修复命令清单（可选；非空时每条命令须另经 sshguard 命令级审批）。
    pub commands: Vec<String>,
    /// sshguard 侧的命令审批 id（与 commands 一一对应；预检时生成）。
    pub command_approvals: Vec<String>,
    pub decision: Decision,
}

/// 熔断器状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CircuitState {
    /// 正常放行（仍受审批守卫约束）。
    Closed,
    /// 熔断：新动作直接拒绝。
    Open,
    /// 半开：允许试探一个动作，成功转 Closed，失败回 Open。
    HalfOpen,
}

impl CircuitState {
    pub fn as_str(&self) -> &'static str {
        match self {
            CircuitState::Closed => "closed",
            CircuitState::Open => "open",
            CircuitState::HalfOpen => "halfOpen",
        }
    }
}

/// 告警与自愈守护。
pub struct AlertDaemon {
    /// alert_id → 告警。
    alerts: HashMap<String, AlertRecord>,
    /// (source, metric) → alert_id（去重索引）。
    fingerprint_index: HashMap<(String, String), String>,
    /// approval_id → 自愈动作。
    actions: HashMap<String, HealAction>,
    /// 熔断状态：按 source 维度（同一监控源的坏修复风暴互不影响）。
    circuits: HashMap<String, CircuitState>,
    /// 熔断计数：source → 连续失败次数。
    failures: HashMap<String, u32>,
    /// source → 熔断 open 的开始时刻（冷却判定）。
    opened_at_ms: HashMap<String, u64>,
    /// 去重冷却窗口（毫秒）。
    dedup_window_ms: u64,
    /// 熔断阈值（连续失败次数）。
    circuit_threshold: u32,
    /// 熔断冷却时长（毫秒）。
    circuit_cooldown_ms: u64,
    /// sshguard socket（自愈命令预检联动；None = 不联动）。
    sshguard_sock: Option<String>,
    /// 命令预检会话序号（alert-{alert_id} 会话内递增）。
    command_seq: u64,
    seq: u64,
}

impl Default for AlertDaemon {
    fn default() -> Self {
        Self::new()
    }
}

impl AlertDaemon {
    pub fn new() -> Self {
        AlertDaemon {
            alerts: HashMap::new(),
            fingerprint_index: HashMap::new(),
            actions: HashMap::new(),
            circuits: HashMap::new(),
            failures: HashMap::new(),
            opened_at_ms: HashMap::new(),
            dedup_window_ms: 5 * 60_000, // 5 分钟合并窗口
            circuit_threshold: 3,
            circuit_cooldown_ms: 60_000, // 1 分钟冷却
            sshguard_sock: None,
            command_seq: 0,
            seq: 0,
        }
    }

    /// 联动 sshguard：自愈修复命令在批准前先经命令级审批预检。
    pub fn with_sshguard(mut self, sock: String) -> Self {
        self.sshguard_sock = Some(sock);
        self
    }

    /// 测试/策略定制：调整去重窗口与熔断参数。
    pub fn with_policy(mut self, dedup_window_ms: u64, threshold: u32, cooldown_ms: u64) -> Self {
        self.dedup_window_ms = dedup_window_ms;
        self.circuit_threshold = threshold;
        self.circuit_cooldown_ms = cooldown_ms;
        self
    }

    /// 上报一条告警：
    /// - 同 (source, metric) 在冷却窗口内 → 合并（count+1，返回同一 alert_id）；
    /// - 窗口外或新指纹 → 新建告警。
    pub fn report(
        &mut self,
        source: &str,
        metric: &str,
        severity: Severity,
        message: &str,
        now_ms: u64,
    ) -> AlertRecord {
        let key = (source.to_string(), metric.to_string());
        if let Some(existing_id) = self.fingerprint_index.get(&key) {
            let alert = self.alerts.get_mut(existing_id).expect("索引应命中");
            if now_ms < alert.first_seen_ms + self.dedup_window_ms {
                alert.count += 1;
                // 严重度取更严重者（升级不降级）。
                if severity > alert.severity {
                    alert.severity = severity;
                }
                return alert.clone();
            }
        }
        self.seq += 1;
        // alert_id 唯一（含 seq）；(source, metric) 是去重指纹（见 fingerprint_index）。
        let alert_id = format!("alert-{}-{}-{}", source, metric, self.seq);
        let alert = AlertRecord {
            alert_id: alert_id.clone(),
            source: source.to_string(),
            metric: metric.to_string(),
            severity,
            message: message.to_string(),
            first_seen_ms: now_ms,
            count: 1,
        };
        self.alerts.insert(alert_id.clone(), alert.clone());
        self.fingerprint_index.insert(key, alert_id);
        alert
    }

    /// 提议自愈动作：
    /// - 熔断中（Open）→ Denied（新动作直接拒绝，坏修复风暴防护）；
    /// - 正常/半开 → Pending（默认拒绝，须批准）。
    ///
    /// 幂等：同一 approval_id 重复返回同一判定。
    pub fn propose_heal(
        &mut self,
        approval_id: &str,
        alert_id: &str,
        description: &str,
        risk: ais_core::Risk,
        now_ms: u64,
    ) -> Decision {
        if let Some(existing) = self.actions.get(approval_id) {
            return existing.decision.clone();
        }
        // 熔断判定。
        if let Some(source) = self.alerts.get(alert_id).map(|a| a.source.clone()) {
            let state = self.circuit_state(&source, now_ms);
            if state == CircuitState::Open {
                let decision = Decision::Denied;
                self.actions.insert(
                    approval_id.to_string(),
                    HealAction {
                        approval_id: approval_id.to_string(),
                        alert_id: alert_id.to_string(),
                        description: description.to_string(),
                        risk,
                        commands: vec![],
                        command_approvals: vec![],
                        decision: decision.clone(),
                    },
                );
                return decision;
            }
        }
        let decision = Decision::Pending { approval_id: approval_id.to_string() };
        self.actions.insert(
            approval_id.to_string(),
            HealAction {
                approval_id: approval_id.to_string(),
                alert_id: alert_id.to_string(),
                description: description.to_string(),
                risk,
                commands: vec![],
                command_approvals: vec![],
                decision: decision.clone(),
            },
        );
        decision
    }

    /// 提议自愈动作并**预检修复命令**（S3 深度联动）：
    /// 每条修复命令发 sshguard `checkCommand` 生成命令级审批项——自愈动作批准
    /// 与命令放行是**两个独立审批**（双保险：动作批准 ≠ 命令放行）。
    ///
    /// 返回 (动作判定, 命令审批 id 列表)。未配置 sshguard 时命令预检跳过。
    pub fn propose_heal_with_commands(
        &mut self,
        approval_id: &str,
        alert_id: &str,
        description: &str,
        risk: ais_core::Risk,
        commands: Vec<String>,
        now_ms: u64,
    ) -> (Decision, Vec<String>) {
        let decision = self.propose_heal(approval_id, alert_id, description, risk, now_ms);
        let mut command_approvals = Vec::new();
        if let (Some(sock), true) = (&self.sshguard_sock, !commands.is_empty()) {
            let session = format!("alert-{alert_id}");
            for cmd in &commands {
                self.command_seq += 1;
                let r = ais_rpc::call(
                    sock,
                    "checkCommand",
                    serde_json::json!({ "sessionId": session, "seq": self.command_seq, "command": cmd }),
                );
                if let Ok(resp) = r {
                    if let Some(id) = resp.get("approvalId").and_then(|v| v.as_str()) {
                        command_approvals.push(id.to_string());
                    }
                }
            }
        }
        // 回填命令清单与审批 id。
        if let Some(action) = self.actions.get_mut(approval_id) {
            action.commands = commands;
            action.command_approvals = command_approvals.clone();
        }
        (decision, command_approvals)
    }

    /// 批准自愈动作 → Approved（熔断中批准也拒绝：Open 期间不可执行）。
    pub fn approve(&mut self, approval_id: &str, now_ms: u64) -> Decision {
        let source = self
            .actions
            .get(approval_id)
            .and_then(|a| self.alerts.get(&a.alert_id))
            .map(|al| al.source.clone());
        if let Some(src) = &source {
            if self.circuit_state(src, now_ms) == CircuitState::Open {
                return Decision::Denied;
            }
        }
        match self.actions.get_mut(approval_id) {
            Some(a) => {
                if matches!(a.decision, Decision::Pending { .. }) {
                    a.decision = Decision::Approved;
                }
                a.decision.clone()
            }
            None => Decision::Denied,
        }
    }

    /// 驳回 → Denied（驳回后不可再批）。
    pub fn deny(&mut self, approval_id: &str) -> Decision {
        match self.actions.get_mut(approval_id) {
            Some(a) => {
                a.decision = Decision::Denied;
                a.decision.clone()
            }
            None => Decision::Denied,
        }
    }

    /// 记录一次自愈执行结果（宿主执行后回填）：
    /// - 失败：连续失败 +1，达阈值 → 熔断 open（记录 opened_at）；
    /// - 成功：清零，熔断转 Closed（half-open 试探成功）。
    pub fn record_outcome(&mut self, approval_id: &str, success: bool, now_ms: u64) {
        let Some(action) = self.actions.get(approval_id) else { return };
        let Some(alert) = self.alerts.get(&action.alert_id) else { return };
        let source = alert.source.clone();
        if success {
            self.failures.insert(source.clone(), 0);
            self.circuits.insert(source.clone(), CircuitState::Closed);
        } else {
            let n = self.failures.entry(source.clone()).or_insert(0);
            *n += 1;
            if *n >= self.circuit_threshold {
                self.circuits.insert(source.clone(), CircuitState::Open);
                self.opened_at_ms.insert(source.clone(), now_ms);
            }
        }
    }

    /// 当前熔断状态（冷却到期的 Open 自动转 HalfOpen）。
    pub fn circuit_state(&self, source: &str, now_ms: u64) -> CircuitState {
        match self.circuits.get(source).copied().unwrap_or(CircuitState::Closed) {
            CircuitState::Open => {
                let opened = self.opened_at_ms.get(source).copied().unwrap_or(0);
                if now_ms >= opened + self.circuit_cooldown_ms {
                    CircuitState::HalfOpen
                } else {
                    CircuitState::Open
                }
            }
            other => other,
        }
    }

    /// 待审批自愈动作（consoled 审批卡数据源），按风险降序（高风险优先）。
    pub fn pending_actions(&self) -> Vec<&HealAction> {
        let mut v: Vec<&HealAction> = self
            .actions
            .values()
            .filter(|a| matches!(a.decision, Decision::Pending { .. }))
            .collect();
        v.sort_by_key(|a| std::cmp::Reverse(risk_level(a.risk)));
        v
    }

    /// 告警列表（按严重度降序，同级按首见时间升序）。
    pub fn alerts(&self) -> Vec<&AlertRecord> {
        let mut v: Vec<&AlertRecord> = self.alerts.values().collect();
        v.sort_by(|a, b| {
            b.severity
                .cmp(&a.severity)
                .then(a.first_seen_ms.cmp(&b.first_seen_ms))
        });
        v
    }

    /// 按 approval_id 取自愈动作。
    pub fn get_action(&self, approval_id: &str) -> Option<&HealAction> {
        self.actions.get(approval_id)
    }
}

fn risk_level(r: ais_core::Risk) -> u32 {
    match r {
        ais_core::Risk::L0 => 0,
        ais_core::Risk::L1 => 1,
        ais_core::Risk::L2 => 2,
        ais_core::Risk::L3 => 3,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_alerts_merge_within_window() {
        let mut d = AlertDaemon::new();
        let a1 = d.report("prometheus", "disk_full", Severity::Warning, "磁盘 90%", 1000);
        let a2 = d.report("prometheus", "disk_full", Severity::Critical, "磁盘 98%", 2000);
        assert_eq!(a1.alert_id, a2.alert_id, "窗口内应合并");
        assert_eq!(a2.count, 2);
        assert_eq!(a2.severity, Severity::Critical, "严重度升级");
        // 窗口外：新告警。
        let a3 = d.report("prometheus", "disk_full", Severity::Info, "磁盘 80%", 10_000_000);
        assert_ne!(a1.alert_id, a3.alert_id);
    }

    #[test]
    fn heal_action_default_deny_then_approve() {
        let mut d = AlertDaemon::new();
        let alert = d.report("host-probe", "service_down:nginx", Severity::Critical, "nginx 挂", 1000);
        let decision = d.propose_heal("h1", &alert.alert_id, "重启 nginx", ais_core::Risk::L1, 2000);
        assert!(matches!(decision, Decision::Pending { .. }), "默认拒绝");
        let r = d.approve("h1", 3000);
        assert_eq!(r, Decision::Approved);
    }

    #[test]
    fn denied_cannot_be_approved_later() {
        let mut d = AlertDaemon::new();
        let alert = d.report("s", "m", Severity::Warning, "x", 0);
        d.propose_heal("h1", &alert.alert_id, "动作", ais_core::Risk::L1, 100);
        assert_eq!(d.deny("h1"), Decision::Denied);
        assert_eq!(d.approve("h1", 200), Decision::Denied);
    }

    #[test]
    fn circuit_breaks_after_threshold_failures() {
        let mut d = AlertDaemon::new().with_policy(60_000, 2, 60_000);
        let alert = d.report("src-a", "m1", Severity::Warning, "x", 0);
        // 两次失败 → 熔断。
        d.propose_heal("h1", &alert.alert_id, "fix 1", ais_core::Risk::L1, 100);
        d.record_outcome("h1", false, 200);
        d.propose_heal("h2", &alert.alert_id, "fix 2", ais_core::Risk::L1, 300);
        d.record_outcome("h2", false, 400);
        assert_eq!(d.circuit_state("src-a", 500), CircuitState::Open);

        // 熔断中：新动作直接拒绝。
        let decision = d.propose_heal("h3", &alert.alert_id, "fix 3", ais_core::Risk::L1, 600);
        assert_eq!(decision, Decision::Denied, "熔断中直接拒绝");
        // 熔断中批准也拒绝。
        assert_eq!(d.approve("h2", 700), Decision::Denied);

        // 冷却后 half-open。
        assert_eq!(d.circuit_state("src-a", 61_000), CircuitState::HalfOpen);
        // half-open 试探成功 → Closed。
        d.propose_heal("h4", &alert.alert_id, "fix 4", ais_core::Risk::L1, 61_000);
        d.record_outcome("h4", true, 62_000);
        assert_eq!(d.circuit_state("src-a", 62_000), CircuitState::Closed);
    }

    #[test]
    fn circuits_are_per_source_isolated() {
        let mut d = AlertDaemon::new().with_policy(60_000, 1, 60_000);
        let alert_a = d.report("src-a", "m", Severity::Warning, "x", 0);
        d.report("src-b", "m", Severity::Warning, "x", 0);
        d.propose_heal("h1", &alert_a.alert_id, "fix", ais_core::Risk::L1, 100);
        d.record_outcome("h1", false, 200);
        assert_eq!(d.circuit_state("src-a", 300), CircuitState::Open);
        assert_eq!(d.circuit_state("src-b", 300), CircuitState::Closed, "不同源隔离");
    }

    #[test]
    fn pending_sorted_by_risk_desc() {
        let mut d = AlertDaemon::new();
        let alert = d.report("s", "m1", Severity::Warning, "x", 0);
        d.propose_heal("h-low", &alert.alert_id, "低", ais_core::Risk::L1, 100);
        d.propose_heal("h-high", &alert.alert_id, "高", ais_core::Risk::L3, 100);
        let pending = d.pending_actions();
        assert_eq!(pending[0].approval_id, "h-high", "高风险优先");
        assert_eq!(pending[1].approval_id, "h-low");
    }

    #[test]
    fn alerts_sorted_by_severity() {
        let mut d = AlertDaemon::new();
        d.report("s", "m1", Severity::Info, "x", 100);
        d.report("s", "m2", Severity::Critical, "x", 200);
        d.report("s", "m3", Severity::Warning, "x", 300);
        let list = d.alerts();
        assert_eq!(list[0].severity, Severity::Critical);
        assert_eq!(list[1].severity, Severity::Warning);
        assert_eq!(list[2].severity, Severity::Info);
    }

    #[test]
    fn heal_commands_are_prechecked_via_sshguard() {
        // 起真实 sshguard socket。
        let dir = std::env::temp_dir().join(format!("ais-alertd-ssh-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sock = dir.join("sshguard.sock");
        let sock_s = sock.to_string_lossy().to_string();
        let _ = std::fs::remove_file(&sock_s);
        let serve_sock = sock_s.clone();
        let handle = std::thread::spawn(move || {
            let _ = ais_sshguard::rpc::serve_rpc(ais_sshguard::CommandGuard::new(), &serve_sock);
        });
        for _ in 0..200 {
            if std::os::unix::net::UnixStream::connect(&sock_s).is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }

        let mut d = AlertDaemon::new().with_sshguard(sock_s.clone());
        let alert = d.report("prom", "service_down", Severity::Critical, "x", 0);
        let (decision, command_approvals) = d.propose_heal_with_commands(
            "h1",
            &alert.alert_id,
            "重启服务",
            ais_core::Risk::L1,
            vec!["systemctl restart nginx".to_string()],
            100,
        );
        assert!(matches!(decision, Decision::Pending { .. }));
        assert_eq!(command_approvals.len(), 1, "1 条命令 → 1 个命令审批项");

        // sshguard 侧：命令待审批（双层独立）。
        let pending = ais_rpc::call(&sock_s, "getPending", serde_json::json!({})).unwrap();
        assert_eq!(pending["items"].as_array().unwrap().len(), 1);
        assert_eq!(pending["items"][0]["command"], "systemctl restart nginx");

        // 批准自愈动作 ≠ 命令放行：sshguard 侧命令仍 pending。
        assert_eq!(d.approve("h1", 200), Decision::Approved);
        let pending = ais_rpc::call(&sock_s, "getPending", serde_json::json!({})).unwrap();
        assert_eq!(pending["items"].as_array().unwrap().len(), 1, "命令审批独立于动作审批");

        let _ = handle;
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn heal_without_sshguard_skips_precheck() {
        let mut d = AlertDaemon::new(); // 未配置 sshguard。
        let alert = d.report("s", "m", Severity::Warning, "x", 0);
        let (decision, approvals) = d.propose_heal_with_commands(
            "h1",
            &alert.alert_id,
            "修复",
            ais_core::Risk::L1,
            vec!["cmd".to_string()],
            100,
        );
        assert!(matches!(decision, Decision::Pending { .. }));
        assert!(approvals.is_empty(), "未配置 sshguard 跳过预检");
        // 命令清单仍记录在动作上。
        assert_eq!(d.get_action("h1").unwrap().commands, vec!["cmd".to_string()]);
    }
}