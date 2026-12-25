//! # ais-console：发行版桌面工作台（纯逻辑核心）。
//!
//! 本模块实现工作台的「数据模型 + 审批/时间线协议」纯逻辑，不接真实网络/系统调用：
//!
//! - [`TimelineEvent`]：审计时间线事件（只追加，`seq` 单调递增，`ts_ms` 递增）。
//! - [`ApprovalCard`]：面向人的审批卡；过期后不再出现在待审批列表中。
//! - [`Notification`]：工作台通知，按 [`NotificationLevel`] 严重级别排序。
//! - [`ConsoleState`]：工作台聚合状态；只记录、不判定（submit_approval 不持审批判定权）。
//!
//! 审批判定权与验签位于宿主（ais-core / agentd），工作台仅作为只读审计与录入入口。
//! 参见 `contracts/event.schema.json`、`contracts/approval-request.schema.json`、`contracts/approval.schema.json`。

#![forbid(unsafe_code)]

/// 通知严重级别，数值越大越严重（用于稳定排序）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NotificationLevel {
    /// 提示（信息）。
    Info = 0,
    /// 成功。
    Success = 1,
    /// 警告。
    Warning = 2,
    /// 错误/危险，需立即关注。
    Error = 3,
}

/// 时间线事件种类。`kind` 为稳定字符串标签，
/// 与 `contracts/event.schema.json` 中 `type` 枚举对齐（工作台只读展示）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TimelineKind {
    /// 任务创建。
    TaskCreated,
    /// 任务状态迁移。
    TaskTransition,
    /// 审批请求发出。
    ApprovalRequested,
    /// 审批授予。
    ApprovalGranted,
    /// 审批驳回。
    ApprovalDenied,
    /// 审批过期。
    ApprovalExpired,
    /// 计划提出。
    PlanProposed,
    /// 工具调用。
    ToolCall,
    /// 预算超限。
    BudgetExceeded,
    /// 验证通过。
    VerifyPassed,
    /// 验证失败。
    VerifyFailed,
    /// 回滚执行。
    RollbackExecuted,
    /// 其它/未知种类（向前兼容）。
    Other,
}

impl TimelineKind {
    /// 稳定字符串标签，供审计展示与序列化使用。
    pub fn as_str(&self) -> &'static str {
        match self {
            TimelineKind::TaskCreated => "task.created",
            TimelineKind::TaskTransition => "task.transition",
            TimelineKind::ApprovalRequested => "approval.requested",
            TimelineKind::ApprovalGranted => "approval.granted",
            TimelineKind::ApprovalDenied => "approval.denied",
            TimelineKind::ApprovalExpired => "approval.expired",
            TimelineKind::PlanProposed => "plan.proposed",
            TimelineKind::ToolCall => "tool.call",
            TimelineKind::BudgetExceeded => "budget.exceeded",
            TimelineKind::VerifyPassed => "verify.passed",
            TimelineKind::VerifyFailed => "verify.failed",
            TimelineKind::RollbackExecuted => "rollback.executed",
            TimelineKind::Other => "other",
        }
    }
}

/// 时间线事件：一条只追加审计记录。
///
/// 约定：`seq` 单调递增（自 1 起）、`ts_ms` 单调不减；见 [`ConsoleState::append_timeline`]。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TimelineEvent {
    /// 单调递增序号（从 1 开始）。
    pub seq: u64,
    /// 事件发生时刻，Unix 毫秒时间戳。
    pub ts_ms: u64,
    /// 事件种类。
    pub kind: TimelineKind,
    /// 面向人的一句话摘要。
    pub summary: String,
}

/// 审批卡：面向人展示的一次审批请求。
///
/// 仅携带展示所需信息；`required` 表示所需审批人数（对应合约 `approvalsRequired` ∈ {1,2}），
/// 实际验签与判定由宿主完成，工作台不持判定权。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalCard {
    /// 审批请求 ID（对应 `YsApprovalRequest.id`）。
    pub request_id: String,
    /// 面向人的摘要。
    pub summary: String,
    /// 变更摘要（计划/命令差异的简短说明）。
    pub diff_summary: String,
    /// 过期时刻，Unix 毫秒时间戳；`now >= expires_at_ms` 视为过期。
    pub expires_at_ms: u64,
    /// 所需审批人数（1 或 2）。
    pub required: u32,
}

impl ApprovalCard {
    /// 判断卡片在给定时刻是否已过期（含等于）。
    pub fn is_expired(&self, now_ms: u64) -> bool {
        now_ms >= self.expires_at_ms
    }
}

/// 工作台通知。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notification {
    /// 通知 ID（幂等/去重用）。
    pub id: String,
    /// 严重级别。
    pub level: NotificationLevel,
    /// 通知正文。
    pub body: String,
}

/// 一次审批提交的录入记录（工作台只记录，不判定通过与否）。
///
/// 字段对齐 `contracts/approval.schema.json`（`YsApprovalGrant`）；
/// 验签与绑定字段比对在宿主消费 `signature` 时进行，本结构仅作凭证载体。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalSubmission {
    /// 对应审批请求 ID。
    pub request_id: String,
    /// 审批请求的一次性随机值。
    pub nonce: String,
    /// 审批人身份。
    pub approver: String,
    /// 签名时刻，Unix 毫秒时间戳。
    pub signed_at_ms: u64,
    /// 签名（如 ssh-ed25519 / FIDO2 断言），具体编码见实现文档。
    pub signature: String,
}

/// 工作台聚合状态：时间线（有序）、待审批卡、通知、已录入的审批提交记录。
///
/// 核心不变量：
/// - 时间线按追加顺序有序，`seq` 单调递增、`ts_ms` 单调不减；
/// - `pending_approvals` 自动过滤过期卡片；
/// - `notifications` 按级别降序（更严重在前），同级保持插入稳定；
/// - `submit_approval` 只记录、**不判定**通过与否。
#[derive(Debug, Clone, Default)]
pub struct ConsoleState {
    timeline: Vec<TimelineEvent>,
    approvals: Vec<ApprovalCard>,
    notifications: Vec<Notification>,
    submissions: Vec<ApprovalSubmission>,
}

/// 判断某工作台实体的 `kind` 字符串标签（供测试与展示复用）。
///
/// 这是一个便捷的顶层 helper：给定一个 `TimelineKind` 返回其字符串标签。
/// （等价于 `TimelineKind::as_str`，保留为显式 API 以免调用方直接依赖枚举方法。）
pub fn kind_str(kind: &TimelineKind) -> &'static str {
    kind.as_str()
}

impl ConsoleState {
    /// 创建空的工作台状态。
    pub fn new() -> Self {
        Self {
            timeline: Vec::new(),
            approvals: Vec::new(),
            notifications: Vec::new(),
            submissions: Vec::new(),
        }
    }

    /// 追加一条时间线事件。
    ///
    /// `seq` 自动分配为当前条数 + 1（从 1 开始）。为了保证时间线的有序性，
    /// `ts_ms` 必须不小于已有最后一条的 `ts_ms`；若传入更早的时间戳，会把它钳制到
    /// 上一条的 `ts_ms`（时间线单调不减）。返回分配后的完整 [`TimelineEvent`]。
    pub fn append_timeline(&mut self, ts_ms: u64, kind: TimelineKind, summary: impl Into<String>) -> TimelineEvent {
        let seq = (self.timeline.len() as u64) + 1;
        // 时间线单调不减：钳制早于上一条的时间戳。
        let ts_ms = match self.timeline.last() {
            Some(last) if last.ts_ms > ts_ms => last.ts_ms,
            _ => ts_ms,
        };
        let event = TimelineEvent {
            seq,
            ts_ms,
            kind,
            summary: summary.into(),
        };
        self.timeline.push(event.clone());
        event
    }

    /// 只读引用全部时间线事件（按追加顺序，即 `seq` 升序）。
    pub fn timeline(&self) -> &[TimelineEvent] {
        &self.timeline
    }

    /// 登记一张审批卡。
    ///
    /// `required` 会被钳制到 [1, 2]（合约 `approvalsRequired` 枚举值域）。
    pub fn add_approval(
        &mut self,
        request_id: impl Into<String>,
        summary: impl Into<String>,
        diff_summary: impl Into<String>,
        expires_at_ms: u64,
        required: u32,
    ) {
        let required = required.clamp(1, 2);
        self.approvals.push(ApprovalCard {
            request_id: request_id.into(),
            summary: summary.into(),
            diff_summary: diff_summary.into(),
            expires_at_ms,
            required,
        });
    }

    /// 返回给定时刻尚未过期的待审批卡片（保持登记顺序）。
    pub fn pending_approvals(&self, now_ms: u64) -> Vec<&ApprovalCard> {
        self.approvals
            .iter()
            .filter(|card| !card.is_expired(now_ms))
            .collect()
    }

    /// 已录入的审批提交记录（只读、按提交顺序）。
    pub fn submissions(&self) -> &[ApprovalSubmission] {
        &self.submissions
    }

    /// 提交一次审批：**只记录，不判定通过与否**。
    ///
    /// 判定权在宿主；本方法仅把凭证按提交顺序登记，返回登记后的记录。
    pub fn submit_approval(
        &mut self,
        request_id: impl Into<String>,
        nonce: impl Into<String>,
        approver: impl Into<String>,
        signed_at_ms: u64,
        signature: impl Into<String>,
    ) -> ApprovalSubmission {
        let submission = ApprovalSubmission {
            request_id: request_id.into(),
            nonce: nonce.into(),
            approver: approver.into(),
            signed_at_ms,
            signature: signature.into(),
        };
        self.submissions.push(submission.clone());
        submission
    }

    /// 添加一条通知。
    ///
    /// 是否已存在同 `id` 不在本层去重（去重属上游职责）。
    pub fn add_notification(&mut self, id: impl Into<String>, level: NotificationLevel, body: impl Into<String>) {
        self.notifications.push(Notification {
            id: id.into(),
            level,
            body: body.into(),
        });
    }

    /// 返回按级别降序（更严重在前）的通知；同级保持插入顺序（稳定排序）。
    pub fn notifications(&self) -> Vec<&Notification> {
        let mut v: Vec<&Notification> = self.notifications.iter().collect();
        // sort_by_key + Reverse：稳定降序（同级保持插入顺序）。
        v.sort_by_key(|a| std::cmp::Reverse(a.level));
        v
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn now() -> u64 {
        1_700_000_000_000
    }

    // ---------- 时间线 ----------

    #[test]
    fn timeline_seq_monotonic_and_ordered() {
        let mut st = ConsoleState::new();
        let e1 = st.append_timeline(100, TimelineKind::TaskCreated, "创建任务");
        let e2 = st.append_timeline(200, TimelineKind::PlanProposed, "提出计划");
        let e3 = st.append_timeline(300, TimelineKind::VerifyPassed, "验证通过");

        assert_eq!(e1.seq, 1);
        assert_eq!(e2.seq, 2);
        assert_eq!(e3.seq, 3);

        let t = st.timeline();
        assert_eq!(t.len(), 3);
        // 严格按追加顺序（seq 升序）。
        for w in t.windows(2) {
            assert!(w[0].seq < w[1].seq, "seq 必须单调递增");
        }
        // 时间戳也单调不减。
        for w in t.windows(2) {
            assert!(w[0].ts_ms <= w[1].ts_ms, "ts_ms 必须单调不减");
        }
    }

    #[test]
    fn timeline_clamps_backwards_ts_to_stay_ordered() {
        let mut st = ConsoleState::new();
        st.append_timeline(500, TimelineKind::TaskCreated, "第一条");
        // 传入早于上一条的时间戳，应被钳制到 500，保证有序。
        let e = st.append_timeline(100, TimelineKind::TaskTransition, "乱序时间戳");
        assert_eq!(e.ts_ms, 500);
        // 时间线仍有序。
        let t = st.timeline();
        assert!(t[0].ts_ms <= t[1].ts_ms);
    }

    #[test]
    fn kind_labels_align_with_contract() {
        assert_eq!(kind_str(&TimelineKind::TaskCreated), "task.created");
        assert_eq!(kind_str(&TimelineKind::ApprovalRequested), "approval.requested");
        assert_eq!(kind_str(&TimelineKind::ApprovalExpired), "approval.expired");
        assert_eq!(kind_str(&TimelineKind::Other), "other");
    }

    // ---------- 审批卡 ----------

    #[test]
    fn approval_filter_by_expiry() {
        let mut st = ConsoleState::new();
        // 未过期（未来 1000）。
        st.add_approval("a1", "部署到生产", "新增 3 条命令", now() + 1000, 2);
        // 恰好到期（now 即过期）。
        st.add_approval("a2", "删除目录", "rm 1 条命令", now(), 1);
        // 已过期。
        st.add_approval("a3", "旧审批", "过期 diff", now() - 1, 1);

        let pending = st.pending_approvals(now());
        let ids: Vec<&str> = pending.iter().map(|c| c.request_id.as_str()).collect();
        assert_eq!(ids, vec!["a1"]);
    }

    #[test]
    fn approval_required_clamped_to_1_or_2() {
        let mut st = ConsoleState::new();
        st.add_approval("low", "s", "d", now() + 10, 0);
        st.add_approval("high", "s", "d", now() + 10, 99);
        let pending = st.pending_approvals(now());
        assert_eq!(pending[0].required, 1);
        assert_eq!(pending[1].required, 2);
    }

    #[test]
    fn approval_is_expired_boundary() {
        let card = ApprovalCard {
            request_id: "x".into(),
            summary: "s".into(),
            diff_summary: "d".into(),
            expires_at_ms: 100,
            required: 1,
        };
        assert!(!card.is_expired(99));
        assert!(card.is_expired(100), "等于 expires_at_ms 应视为过期");
        assert!(card.is_expired(101));
    }

    // ---------- 审批提交（只记录，不判定） ----------

    #[test]
    fn submit_approval_records_only() {
        let mut st = ConsoleState::new();
        let s = st.submit_approval("a1", "nonce-1", "alice", now(), "sig-hex");

        assert_eq!(s.request_id, "a1");
        assert_eq!(s.approver, "alice");

        // 只记录：提交记录存在，但仍不改变任何“判定”状态。
        let subs = st.submissions();
        assert_eq!(subs.len(), 1);
        assert_eq!(subs[0].nonce, "nonce-1");
        assert_eq!(subs[0].signature, "sig-hex");
        // 不持判定权：提交并不清空待审批卡。
        assert_eq!(st.pending_approvals(now()).len(), 0, "本测试无卡片，仅验证记录行为");
    }

    // ---------- 通知排序 ----------

    #[test]
    fn notifications_sorted_by_level_desc() {
        let mut st = ConsoleState::new();
        st.add_notification("n1", NotificationLevel::Info, "info");
        st.add_notification("n2", NotificationLevel::Error, "error");
        st.add_notification("n3", NotificationLevel::Warning, "warn");
        st.add_notification("n4", NotificationLevel::Success, "ok");

        let levels: Vec<NotificationLevel> = st.notifications().iter().map(|n| n.level).collect();
        assert_eq!(
            levels,
            vec![
                NotificationLevel::Error,
                NotificationLevel::Warning,
                NotificationLevel::Success,
                NotificationLevel::Info,
            ]
        );
    }

    #[test]
    fn notifications_stable_for_equal_levels() {
        let mut st = ConsoleState::new();
        st.add_notification("a", NotificationLevel::Warning, "先来的警告");
        st.add_notification("b", NotificationLevel::Warning, "后来的警告");
        let ids: Vec<&str> = st.notifications().iter().map(|n| n.id.as_str()).collect();
        // 同级保持插入顺序（稳定）。
        assert_eq!(ids, vec!["a", "b"]);
    }

    #[test]
    fn empty_state_has_no_pending_or_notifications() {
        let st = ConsoleState::new();
        assert!(st.timeline().is_empty());
        assert!(st.pending_approvals(now()).is_empty());
        assert!(st.notifications().is_empty());
        assert!(st.submissions().is_empty());
    }
}