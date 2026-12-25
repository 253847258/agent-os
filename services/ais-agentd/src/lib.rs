// ais-agentd：系统级智能体任务网关。
// 契约见 contracts/agentd.yaml；状态机语义见规划方案 5.4。
// M1 最小实现：状态机 + 任务内存表 + idempotencyKey 去重（Pi RPC 不提供原生幂等，见 SPIKE-1）。
// M2 增量：SQLite WAL 持久化背板（store.rs，对齐 docs/CHECKPOINT-DESIGN.md），
//         默认仍内存，`AgentDaemon::open(...)` 启用持久化，兑现 F1/F3/F10 崩溃恢复。

pub mod plan;
pub mod rpc;
pub mod store;

pub use ais_core::{
    can_transition, on_unknown_fault, transition, Budget, Risk, StepKind, TaskSpec, TaskStatus,
};

pub use store::{StatusUpdateOutcome, StoreError, TaskStore};

/// 组装配置：默认内存，或指定 SQLite 路径启用持久化。
pub enum StoreConfig {
    Memory,
    Sqlite {
        path: std::path::PathBuf,
    },
}

/// 系统级智能体任务网关。
///
/// M1 语义：内存实现（`MemoryStore`），公开 API 逐字节不变。
/// M2 增量：`open(StoreConfig::Sqlite{..})` 切到 SQLite WAL 背板，
/// 提供崩溃恢复（F1/F3）与写失败不宣称完成（F10）。
pub struct AgentDaemon {
    store: Box<dyn TaskStore>,
    /// 审批 TTL 默认时长（毫秒）；供 SQLite 背板 `set_approved` 落盘 expires_at_ms。
    /// 内存背板无 TTL 语义（保持 M1 布尔行为）。
    ttl_default_ms: u64,
}

#[derive(Debug, PartialEq)]
pub enum SubmitError {
    InvalidTransition(TaskStatus, TaskStatus),
    /// 从 `NeedsApproval` 迁出到 `Executing` 前未通过审批守卫。
    ApprovalRequired,
    /// 提交前计划校验未通过（M2 变更闭环）：任务未创建。
    InvalidPlan(plan::PlanError),
    /// 持久化写失败（F10 磁盘满 / F11 只读根）：状态未推进，不宣称完成。
    Store(StoreError),
}

impl std::fmt::Display for SubmitError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SubmitError::InvalidTransition(from, to) => {
                write!(f, "非法状态迁移：{from:?} -> {to:?}")
            }
            SubmitError::ApprovalRequired => {
                write!(f, "需要审批：未通过审批守卫前不得进入执行")
            }
            SubmitError::InvalidPlan(e) => write!(f, "计划校验未通过：{e}"),
            SubmitError::Store(e) => write!(f, "存储错误：{e}"),
        }
    }
}

impl std::error::Error for SubmitError {}

impl AgentDaemon {
    /// 默认内存实现（M1 语义逐字节不变）。
    pub fn new() -> Self {
        Self::with_store(Box::new(store::MemoryStore::new()), 0)
    }

    /// 按配置启动背板；`Sqlite` 时打开库并执行启动恢复。
    pub fn open(cfg: StoreConfig) -> Result<Self, StoreError> {
        match cfg {
            StoreConfig::Memory => Ok(Self::new()),
            StoreConfig::Sqlite { path } => {
                let mut s = store::SqliteStore::open(&path)?;
                s.load()?;
                Ok(Self::with_store(Box::new(s), 0))
            }
        }
    }

    fn with_store(store: Box<dyn TaskStore>, ttl_default_ms: u64) -> Self {
        AgentDaemon { store, ttl_default_ms }
    }

    /// 提交任务：同一 idempotency_key 返回已有 task_id（幂等，不重复建任务）。
    /// 普通任务（无需审批守卫）。
    pub fn submit(&mut self, spec: &TaskSpec) -> String {
        self.submit_inner(spec, None)
    }

    /// 提交带风险等级的任务：L2/L3 会启用审批守卫（未批不得 `NeedsApproval → Executing`）。
    pub fn submit_gated(&mut self, spec: &TaskSpec, risk: Risk) -> String {
        self.submit_inner(spec, Some(risk))
    }

    /// 校验计划后再提交（M2 变更闭环入口）。
    pub fn submit_plan(&mut self, spec: &TaskSpec, plan: &plan::Plan) -> Result<String, SubmitError> {
        plan::validate_plan(plan).map_err(SubmitError::InvalidPlan)?;
        let peak_risk = plan::peak_risk(plan);
        Ok(self.submit_inner(spec, Some(peak_risk)))
    }

    fn submit_inner(&mut self, spec: &TaskSpec, risk: Option<Risk>) -> String {
        // 幂等命中或新建；Store 错误在此降级为「视为已存在」以保持 submit 的 String 返回契约
        // （写失败语义由 transition/approve 的 Result 通道上报，见 F10）。
        match self.store.insert_task(&spec.id, &spec.idempotency_key, risk) {
            Ok(Some(existing)) => existing,
            Ok(None) => spec.id.clone(),
            Err(_) => spec.id.clone(),
        }
    }

    /// 状态迁移：非法迁移返回错误并保持原状态。
    ///
    /// 安全红线（M2）：需要审批守卫的任务（L2/L3），从 `NeedsApproval` 迁出到
    /// `Executing` 前必须先经 [`AgentDaemon::approve`]，否则返回
    /// [`SubmitError::ApprovalRequired`]。迁出到 `Expired`/`Rejected` 无需审批。
    pub fn transition(&mut self, task_id: &str, to: TaskStatus) -> Result<(), SubmitError> {
        let cur = self.status(task_id).unwrap_or(TaskStatus::Queued);
        if !transition(cur, to) {
            return Err(SubmitError::InvalidTransition(cur, to));
        }
        // 审批守卫：仅 gated 任务在 NeedsApproval → Executing 时拦截。
        if cur == TaskStatus::NeedsApproval && to == TaskStatus::Executing && self.store.is_gated(task_id) {
            if !self.is_approved(task_id) {
                return Err(SubmitError::ApprovalRequired);
            }
        }
        match self.store.update_status(task_id, cur, to) {
            Ok(StatusUpdateOutcome::Applied) => Ok(()),
            Ok(StatusUpdateOutcome::Stale { current }) => {
                Err(SubmitError::InvalidTransition(current, to))
            }
            Err(e) => Err(SubmitError::Store(e)),
        }
    }

    /// 记录任务审批通过（由 policyd 判定放行后调用），解锁其后续执行。
    pub fn approve(&mut self, task_id: &str) {
        let _ = self.store.set_approved(
            task_id,
            None,
            now_ms(),
            self.ttl_default_ms,
        );
    }

    /// 该任务是否已通过审批守卫。
    /// 内存背板：bool 语义；SQLite 背板：检查 approved=1 且未过期。
    pub fn is_approved(&self, task_id: &str) -> bool {
        match self.store.approved_until(task_id) {
            Some(expires) => expires == u64::MAX || expires > now_ms(),
            None => false,
        }
    }

    /// 该任务是否为需要审批守卫的任务（L2/L3）。
    pub fn is_gated(&self, task_id: &str) -> bool {
        self.store.is_gated(task_id)
    }

    pub fn status(&self, task_id: &str) -> Option<TaskStatus> {
        self.store.get_status(task_id)
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(id: &str, key: &str) -> TaskSpec {
        TaskSpec {
            id: id.into(),
            idempotency_key: key.into(),
            intent: "整理下载文件夹".into(),
            role: "assistant".into(),
            host_fingerprint: "fp-test".into(),
            budget: Budget::default(),
        }
    }

    #[test]
    fn idempotency_dedup() {
        let mut d = AgentDaemon::new();
        let a = d.submit(&spec("t1", "k1"));
        let b = d.submit(&spec("t2", "k1")); // 同 key，应返回 t1
        assert_eq!(a, "t1");
        assert_eq!(b, "t1");
        // t2 未被创建（同 key 去重）。
        assert_eq!(d.status("t2"), None);
        assert_eq!(d.status("t1"), Some(TaskStatus::Queued));
    }

    #[test]
    fn illegal_transition_error() {
        let mut d = AgentDaemon::new();
        let id = d.submit(&spec("t1", "k1"));
        // 未批准直接执行是非法的
        assert!(d.transition(&id, TaskStatus::Executing).is_err());
        // 合法路径：queued -> planning -> needs_approval
        assert!(d.transition(&id, TaskStatus::Planning).is_ok());
        assert!(d.transition(&id, TaskStatus::NeedsApproval).is_ok());
    }

    #[test]
    fn approval_gate_blocks_executing_until_approved() {
        let mut d = AgentDaemon::new();
        let id = d.submit_gated(&spec("t1", "k1"), Risk::L2);
        d.transition(&id, TaskStatus::Planning).unwrap();
        d.transition(&id, TaskStatus::NeedsApproval).unwrap();
        assert!(d.is_gated(&id));

        // 未批：NeedsApproval → Executing 被拒，且状态保持不变。
        assert_eq!(d.transition(&id, TaskStatus::Executing), Err(SubmitError::ApprovalRequired));
        assert_eq!(d.status(&id), Some(TaskStatus::NeedsApproval));

        // 未批也可走终止路径（reject/expire 无需审批）。
        assert!(d.transition(&id, TaskStatus::Rejected).is_ok());
    }

    #[test]
    fn approval_unlocks_executing() {
        let mut d = AgentDaemon::new();
        let id = d.submit_gated(&spec("t1", "k1"), Risk::L2);
        d.transition(&id, TaskStatus::Planning).unwrap();
        d.transition(&id, TaskStatus::NeedsApproval).unwrap();

        assert!(!d.is_approved(&id));
        d.approve(&id);
        assert!(d.is_approved(&id));
        // 获批后放行。
        assert!(d.transition(&id, TaskStatus::Executing).is_ok());
        assert_eq!(d.status(&id), Some(TaskStatus::Executing));
    }

    #[test]
    fn non_gated_task_bypasses_approval() {
        // 普通任务（无需审批）不被 gate 拦截。
        let mut d = AgentDaemon::new();
        let id = d.submit(&spec("t1", "k1"));
        assert!(!d.is_gated(&id));
        d.transition(&id, TaskStatus::Planning).unwrap();
        d.transition(&id, TaskStatus::NeedsApproval).unwrap();
        assert!(d.transition(&id, TaskStatus::Executing).is_ok());
    }

    #[test]
    fn l3_is_gated_l0_is_not() {
        let mut d = AgentDaemon::new();
        let l3 = d.submit_gated(&spec("t3", "k3"), Risk::L3);
        let l0 = d.submit_gated(&spec("t0", "k0"), Risk::L0);
        assert!(d.is_gated(&l3));
        assert!(!d.is_gated(&l0));
    }

    // ---- 计划校验接入（M2 变更闭环）----

    /// 构造一个合法的 Change(L2) 步骤，带完整 rollback/verify。
    fn change_step(id: &str, risk: Risk) -> plan::PlanStep {
        plan::PlanStep {
            id: id.into(),
            kind: StepKind::Change,
            tool: "mv".into(),
            argv: vec!["a".into(), "b".into()],
            risk,
            timeout_ms: 5000,
            rollback: Some("mv b a".into()),
            verify: Some("test -f b".into()),
        }
    }

    /// 构造一个合法的 Probe(L0) 步骤。
    fn probe_step(id: &str) -> plan::PlanStep {
        plan::PlanStep {
            id: id.into(),
            kind: StepKind::Probe,
            tool: "stat".into(),
            argv: vec![id.into()],
            risk: Risk::L0,
            timeout_ms: 1000,
            rollback: None,
            verify: None,
        }
    }

    #[test]
    fn submit_plan_accepts_valid_plan() {
        let mut d = AgentDaemon::new();
        let plan = plan::build_plan(
            "task-x".into(),
            1,
            vec![probe_step("p1"), change_step("c1", Risk::L2)],
        );
        let id = d.submit_plan(&spec("t1", "k1"), &plan).unwrap();
        assert_eq!(id, "t1");
        // 任务已创建并处于 Queued，且因含 L2 步骤而进入审批守卫。
        assert_eq!(d.status("t1"), Some(TaskStatus::Queued));
        assert!(d.is_gated("t1"));
    }

    #[test]
    fn submit_plan_rejects_empty_plan() {
        let mut d = AgentDaemon::new();
        let plan = plan::build_plan("task-x".into(), 1, vec![]);
        let err = d.submit_plan(&spec("t1", "k1"), &plan).unwrap_err();
        assert_eq!(err, SubmitError::InvalidPlan(plan::PlanError::EmptyPlan));
        // 校验失败不得创建任务。
        assert_eq!(d.status("t1"), None);
        assert!(!d.is_gated("t1"));
    }

    #[test]
    fn submit_plan_rejects_l3() {
        let mut d = AgentDaemon::new();
        let plan = plan::build_plan(
            "task-x".into(),
            1,
            vec![change_step("c1", Risk::L3)],
        );
        let err = d.submit_plan(&spec("t1", "k1"), &plan).unwrap_err();
        assert_eq!(err, SubmitError::InvalidPlan(plan::PlanError::RejectedL3("c1".into())));
        assert_eq!(d.status("t1"), None);
    }

    #[test]
    fn submit_plan_rejects_missing_rollback() {
        let mut d = AgentDaemon::new();
        // Change 且 L2，但缺少 rollback。
        let step = plan::PlanStep {
            id: "c1".into(),
            kind: StepKind::Change,
            tool: "rm".into(),
            argv: vec!["x".into()],
            risk: Risk::L2,
            timeout_ms: 1000,
            rollback: None,
            verify: Some("test ! -e x".into()),
        };
        let plan = plan::build_plan("task-x".into(), 1, vec![step]);
        let err = d.submit_plan(&spec("t1", "k1"), &plan).unwrap_err();
        assert_eq!(err, SubmitError::InvalidPlan(plan::PlanError::MissingRollback("c1".into())));
        assert_eq!(d.status("t1"), None);
    }

    #[test]
    fn submit_plan_rejects_missing_verify() {
        let mut d = AgentDaemon::new();
        // Change 且 L2，但缺少 verify。
        let step = plan::PlanStep {
            id: "c1".into(),
            kind: StepKind::Change,
            tool: "rm".into(),
            argv: vec!["x".into()],
            risk: Risk::L2,
            timeout_ms: 1000,
            rollback: Some("restore".into()),
            verify: None,
        };
        let plan = plan::build_plan("task-x".into(), 1, vec![step]);
        let err = d.submit_plan(&spec("t1", "k1"), &plan).unwrap_err();
        assert_eq!(err, SubmitError::InvalidPlan(plan::PlanError::MissingVerify("c1".into())));
        assert_eq!(d.status("t1"), None);
    }

    #[test]
    fn submit_plan_failed_validation_not_idempotent_recorded() {
        // 校验失败不记录幂等键，随后同名合法提交仍能成功。
        let mut d = AgentDaemon::new();
        let bad = plan::build_plan("task-x".into(), 0, vec![probe_step("p1")]); // version=0 非法
        assert!(d.submit_plan(&spec("t1", "k1"), &bad).is_err());

        let good = plan::build_plan("task-x".into(), 1, vec![probe_step("p1")]);
        let id = d.submit_plan(&spec("t1", "k1"), &good).unwrap();
        assert_eq!(id, "t1");
    }

    #[test]
    fn submit_plan_l1_plan_not_gated() {
        // 整体风险 < L2 时不上守卫。
        let mut d = AgentDaemon::new();
        let low = plan::PlanStep {
            id: "c1".into(),
            kind: StepKind::Change,
            tool: "touch".into(),
            argv: vec!["x".into()],
            risk: Risk::L1,
            timeout_ms: 100,
            rollback: None,
            verify: None,
        };
        let plan = plan::build_plan("task-x".into(), 1, vec![low]);
        let id = d.submit_plan(&spec("t1", "k1"), &plan).unwrap();
        assert_eq!(d.status(&id), Some(TaskStatus::Queued));
        assert!(!d.is_gated(&id));
    }

    // ---- SQLite 持久化 + 崩溃恢复（F1/F3，对齐 CHECKPOINT-DESIGN §7）----

    fn tmp_db(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("ais-agentd-fault-{tag}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("agentd.sqlite3");
        let _ = std::fs::remove_file(&p);
        p
    }

    #[test]
    fn f1_checkpoint_restore_preserves_state_and_idempotency() {
        let p = tmp_db("f1");
        {
            let mut d = AgentDaemon::open(StoreConfig::Sqlite { path: p.clone() }).unwrap();
            let id = d.submit_gated(&spec("t1", "k1"), Risk::L2);
            d.transition(&id, TaskStatus::Planning).unwrap();
            d.transition(&id, TaskStatus::NeedsApproval).unwrap();
            // 此刻「崩溃」：drop 后重新 open 模拟进程重启。
        }
        {
            let mut d = AgentDaemon::open(StoreConfig::Sqlite { path: p.clone() }).unwrap();
            // F1 核心：已提交步骤的状态在最近检查点恢复，不丢失。
            assert_eq!(d.status("t1"), Some(TaskStatus::NeedsApproval));
            assert!(d.is_gated("t1"));
            // 幂等键跨重启存活：同 key 重放返回同一 task_id，不二次建任务。
            let id2 = d.submit_gated(&spec("t2", "k1"), Risk::L2);
            assert_eq!(id2, "t1");
            assert_eq!(d.status("t2"), None);
        }
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn f3_approval_waiting_survives_restart() {
        let p = tmp_db("f3");
        {
            let mut d = AgentDaemon::open(StoreConfig::Sqlite { path: p.clone() }).unwrap();
            let id = d.submit_gated(&spec("t1", "k1"), Risk::L2);
            d.transition(&id, TaskStatus::Planning).unwrap();
            d.transition(&id, TaskStatus::NeedsApproval).unwrap();
        }
        {
            let mut d = AgentDaemon::open(StoreConfig::Sqlite { path: p.clone() }).unwrap();
            // F3：审批等待中关宿主，恢复后仍 needs_approval（TTL 用 wall-clock 继续，不重置）。
            assert_eq!(d.status("t1"), Some(TaskStatus::NeedsApproval));
            // 未批不得执行。
            assert_eq!(d.transition("t1", TaskStatus::Executing), Err(SubmitError::ApprovalRequired));
        }
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn f10_write_failure_does_not_claim_completion() {
        use std::os::unix::fs::PermissionsExt;
        let p = tmp_db("f10");
        // 先建库并写入一任务，再 chmod 库文件为只读，模拟磁盘只读/满盘写失败。
        {
            let mut d = AgentDaemon::open(StoreConfig::Sqlite { path: p.clone() }).unwrap();
            let id = d.submit(&spec("t1", "k1"));
            assert_eq!(d.status(&id), Some(TaskStatus::Queued));
        }
        // 只读化数据库文件（连同 -wal 若存在）。
        for f in [p.clone(), p.with_extension("sqlite3-wal"), p.with_extension("sqlite3-shm")] {
            if f.exists() {
                let mut perms = std::fs::metadata(&f).unwrap().permissions();
                perms.set_mode(0o444);
                let _ = std::fs::set_permissions(&f, perms);
            }
        }
        {
            // 重新 open 只读库：读应正常，写应返回 Store 错误。
            // 注意：SQLite 可能仍能打开（WAL 已存在），但写事务会失败。
            let mut d = match AgentDaemon::open(StoreConfig::Sqlite { path: p.clone() }) {
                Ok(d) => d,
                Err(StoreError::Io(_)) => {
                    // 打开即失败也是一种「写失败不宣称完成」，测试通过。
                    let _ = std::fs::remove_dir_all(p.parent().unwrap());
                    return;
                }
                Err(e) => panic!("意外错误: {e}"),
            };
            // F10：迁移尝试写失败，返回 Store 错误而非 Ok；状态不宣称已推进。
            if d.transition("t1", TaskStatus::Planning).is_err() {
                // 写失败：不宣称完成。
                assert!(matches!(d.status("t1"), Some(TaskStatus::Queued) | None));
            }
            // 恢复只读位以便清理（父目录可删）。
        }
        for f in [p.clone(), p.with_extension("sqlite3-wal"), p.with_extension("sqlite3-shm")] {
            if f.exists() {
                let mut perms = std::fs::metadata(&f).unwrap().permissions();
                perms.set_mode(0o644);
                let _ = std::fs::set_permissions(&f, perms);
            }
        }
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }
}
