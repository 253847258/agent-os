// ais-policyd：系统策略与签名审批。
// M2 核心：风险分级、哈希绑定、TTL、nonce 一次性、双人规则、默认拒绝。
// 本模块（M1 先行落地纯逻辑）实现审批单据校验，可与契约 contracts/*.schema.json 对齐。

use std::collections::HashSet;
use std::time::{SystemTime, UNIX_EPOCH};

/// 风险分级与禁止命令匹配（依赖 ais-core 的 Risk）。
pub mod risk;

/// RPC 服务端：把 `ApprovalGate` 暴露为 JSON socket 服务。
pub mod rpc;

/// 审批请求（与 contracts/approval-request.schema.json 对齐）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalRequest {
    pub id: String,
    pub task_id: String,
    pub plan_version: u32,
    pub plan_hash: String,
    pub commands_hash: String,
    pub host_fingerprint: String,
    /// 1 = 单人；2 = 双人（须不同审批人）
    pub approvals_required: u8,
    pub created_at_ms: u64,
    pub expires_at_ms: u64,
    pub nonce: String,
}

/// 审批授予（与 contracts/approval.schema.json 对齐）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovalGrant {
    pub request_id: String,
    pub nonce: String,
    pub approver: String,
    pub signed_at_ms: u64,
    pub signature: String,
}

#[derive(Debug, PartialEq)]
pub enum VerifyError {
    Expired,
    NonceMismatch,
    NonceReused,
    InvalidSignature,
    InsufficientApprovals { have: usize, need: u8 },
    DuplicateApprover,
    /// 发起者（BOT/actor）权限域越界：请求风险高于其登记的预算。
    RiskOverActorBudget { actor: String, risk: String, budget: String },
}

/// 审批状态机：收集授予，校验后给出是否放行。
#[derive(Default)]
pub struct ApprovalGate {
    /// 已消费的 (nonce, approver)（防重放：同一审批人对同一 nonce 只能验证一次，
    /// 但不同审批人对同一请求 nonce 各可验证一次——这是双人审批的正常流程）。
    consumed_nonces: HashSet<(String, String)>,
    /// 发起者权限域（M9-P5）：actor 名（如 bot:ops-bot）→ 风险预算数值。
    /// 未登记的 actor 不受限（向后兼容；只有登记了的 BOT 被约束）。
    actor_budgets: std::collections::HashMap<String, u32>,
}

fn risk_level(r: ais_core::Risk) -> u32 {
    match r {
        ais_core::Risk::L0 => 0,
        ais_core::Risk::L1 => 1,
        ais_core::Risk::L2 => 2,
        ais_core::Risk::L3 => 3,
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

impl ApprovalGate {
    pub fn new() -> Self {
        Self::default()
    }

    /// 校验「请求与我实际执行的命令/目标」是否一致（哈希绑定，任一变化即失效）。
    pub fn check_binding(
        req: &ApprovalRequest,
        expected_plan_hash: &str,
        expected_commands_hash: &str,
        expected_host_fingerprint: &str,
    ) -> bool {
        req.plan_hash == expected_plan_hash
            && req.commands_hash == expected_commands_hash
            && req.host_fingerprint == expected_host_fingerprint
    }

    /// 校验单个授予是否有效（TTL、nonce、签名）。
    /// 签名目前以「非空 + 长度下限」占位，真实验签在 M2 接入本地密钥/ed25519。
    pub fn verify_grant(
        &mut self,
        req: &ApprovalRequest,
        grant: &ApprovalGrant,
        now_ms: u64,
    ) -> Result<(), VerifyError> {
        if now_ms > req.expires_at_ms {
            return Err(VerifyError::Expired);
        }
        if grant.nonce != req.nonce {
            return Err(VerifyError::NonceMismatch);
        }
        // 防重放：同一审批人对同一 nonce 只能消费一次；
        // 不同审批人（如双人审批 alice/bob）可各自消费同一请求 nonce。
        let key = (grant.nonce.clone(), grant.approver.clone());
        if self.consumed_nonces.contains(&key) {
            return Err(VerifyError::NonceReused);
        }
        if grant.signature.len() < 16 {
            return Err(VerifyError::InvalidSignature);
        }
        // 校验通过即消费 nonce（该审批人维度一次性）
        self.consumed_nonces.insert(key);
        Ok(())
    }

    /// 判段一组（已各自 verify_grant 通过的）授予是否满足放行：
    /// - 数量 >= approvals_required
    /// - 双人时须不同审批人
    pub fn sufficient(
        req: &ApprovalRequest,
        grants: &[&ApprovalGrant],
    ) -> Result<(), VerifyError> {
        if req.approvals_required == 2 {
            let mut approvers: Vec<&str> = grants.iter().map(|g| g.approver.as_str()).collect();
            approvers.sort();
            if approvers.len() >= 2 && approvers[0] == approvers[1] {
                // 至少需要两个不同人；若有重复只算一个
            }
            let distinct: HashSet<&str> = grants.iter().map(|g| g.approver.as_str()).collect();
            if (distinct.len() as u8) < req.approvals_required {
                return Err(VerifyError::InsufficientApprovals { have: distinct.len(), need: req.approvals_required });
            }
        } else if (grants.len() as u8) < req.approvals_required {
            return Err(VerifyError::InsufficientApprovals { have: grants.len(), need: req.approvals_required });
        }
        Ok(())
    }

    /// 登记发起者权限域（M9-P5：BOT 注册时由编排器调用）。
    /// `actor` 形如 `bot:ops-bot`；预算为该 actor 可发起的最高风险。
    pub fn set_actor_budget(&mut self, actor: &str, budget: ais_core::Risk) {
        self.actor_budgets.insert(actor.to_string(), risk_level(budget));
    }

    /// 校验发起者权限域：登记了预算的 actor，其请求风险不得越界
    /// （纵深防御：agentd 已按 BOT risk_budget 拒绝，policyd 再查一层）。
    /// 未登记的 actor 不受限（向后兼容）。
    pub fn check_actor_risk(
        &self,
        actor: &str,
        risk: ais_core::Risk,
    ) -> Result<(), VerifyError> {
        match self.actor_budgets.get(actor) {
            Some(budget) if risk_level(risk) > *budget => Err(VerifyError::RiskOverActorBudget {
                actor: actor.to_string(),
                risk: risk_name(risk).to_string(),
                budget: match *budget {
                    0 => "L0", 1 => "L1", 2 => "L2", _ => "L3",
                }
                .to_string(),
            }),
            _ => Ok(()),
        }
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(required: u8, expires_in_ms: u64) -> ApprovalRequest {
        ApprovalRequest {
            id: "r1".into(), task_id: "t1".into(), plan_version: 1,
            plan_hash: "ph".into(), commands_hash: "ch".into(),
            host_fingerprint: "fp".into(), approvals_required: required,
            created_at_ms: 0, expires_at_ms: expires_in_ms, nonce: "n1".into(),
        }
    }
    fn grant(approver: &str) -> ApprovalGrant {
        ApprovalGrant { request_id: "r1".into(), nonce: "n1".into(),
            approver: approver.into(), signed_at_ms: 0, signature: "sig-0123456789abcdef".into() }
    }

    #[test]
    fn binding_must_match_all() {
        let r = req(1, 9999);
        assert!(ApprovalGate::check_binding(&r, "ph", "ch", "fp"));
        assert!(!ApprovalGate::check_binding(&r, "ph", "ch", "WRONG"));
        assert!(!ApprovalGate::check_binding(&r, "OTHER", "ch", "fp"));
    }

    #[test]
    fn expired_is_rejected() {
        let mut g = ApprovalGate::new();
        let r = req(1, 100); // 已过期
        assert_eq!(g.verify_grant(&r, &grant("alice"), 101), Err(VerifyError::Expired));
    }

    #[test]
    fn nonce_single_use() {
        let mut g = ApprovalGate::new();
        let r = req(1, 9999);
        let gr = grant("alice");
        assert!(g.verify_grant(&r, &gr, 50).is_ok());
        // 同一 nonce 二次（重放）被拒
        assert_eq!(g.verify_grant(&r, &gr, 50), Err(VerifyError::NonceReused));
    }

    #[test]
    fn dual_approvers_share_request_nonce() {
        // 双人审批：alice/bob 对同一请求 nonce 各验证一次，不触发重放。
        let mut g = ApprovalGate::new();
        let r = req(2, 9999);
        let a = grant("alice");
        let b = grant("bob");
        assert!(g.verify_grant(&r, &a, 50).is_ok());
        assert!(g.verify_grant(&r, &b, 50).is_ok());
        // 但 alice 再次重放自己的授予仍被拒。
        assert_eq!(g.verify_grant(&r, &a, 50), Err(VerifyError::NonceReused));
    }

    #[test]
    fn dual_requires_two_distinct() {
        let r = req(2, 9999);
        let a = grant("alice");
        let b = grant("bob");
        let a2 = grant("alice");
        // 单人不足
        assert_eq!(ApprovalGate::sufficient(&r, &[&a]), Err(VerifyError::InsufficientApprovals { have: 1, need: 2 }));
        // 两个不同人满足
        assert!(ApprovalGate::sufficient(&r, &[&a, &b]).is_ok());
        // 同一个人给两次 → 只算 1 人，仍不足
        assert!(ApprovalGate::sufficient(&r, &[&a, &a2]).is_err());
    }

    #[test]
    fn default_deny_when_no_grant() {
        let r = req(1, 9999);
        let g: Vec<&ApprovalGrant> = vec![];
        assert!(ApprovalGate::sufficient(&r, &g).is_err());
    }

    /// 故障注入套件（与 tests/fault-injection.md 对齐）。
    /// F4 = 审批 TTL 过期后乱序到达应拒绝（expired）。
    /// F5 = 凭证 nonce 二次提交应拒绝。
    /// 命名统一加 `fault_f4_` / `fault_f5_` 前缀，便于与规划文档逐条对应。
    pub mod fault {
        use super::*;

        fn req(required: u8, expires_at_ms: u64) -> ApprovalRequest {
            ApprovalRequest {
                id: "r1".into(),
                task_id: "t1".into(),
                plan_version: 1,
                plan_hash: "ph".into(),
                commands_hash: "ch".into(),
                host_fingerprint: "fp".into(),
                approvals_required: required,
                created_at_ms: 0,
                expires_at_ms,
                nonce: "n1".into(),
            }
        }

        fn grant(approver: &str, nonce: &str, signature_len: usize) -> ApprovalGrant {
            ApprovalGrant {
                request_id: "r1".into(),
                nonce: nonce.into(),
                approver: approver.into(),
                signed_at_ms: 0,
                signature: "x".repeat(signature_len),
            }
        }

        /// F4：请求 TTL 过期后，即使签名/nonce 都正确也必须拒绝（expired）。
        #[test]
        fn fault_f4_ttl_expired_rejected() {
            let mut gate = ApprovalGate::new();
            let r = req(1, 1_000); // 过期点 = 1000
            // 乱序到达：now_ms 远晚于 expires_at_ms。
            let g = grant("alice", "n1", 32);
            assert_eq!(
                gate.verify_grant(&r, &g, 2_000),
                Err(VerifyError::Expired)
            );
        }

        /// F4：过期后，即便签名正确（>=16）且 nonce 从未提交，依旧拒绝且不消费 nonce。
        /// 后续同 nonce 再次验证仍报 Expired（不会走到重放/签名分支）。
        #[test]
        fn fault_f4_ttl_expired_rejects_valid_signature_and_nonce() {
            let mut gate = ApprovalGate::new();
            let r = req(1, 100);
            let g = grant("alice", "n1", 64);
            // 第一次：过期拒绝。
            assert_eq!(gate.verify_grant(&r, &g, 101), Err(VerifyError::Expired));
            // 再次尝试：依然是 Expired（不是 NonceReused），证明 nonce 未被消费。
            assert_eq!(gate.verify_grant(&r, &g, 101), Err(VerifyError::Expired));
            assert_eq!(gate.verify_grant(&r, &g, 101), Err(VerifyError::Expired));
        }

        /// F5：同一 (nonce, approver) 二次提交必须拒绝（NonceReused）。
        #[test]
        fn fault_f5_nonce_replay_rejected() {
            let mut gate = ApprovalGate::new();
            let r = req(1, 9999);
            let g = grant("alice", "n1", 32);
            assert!(gate.verify_grant(&r, &g, 50).is_ok());
            // 同一审批人 + 同一 nonce 再次提交 → 重放拒绝。
            assert_eq!(
                gate.verify_grant(&r, &g, 50),
                Err(VerifyError::NonceReused)
            );
        }

        /// F5 双人审批：不同 approver 对同一请求 nonce 各提交一次，均应放行。
        #[test]
        fn fault_f5_dual_approvers_each_once_allowed() {
            let mut gate = ApprovalGate::new();
            let r = req(2, 9999);
            let alice = grant("alice", "n1", 32);
            let bob = grant("bob", "n1", 32);
            assert!(gate.verify_grant(&r, &alice, 50).is_ok());
            assert!(gate.verify_grant(&r, &bob, 50).is_ok());
            // 满足双人：两个不同审批人。
            let grants = [&alice, &bob];
            assert!(ApprovalGate::sufficient(&r, &grants).is_ok());
        }

        /// 边界：grant 的 nonce 与请求 nonce 不一致 → NonceMismatch。
        #[test]
        fn fault_f5_nonce_mismatch_rejected() {
            let mut gate = ApprovalGate::new();
            let r = req(1, 9999); // req.nonce = "n1"
            let g = grant("alice", "other-nonce", 32);
            assert_eq!(
                gate.verify_grant(&r, &g, 50),
                Err(VerifyError::NonceMismatch)
            );
        }

        /// 边界：签名长度不足（<16）→ InvalidSignature，且不消费 nonce。
        #[test]
        fn fault_f5_short_signature_rejected() {
            let mut gate = ApprovalGate::new();
            let r = req(1, 9999);
            let g = grant("alice", "n1", 8); // 长度 8 < 16
            assert_eq!(
                gate.verify_grant(&r, &g, 50),
                Err(VerifyError::InvalidSignature)
            );
            // 因未消费，重试一次仍报 InvalidSignature（非 NonceReused）。
            assert_eq!(
                gate.verify_grant(&r, &g, 50),
                Err(VerifyError::InvalidSignature)
            );
        }

        /// 边界：空 grant 集 → 默认拒绝（不满足 approvals_required）。
        #[test]
        fn fault_f5_empty_grant_set_default_deny() {
            let r = req(1, 9999);
            assert_eq!(
                ApprovalGate::sufficient(&r, &[]),
                Err(VerifyError::InsufficientApprovals { have: 0, need: 1 })
            );
            // 双人审批空集同样拒绝。
            let r2 = req(2, 9999);
            assert_eq!(
                ApprovalGate::sufficient(&r2, &[]),
                Err(VerifyError::InsufficientApprovals { have: 0, need: 2 })
            );
        }
    }

    // ---------- M9-P5 actor 权限域（BOT 纵深防御） ----------

    #[test]
    fn actor_budget_blocks_over_risk() {
        let mut g = ApprovalGate::new();
        g.set_actor_budget("bot:ops-bot", ais_core::Risk::L2);
        // L1/L2 放行。
        assert!(g.check_actor_risk("bot:ops-bot", ais_core::Risk::L1).is_ok());
        assert!(g.check_actor_risk("bot:ops-bot", ais_core::Risk::L2).is_ok());
        // L3 越界拒绝。
        assert_eq!(
            g.check_actor_risk("bot:ops-bot", ais_core::Risk::L3),
            Err(VerifyError::RiskOverActorBudget {
                actor: "bot:ops-bot".into(),
                risk: "L3".into(),
                budget: "L2".into(),
            })
        );
    }

    #[test]
    fn unregistered_actor_is_unrestricted() {
        let g = ApprovalGate::new();
        // 未登记 actor 不受限（向后兼容；只有登记了的 BOT 被约束）。
        assert!(g.check_actor_risk("user:alice", ais_core::Risk::L3).is_ok());
        assert!(g.check_actor_risk("system:cron", ais_core::Risk::L3).is_ok());
    }

    #[test]
    fn actor_budget_can_be_raised() {
        let mut g = ApprovalGate::new();
        g.set_actor_budget("bot:ops-bot", ais_core::Risk::L2);
        assert!(g.check_actor_risk("bot:ops-bot", ais_core::Risk::L3).is_err());
        // 管理员升级预算 → 放行。
        g.set_actor_budget("bot:ops-bot", ais_core::Risk::L3);
        assert!(g.check_actor_risk("bot:ops-bot", ais_core::Risk::L3).is_ok());
    }
}