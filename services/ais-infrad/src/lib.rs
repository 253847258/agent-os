//! ais-infrad：基础设施智能体守护（M8-S2 服务器部署自动化）。
//!
//! 对齐规划书《PI BOT 调研与适配度规划书》§5「服务器部署维护自动化」L1/L2 层：
//! Terraform/Ansible + LLM 智能体生成的 **IaC 计划**在应用前必须结构化校验 +
//! 审批。本服务提供计划的领域模型、校验与审批登记（判定权在宿主审批链，
//! 本服务只登记不判定——与 console「只记录不判定」同哲学）。
//!
//! 与 agentd `Plan`（步骤级 tool/argv）的分工：本服务的 `InfraPlan` 是
//! **资源级**（IaC 语义：provider / 资源 / 幂等 / 可回滚），两者互补：
//! InfraPlan 审批通过后，其执行步骤可展开成 agentd Plan 下发 served。

pub mod rpc;

use ais_core::Risk;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// 资源动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResourceAction {
    /// 创建/部署。
    Create,
    /// 更新/变更。
    Update,
    /// 销毁/删除。
    Destroy,
}

impl ResourceAction {
    pub fn as_str(&self) -> &'static str {
        match self {
            ResourceAction::Create => "create",
            ResourceAction::Update => "update",
            ResourceAction::Destroy => "destroy",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "create" => Some(ResourceAction::Create),
            "update" => Some(ResourceAction::Update),
            "destroy" => Some(ResourceAction::Destroy),
            _ => None,
        }
    }
}

/// 基础设施资源种类。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ResourceKind {
    /// 虚拟机/裸机。
    Machine,
    /// 磁盘/存储卷。
    Disk,
    /// 网络（接口/防火墙/负载均衡）。
    Network,
    /// 软件包。
    Package,
    /// 系统服务。
    Service,
}

impl ResourceKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            ResourceKind::Machine => "machine",
            ResourceKind::Disk => "disk",
            ResourceKind::Network => "network",
            ResourceKind::Package => "package",
            ResourceKind::Service => "service",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "machine" => Some(ResourceKind::Machine),
            "disk" => Some(ResourceKind::Disk),
            "network" => Some(ResourceKind::Network),
            "package" => Some(ResourceKind::Package),
            "service" => Some(ResourceKind::Service),
            _ => None,
        }
    }
}

/// 单个资源变更项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InfraResource {
    /// 资源名（如 nginx / sdb1 / eth0）。
    pub name: String,
    pub kind: ResourceKind,
    pub action: ResourceAction,
    /// 该变更的风险等级（L0-L3）。
    pub risk: Risk,
    /// 是否可回滚（如 destroy 数据卷 = false）。
    pub reversible: bool,
    /// 幂等标记：重复应用不产生副作用（terraform 语义）。
    pub idempotent: bool,
}

/// 一份不可变 IaC 计划（提交审批前生成）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InfraPlan {
    pub plan_id: String,
    /// 目标主机（self = 本机；否则为集群内 host 名）。
    pub target_host: String,
    /// 基础设施提供者（local / cloud 占位）。
    pub provider: String,
    pub version: u32,
    pub resources: Vec<InfraResource>,
}

/// 计划状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PlanStatus {
    Draft,
    Proposed,
    Approved,
    Applied,
    Rejected,
}

impl PlanStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            PlanStatus::Draft => "draft",
            PlanStatus::Proposed => "proposed",
            PlanStatus::Approved => "approved",
            PlanStatus::Applied => "applied",
            PlanStatus::Rejected => "rejected",
        }
    }
}

/// 计划校验错误（人类可读拒绝原因）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InfraPlanError {
    EmptyPlan,
    BadVersion(u32),
    BadResource(String),
    /// destroy + 不可回滚 → 强制拒绝（或需双人审批，见 `propose`）。
    IrreversibleDestroy(String),
    /// 非幂等变更在无审批时禁止（校验层面先拒绝）。
    NonIdempotent(String),
}

impl std::fmt::Display for InfraPlanError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InfraPlanError::EmptyPlan => write!(f, "计划为空：至少需要一个资源变更"),
            InfraPlanError::BadVersion(v) => write!(f, "计划版本非法：version={v}（必须 >= 1）"),
            InfraPlanError::BadResource(s) => write!(f, "资源项非法：{s}"),
            InfraPlanError::IrreversibleDestroy(s) => write!(f, "资源 {s} 为不可回滚销毁，校验拒绝"),
            InfraPlanError::NonIdempotent(s) => write!(f, "资源 {s} 非幂等变更，需显式批准（校验拒绝）"),
        }
    }
}

impl std::error::Error for InfraPlanError {}

/// 校验一份 IaC 计划（纯函数，提交审批前必须通过）。
pub fn validate_plan(plan: &InfraPlan) -> Result<(), InfraPlanError> {
    if plan.resources.is_empty() {
        return Err(InfraPlanError::EmptyPlan);
    }
    if plan.version < 1 {
        return Err(InfraPlanError::BadVersion(plan.version));
    }
    for r in &plan.resources {
        if r.name.trim().is_empty() {
            return Err(InfraPlanError::BadResource("资源名为空".to_string()));
        }
        if matches!(r.action, ResourceAction::Destroy) && !r.reversible {
            return Err(InfraPlanError::IrreversibleDestroy(r.name.clone()));
        }
        if !r.idempotent {
            return Err(InfraPlanError::NonIdempotent(r.name.clone()));
        }
    }
    Ok(())
}

/// 计划风险峰值（资源风险最大值，用于审批分级）。
pub fn peak_risk(plan: &InfraPlan) -> Risk {
    // Risk 无 Ord：按数值等级比较（L0=0 .. L3=3）。
    plan.resources.iter().fold(Risk::L0, |acc, r| {
        if risk_level(r.risk) > risk_level(acc) {
            r.risk
        } else {
            acc
        }
    })
}

/// 风险等级数值（仅内部比较用；与 agentd plan.rs 同约定）。
fn risk_level(r: Risk) -> u32 {
    match r {
        Risk::L0 => 0,
        Risk::L1 => 1,
        Risk::L2 => 2,
        Risk::L3 => 3,
    }
}

/// 基础设施计划守护：计划注册表 + 状态机（登记不判定）。
pub struct InfraDaemon {
    /// plan_id → (plan, status)。
    plans: HashMap<String, (InfraPlan, PlanStatus)>,
    version_seq: u64,
}

impl Default for InfraDaemon {
    fn default() -> Self {
        Self::new()
    }
}

impl InfraDaemon {
    pub fn new() -> Self {
        InfraDaemon { plans: HashMap::new(), version_seq: 0 }
    }

    /// 提议一份计划：
    /// - 校验失败 → Err（计划不登记）；
    /// - 校验通过 → Proposed（等待审批；判定权在宿主审批链）。
    ///
    /// 幂等：同一 plan_id 重复提议返回既有状态（重放安全）。
    pub fn propose(&mut self, plan: InfraPlan) -> Result<PlanStatus, InfraPlanError> {
        validate_plan(&plan)?;
        if let Some((existing, status)) = self.plans.get(&plan.plan_id) {
            // 版本变化视为新计划；同版本幂等返回。
            if existing.version == plan.version {
                return Ok(*status);
            }
        }
        self.version_seq += 1;
        self.plans.insert(plan.plan_id.clone(), (plan, PlanStatus::Proposed));
        Ok(PlanStatus::Proposed)
    }

    /// 登记审批结果（宿主审批链判定后回填；本服务不判定）。
    pub fn set_status(&mut self, plan_id: &str, status: PlanStatus) -> Option<PlanStatus> {
        let (_, cur) = self.plans.get_mut(plan_id)?;
        *cur = status;
        Some(status)
    }

    /// 查询计划状态。
    pub fn status(&self, plan_id: &str) -> Option<PlanStatus> {
        self.plans.get(plan_id).map(|(_, s)| *s)
    }

    /// 查询计划本体。
    pub fn get(&self, plan_id: &str) -> Option<&InfraPlan> {
        self.plans.get(plan_id).map(|(p, _)| p)
    }

    /// 待审批计划列表（Proposed 状态）。
    pub fn pending(&self) -> Vec<&InfraPlan> {
        self.plans
            .values()
            .filter(|(_, s)| *s == PlanStatus::Proposed)
            .map(|(p, _)| p)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn res(name: &str, kind: ResourceKind, action: ResourceAction, risk: Risk) -> InfraResource {
        InfraResource { name: name.into(), kind, action, risk, reversible: true, idempotent: true }
    }

    #[test]
    fn valid_plan_passes_and_proposes() {
        let plan = InfraPlan {
            plan_id: "p1".into(),
            target_host: "self".into(),
            provider: "local".into(),
            version: 1,
            resources: vec![
                res("nginx", ResourceKind::Package, ResourceAction::Create, Risk::L1),
                res("nginx.service", ResourceKind::Service, ResourceAction::Update, Risk::L2),
            ],
        };
        assert!(validate_plan(&plan).is_ok());
        let mut d = InfraDaemon::new();
        assert_eq!(d.propose(plan.clone()).unwrap(), PlanStatus::Proposed);
        assert_eq!(d.pending().len(), 1);
    }

    #[test]
    fn empty_plan_is_rejected() {
        let plan = InfraPlan {
            plan_id: "p1".into(),
            target_host: "self".into(),
            provider: "local".into(),
            version: 1,
            resources: vec![],
        };
        assert_eq!(validate_plan(&plan), Err(InfraPlanError::EmptyPlan));
    }

    #[test]
    fn irreversible_destroy_is_rejected() {
        let plan = InfraPlan {
            plan_id: "p2".into(),
            target_host: "self".into(),
            provider: "local".into(),
            version: 1,
            resources: vec![InfraResource {
                name: "sdb1".into(),
                kind: ResourceKind::Disk,
                action: ResourceAction::Destroy,
                risk: Risk::L3,
                reversible: false,
                idempotent: true,
            }],
        };
        assert_eq!(
            validate_plan(&plan),
            Err(InfraPlanError::IrreversibleDestroy("sdb1".to_string()))
        );
    }

    #[test]
    fn non_idempotent_change_is_rejected() {
        let plan = InfraPlan {
            plan_id: "p3".into(),
            target_host: "self".into(),
            provider: "local".into(),
            version: 1,
            resources: vec![InfraResource {
                name: "script".into(),
                kind: ResourceKind::Package,
                action: ResourceAction::Create,
                risk: Risk::L1,
                reversible: true,
                idempotent: false,
            }],
        };
        assert_eq!(validate_plan(&plan), Err(InfraPlanError::NonIdempotent("script".to_string())));
    }

    #[test]
    fn peak_risk_is_max_of_resources() {
        let plan = InfraPlan {
            plan_id: "p4".into(),
            target_host: "self".into(),
            provider: "local".into(),
            version: 1,
            resources: vec![
                res("a", ResourceKind::Package, ResourceAction::Create, Risk::L0),
                res("b", ResourceKind::Service, ResourceAction::Update, Risk::L3),
            ],
        };
        assert_eq!(peak_risk(&plan), Risk::L3);
    }

    #[test]
    fn propose_is_idempotent_per_plan_and_version() {
        let plan = InfraPlan {
            plan_id: "p5".into(),
            target_host: "self".into(),
            provider: "local".into(),
            version: 1,
            resources: vec![res("a", ResourceKind::Package, ResourceAction::Create, Risk::L1)],
        };
        let mut d = InfraDaemon::new();
        assert_eq!(d.propose(plan.clone()).unwrap(), PlanStatus::Proposed);
        // 同 plan_id + 同版本 → 幂等返回。
        assert_eq!(d.propose(plan).unwrap(), PlanStatus::Proposed);
        // 状态回填后幂等返回新状态。
        d.set_status("p5", PlanStatus::Approved);
        assert_eq!(d.status("p5"), Some(PlanStatus::Approved));
    }

    #[test]
    fn status_transitions_are_registered_not_judged() {
        let plan = InfraPlan {
            plan_id: "p6".into(),
            target_host: "self".into(),
            provider: "local".into(),
            version: 1,
            resources: vec![res("a", ResourceKind::Package, ResourceAction::Create, Risk::L1)],
        };
        let mut d = InfraDaemon::new();
        d.propose(plan).unwrap();
        // 本服务只登记：Proposed → Approved → Applied 由宿主审批链驱动。
        d.set_status("p6", PlanStatus::Approved);
        d.set_status("p6", PlanStatus::Applied);
        assert_eq!(d.status("p6"), Some(PlanStatus::Applied));
        assert!(d.pending().is_empty());
    }
}