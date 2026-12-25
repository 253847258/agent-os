//! 原升 Agent OS 共享领域类型与状态机（M1 纵切核心）。
//!
//! 与规划方案 5.4 状态机一致；所有状态迁移必须经 [`transition`]；
//! 未知故障一律 [`on_unknown_fault`] → `AwaitingHuman`。

use serde::{Deserialize, Serialize};

/// 运行时风险等级（见规划 7.2 审批矩阵）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Risk {
    L0,
    L1,
    L2,
    L3,
}

/// 任务与运行状态（与 contracts/agentd.yaml、event.schema.json 同步）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TaskStatus {
    Queued,
    Planning,
    NeedsApproval,
    Executing,
    Verifying,
    AwaitingHuman,
    RollingBack,
    Completed,
    RolledBack,
    Rejected,
    Expired,
    Failed,
}

/// 步骤种类（探针/变更/验证）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum StepKind {
    Probe,
    Change,
    Verify,
}

/// 任务预算：超限进入 AwaitingHuman。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Budget {
    pub max_turns: u32,
    pub max_tokens: u64,
    pub max_wall_ms: u64,
    pub max_failures: u32,
    /// 熔断阈值：连续失败次数达到该值即「熔断」（open）。
    /// 与 `max_failures` 解耦：`max_failures` 为任务总失败预算，
    /// 此字段决定相邻失败何时触发熔断（默认等于 `max_failures`）。
    pub circuit_break_threshold: u32,
    /// 熔断冷却时长（毫秒）：open 状态持续这么久后进入 half-open 试探。
    pub circuit_break_cooldown_ms: u64,
}

impl Default for Budget {
    fn default() -> Self {
        Budget {
            max_turns: 40,
            max_tokens: 120_000,
            max_wall_ms: 1_800_000,
            max_failures: 3,
            circuit_break_threshold: 3,
            circuit_break_cooldown_ms: 30_000,
        }
    }
}

/// 任务规格（对应 contracts/agentd.yaml 的 task）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskSpec {
    pub id: String,
    pub idempotency_key: String,
    pub intent: String,
    pub role: String,
    pub host_fingerprint: String,
    pub budget: Budget,
}

/// 允许的迁移表（只读；无自环）。
pub const TRANSITIONS: &[(TaskStatus, &[TaskStatus])] = &[
    (TaskStatus::Queued, &[TaskStatus::Planning]),
    (TaskStatus::Planning, &[TaskStatus::NeedsApproval, TaskStatus::Rejected, TaskStatus::AwaitingHuman]),
    (TaskStatus::NeedsApproval, &[TaskStatus::Executing, TaskStatus::Expired, TaskStatus::Rejected]),
    (TaskStatus::Executing, &[TaskStatus::Verifying, TaskStatus::AwaitingHuman, TaskStatus::RollingBack, TaskStatus::Failed]),
    (TaskStatus::Verifying, &[TaskStatus::Completed, TaskStatus::RollingBack, TaskStatus::AwaitingHuman]),
    (TaskStatus::AwaitingHuman, &[TaskStatus::Executing, TaskStatus::RollingBack, TaskStatus::Rejected]),
    (TaskStatus::RollingBack, &[TaskStatus::RolledBack, TaskStatus::AwaitingHuman, TaskStatus::Failed]),
    (TaskStatus::Expired, &[TaskStatus::Rejected]),
];

/// 终态集合。
pub const TERMINAL: &[TaskStatus] = &[TaskStatus::Completed, TaskStatus::RolledBack, TaskStatus::Rejected, TaskStatus::Failed];

/// 判断 `from -> to` 是否允许。
pub fn can_transition(from: TaskStatus, to: TaskStatus) -> bool {
    if from == to {
        return false;
    }
    TRANSITIONS
        .iter()
        .find(|(f, _)| *f == from)
        .map(|(_, targets)| targets.contains(&to))
        .unwrap_or(false)
}

/// 执行迁移；不允许则返回 `Ok(false)` 并保持原状态。
pub fn transition(from: TaskStatus, to: TaskStatus) -> bool {
    can_transition(from, to)
}

/// 未知故障的默认去处：非终态一律转人工处置。
pub fn on_unknown_fault(current: TaskStatus) -> TaskStatus {
    if TERMINAL.contains(&current) {
        current
    } else {
        TaskStatus::AwaitingHuman
    }
}

/// 「验证失败 → 回滚」决策（F6 驱动逻辑）。
///
/// `Verifying` 阶段验证步骤失败时，决定下一步去向：
/// - 该步骤已有计划回滚动作（`has_rollback == true`）→ 进入 `RollingBack`；
/// - 无可用回滚 → 直接交给人工（`AwaitingHuman`）。
///
/// 纯函数，不改变状态；调用方随后用 [`can_transition`] 校验该迁移合法。
pub fn after_verify_failure(has_rollback: bool) -> TaskStatus {
    if has_rollback {
        TaskStatus::RollingBack
    } else {
        TaskStatus::AwaitingHuman
    }
}

/// 「回滚失败」兜底（F7 驱动逻辑）：恒返回 `AwaitingHuman`，绝不自动重入回滚，
/// 从而表达「回滚失败不无限重试」。
pub fn after_rollback_failure() -> TaskStatus {
    TaskStatus::AwaitingHuman
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mainline_flow() {
        assert!(transition(TaskStatus::Queued, TaskStatus::Planning));
        assert!(transition(TaskStatus::Planning, TaskStatus::NeedsApproval));
        assert!(transition(TaskStatus::NeedsApproval, TaskStatus::Executing));
        assert!(transition(TaskStatus::Executing, TaskStatus::Verifying));
        assert!(transition(TaskStatus::Verifying, TaskStatus::Completed));
    }

    #[test]
    fn illegal_transition_rejected() {
        // 未批准不能直接执行
        assert!(!transition(TaskStatus::NeedsApproval, TaskStatus::Completed));
        // 终态不能再迁移
        assert!(!transition(TaskStatus::Completed, TaskStatus::Executing));
        // 无自环
        assert!(!transition(TaskStatus::Executing, TaskStatus::Executing));
    }

    #[test]
    fn unknown_fault_goes_human() {
        assert_eq!(on_unknown_fault(TaskStatus::Executing), TaskStatus::AwaitingHuman);
        assert_eq!(on_unknown_fault(TaskStatus::Verifying), TaskStatus::AwaitingHuman);
        assert_eq!(on_unknown_fault(TaskStatus::Completed), TaskStatus::Completed);
    }

    #[test]
    fn every_status_has_some_transition_or_terminal() {
        let all = [
            TaskStatus::Queued, TaskStatus::Planning, TaskStatus::NeedsApproval, TaskStatus::Executing,
            TaskStatus::Verifying, TaskStatus::AwaitingHuman, TaskStatus::RollingBack, TaskStatus::Completed,
            TaskStatus::RolledBack, TaskStatus::Rejected, TaskStatus::Expired, TaskStatus::Failed,
        ];
        for s in all {
            let is_terminal = TERMINAL.contains(&s);
            let has_out = TRANSITIONS.iter().any(|(f, _)| *f == s);
            assert!(is_terminal || has_out, "{s:?} 不是终态也无出边");
        }
    }

    #[test]
    fn budget_defaults_sane() {
        let b = Budget::default();
        assert!(b.max_turns > 0 && b.max_tokens > 0 && b.max_wall_ms > 0 && b.max_failures > 0);
        assert!(b.circuit_break_threshold > 0 && b.circuit_break_cooldown_ms > 0);
    }

    // ── F6：change 后验证失败 → rolling_back → rolled_back ──────────────
    #[test]
    fn f6_verify_failure_rolls_back_to_rolled_back() {
        // 正常执行路径到达 Verifying。
        assert!(transition(TaskStatus::Executing, TaskStatus::Verifying));

        // 验证失败，且该步骤有计划回滚 → 决策进入 RollingBack。
        let next = after_verify_failure(true);
        assert_eq!(next, TaskStatus::RollingBack);
        // 该迁移在 TRANSITIONS 中合法。
        assert!(transition(TaskStatus::Verifying, next));

        // 回滚成功 → RolledBack（终态）。
        assert!(transition(TaskStatus::RollingBack, TaskStatus::RolledBack));
        assert!(TERMINAL.contains(&TaskStatus::RolledBack));
    }

    #[test]
    fn f6_verify_failure_without_rollback_goes_human() {
        // 无回滚动作时，验证失败直接交人工，而非卡死或误入回滚。
        assert_eq!(after_verify_failure(false), TaskStatus::AwaitingHuman);
        assert!(transition(TaskStatus::Verifying, TaskStatus::AwaitingHuman));
    }

    // ── F7：回滚本身失败 → awaiting_human，且不无限重试 ────────────────
    #[test]
    fn f7_rollback_failure_goes_human_and_never_retries() {
        // 先进入 RollingBack。
        assert!(transition(TaskStatus::Verifying, TaskStatus::RollingBack));

        // 回滚失败 → 兜底为 AwaitingHuman。
        let next = after_rollback_failure();
        assert_eq!(next, TaskStatus::AwaitingHuman);
        // RollingBack → AwaitingHuman 在 TRANSITIONS 中合法。
        assert!(transition(TaskStatus::RollingBack, next));

        // 不无限重试：从 AwaitingHuman 不允许自动重入 RollingBack 的「回滚自环」。
        // 表达：回滚失败后不应自主再次触发回滚。
        assert_eq!(after_rollback_failure(), TaskStatus::AwaitingHuman);
        assert_eq!(after_rollback_failure(), TaskStatus::AwaitingHuman);
    }
}
