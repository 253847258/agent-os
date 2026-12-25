// ais-agentd：计划与计划校验模块。
// 对应规划方案「计划（Plan）」与「计划校验（validate_plan）」两步：
// 在进入 Executing 之前，对每个 Change/Verify 步骤做安全约束检查，
// 并用自写的简易稳定散列生成本次计划指纹（plan_hash），
// 供后续「执行前计划一致性比对」使用（内容变化则散列变化）。
//
// 本模块只做纯逻辑与确定性计算，不接真实网络 / 系统调用。

use ais_core::{Risk, StepKind};
use serde::{Deserialize, Serialize};

/// 计划中的单个步骤。
///
/// - `kind`：步骤种类（Probe / Change / Verify）。
/// - `risk`：该步骤的运行时风险等级。
/// - `timeout_ms`：步骤超时（毫秒）。
/// - `rollback`：回滚动作（Change/Verify 且 risk>=L2 时必填）。
/// - `verify`：验证动作（Change/Verify 且 risk>=L2 时必填）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanStep {
    pub id: String,
    pub kind: StepKind,
    pub tool: String,
    pub argv: Vec<String>,
    pub risk: Risk,
    pub timeout_ms: u64,
    pub rollback: Option<String>,
    pub verify: Option<String>,
}

/// 一份不可变执行计划（提交给「NeedsApproval」阶段前生成）。
///
/// `plan_hash` 是对 `steps` 的稳定摘要；同一批步骤稳定生成同一散列，
/// 步骤增删改或调换顺序都会改变散列。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    pub task_id: String,
    pub version: u32,
    pub steps: Vec<PlanStep>,
    pub plan_hash: String,
}

/// 计划校验结果：要么通过，要么携带一条人类可读的拒绝原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanError {
    /// 计划步骤为空。
    EmptyPlan,
    /// 版本号非法（必须 >= 1）。
    BadVersion(u32),
    /// L3 步骤一律拒绝。
    RejectedL3(String),
    /// Change/Verify 且 risk>=L2 的步骤缺少回滚动作。
    MissingRollback(String),
    /// Change/Verify 且 risk>=L2 的步骤缺少验证动作。
    MissingVerify(String),
}

impl std::fmt::Display for PlanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PlanError::EmptyPlan => write!(f, "计划为空：至少需要一个步骤"),
            PlanError::BadVersion(v) => write!(f, "计划版本非法：version={v}（必须 >= 1）"),
            PlanError::RejectedL3(id) => write!(f, "步骤 {id} 为 L3 风险，一律拒绝"),
            PlanError::MissingRollback(id) => {
                write!(f, "步骤 {id} 为 Change/Verify 且风险>=L2，缺少 rollback")
            }
            PlanError::MissingVerify(id) => {
                write!(f, "步骤 {id} 为 Change/Verify 且风险>=L2，缺少 verify")
            }
        }
    }
}

impl std::error::Error for PlanError {}

/// 风险等级转为可比较的数值（L0=0 .. L3=3），仅用于内部比较。
fn risk_level(r: Risk) -> u32 {
    match r {
        Risk::L0 => 0,
        Risk::L1 => 1,
        Risk::L2 => 2,
        Risk::L3 => 3,
    }
}

/// 取计划中所有步骤的风险等级上限（L0 最低、L3 最高），用于决定整体审批守卫。
/// 空计划（已被 [`validate_plan`] 拒绝）返回 `Risk::L0`。
pub fn peak_risk(plan: &Plan) -> Risk {
    plan.steps
        .iter()
        .map(|s| s.risk)
        .max_by_key(|r| risk_level(*r))
        .unwrap_or(Risk::L0)
}

/// 校验一份计划是否符合安全约束。
///
/// 规则（与任务约束一致）：
/// 1. 步骤非空；
/// 2. `version >= 1`；
/// 3. 任何 L3 步骤一律拒绝；
/// 4. `Change` / `Verify` 且 `risk >= L2` 的步骤必须同时提供 `rollback` 与 `verify`。
pub fn validate_plan(plan: &Plan) -> Result<(), PlanError> {
    if plan.steps.is_empty() {
        return Err(PlanError::EmptyPlan);
    }
    if plan.version < 1 {
        return Err(PlanError::BadVersion(plan.version));
    }
    for step in &plan.steps {
        if step.risk == Risk::L3 {
            return Err(PlanError::RejectedL3(step.id.clone()));
        }
        // Probe 步骤只读，无需回滚/验证；仅约束 Change/Verify。
        let needs_guard = step.kind != StepKind::Probe && risk_level(step.risk) >= 2;
        if needs_guard {
            if step.rollback.is_none() {
                return Err(PlanError::MissingRollback(step.id.clone()));
            }
            if step.verify.is_none() {
                return Err(PlanError::MissingVerify(step.id.clone()));
            }
        }
    }
    Ok(())
}

/// 计算计划的稳定散列并返回填充好的 `Plan`。
///
/// 自写 FNV-1a（64 位）简易散列，不引外部 crate：对 `task_id`、`version`、
/// 以及每个步骤的 `id/kind/tool/argv/risk/timeout_ms/rollback/verify` 字段
/// 依固定顺序逐个喂入，保证「结构相同 → 散列相同」「内容或顺序变化 → 散列变化」。
pub fn build_plan(task_id: String, version: u32, steps: Vec<PlanStep>) -> Plan {
    let hash = plan_hash(&task_id, version, &steps);
    Plan { task_id, version, steps, plan_hash: hash }
}

/// FNV-1a 64 位散列常量（自写简易散列，不引外部 crate）。
const FNV_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x1000_0000_01b3;

/// 对计划各部分做稳定散列，输出十六进制字符串。
///
/// 字段之间用长度前缀 + 字节拼装，避免「`a`,`bc`」与「`ab`,`c`」这类拼接歧义，
/// 使散列对「字段边界」稳定且不碰撞合并。
fn plan_hash(task_id: &str, version: u32, steps: &[PlanStep]) -> String {
    let mut h = FNV_OFFSET_BASIS;

    // 逐个字段喂入并推进散列状态。
    fn feed(h: &mut u64, bytes: &[u8]) {
        *h ^= u64::from(bytes.len() as u8); // 长度参与，降低拼接歧义
        for &b in bytes {
            *h ^= u64::from(b);
            *h = h.wrapping_mul(FNV_PRIME);
        }
        *h = h.wrapping_mul(FNV_PRIME);
    }

    // 顶层：task_id + version（小端 4 字节）。
    feed(&mut h, "task_id".as_bytes());
    feed(&mut h, task_id.as_bytes());
    feed(&mut h, "version".as_bytes());
    feed(&mut h, &version.to_le_bytes());

    // 每个步骤按固定顺序喂入。
    feed(&mut h, "steps".as_bytes());
    feed(&mut h, &(steps.len() as u64).to_le_bytes());
    for s in steps {
        feed(&mut h, s.id.as_bytes());
        match s.kind {
            StepKind::Probe => feed(&mut h, b"Probe"),
            StepKind::Change => feed(&mut h, b"Change"),
            StepKind::Verify => feed(&mut h, b"Verify"),
        }
        feed(&mut h, s.tool.as_bytes());
        feed(&mut h, &(s.argv.len() as u64).to_le_bytes());
        for a in &s.argv {
            feed(&mut h, a.as_bytes());
        }
        feed(&mut h, &risk_level(s.risk).to_le_bytes());
        feed(&mut h, &s.timeout_ms.to_le_bytes());
        feed(&mut h, s.rollback.as_deref().unwrap_or_default().as_bytes());
        feed(&mut h, s.verify.as_deref().unwrap_or_default().as_bytes());
    }

    if h == 0 {
        h = 1; // 避免偶发的全零散列值
    }
    format!("{h:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 构造一个合法的基础步骤（Probe，L0，无需回滚/验证）。
    fn probe(id: &str) -> PlanStep {
        PlanStep {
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

    /// 构造一个带完整回滚/验证的 Change 步骤。
    fn change_l2(id: &str) -> PlanStep {
        PlanStep {
            id: id.into(),
            kind: StepKind::Change,
            tool: "mv".into(),
            argv: vec!["a".into(), "b".into()],
            risk: Risk::L2,
            timeout_ms: 5000,
            rollback: Some("mv b a".into()),
            verify: Some("test -f b".into()),
        }
    }

    #[test]
    fn l2_missing_rollback_rejected() {
        // Change 且 L2，但 rollback 缺失。
        let step = PlanStep {
            id: "s1".into(),
            kind: StepKind::Change,
            tool: "rm".into(),
            argv: vec!["x".into()],
            risk: Risk::L2,
            timeout_ms: 1000,
            rollback: None,
            verify: Some("test ! -e x".into()),
        };
        let plan = build_plan("t".into(), 1, vec![step]);
        let err = validate_plan(&plan).unwrap_err();
        assert_eq!(err, PlanError::MissingRollback("s1".into()));
    }

    #[test]
    fn l3_rejected() {
        // 任何 L3 步骤一律拒绝。
        let step = PlanStep {
            id: "s1".into(),
            kind: StepKind::Change,
            tool: "rm".into(),
            argv: vec!["-rf".into(), "/x".into()],
            risk: Risk::L3,
            timeout_ms: 1000,
            rollback: Some("restore".into()),
            verify: Some("check".into()),
        };
        let plan = build_plan("t".into(), 1, vec![step]);
        assert_eq!(validate_plan(&plan).unwrap_err(), PlanError::RejectedL3("s1".into()));
    }

    #[test]
    fn valid_plan_passes() {
        // Probe(L0) + Change(L2 带 rollback/verify) 应通过校验。
        let plan = build_plan(
            "task-1".into(),
            1,
            vec![probe("p1"), change_l2("c1")],
        );
        assert!(validate_plan(&plan).is_ok());
        // 散列非空且为 16 位十六进制。
        assert_eq!(plan.plan_hash.len(), 16);
        assert!(plan.plan_hash.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn empty_plan_rejected() {
        let plan = build_plan("t".into(), 1, vec![]);
        assert_eq!(validate_plan(&plan).unwrap_err(), PlanError::EmptyPlan);
    }

    #[test]
    fn bad_version_rejected() {
        let plan = build_plan("t".into(), 0, vec![probe("p1")]);
        assert_eq!(validate_plan(&plan).unwrap_err(), PlanError::BadVersion(0));
    }

    #[test]
    fn hash_is_stable_and_sensitive() {
        let p1 = build_plan("t".into(), 1, vec![probe("p1"), change_l2("c1")]);
        let p2 = build_plan("t".into(), 1, vec![probe("p1"), change_l2("c1")]);
        // 相同输入 → 稳定散列。
        assert_eq!(p1.plan_hash, p2.plan_hash);

        // 顺序不同 → 散列不同。
        let p3 = build_plan("t".into(), 1, vec![change_l2("c1"), probe("p1")]);
        assert_ne!(p1.plan_hash, p3.plan_hash);

        // 内容不同 → 散列不同。
        let mut step = probe("p1");
        step.timeout_ms = 9999;
        let p4 = build_plan("t".into(), 1, vec![step, change_l2("c1")]);
        assert_ne!(p1.plan_hash, p4.plan_hash);

        // 版本不同 → 散列不同。
        let p5 = build_plan("t".into(), 2, vec![probe("p1"), change_l2("c1")]);
        assert_ne!(p1.plan_hash, p5.plan_hash);
    }

    #[test]
    fn verify_l2_requires_guard_too() {
        // Verify 且 L2，缺少 rollback 同样被拒（约束覆盖 Change 与 Verify）。
        let step = PlanStep {
            id: "v1".into(),
            kind: StepKind::Verify,
            tool: "test".into(),
            argv: vec!["-f".into(), "x".into()],
            risk: Risk::L2,
            timeout_ms: 500,
            rollback: None,
            verify: Some("check".into()),
        };
        let plan = build_plan("t".into(), 1, vec![step]);
        assert_eq!(validate_plan(&plan).unwrap_err(), PlanError::MissingRollback("v1".into()));
    }

    #[test]
    fn l1_change_without_guard_passes() {
        // risk < L2 不强制回滚/验证。
        let step = PlanStep {
            id: "c1".into(),
            kind: StepKind::Change,
            tool: "touch".into(),
            argv: vec!["x".into()],
            risk: Risk::L1,
            timeout_ms: 100,
            rollback: None,
            verify: None,
        };
        let plan = build_plan("t".into(), 1, vec![step]);
        assert!(validate_plan(&plan).is_ok());
    }
}
