// ais-served：本地推理服务 + 云端回退路由。
// 后端：llama.cpp server / Ollama（OpenAI 兼容）；回退 DeepSeek 经 pi-ai。
// 本模块（M1）实现纯逻辑的「路由决策」：本地优先、敏感任务强制本地、按预算回退云端。

use ais_core::Budget;

pub mod circuit_breaker;
pub mod rpc;

pub use circuit_breaker::{CircuitBreaker, CircuitState, Decision};

/// 推理结果去向（本地 / 云端）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Local,
    Cloud,
}

/// 路由配置。
#[derive(Debug, Clone)]
pub struct ServeConfig {
    /// 本地推理端点（OpenAI 兼容），如 http://127.0.0.1:8080/v1
    pub local_endpoint: String,
    /// 云端 provider（经 pi-ai），如 deepseek
    pub cloud_provider: String,
    /// 是否本地优先（默认 true）
    pub local_first: bool,
    /// 敏感任务是否强制本地（默认 true）
    pub sensitive_force_local: bool,
}

impl Default for ServeConfig {
    fn default() -> Self {
        ServeConfig {
            local_endpoint: "http://127.0.0.1:8080/v1".into(),
            cloud_provider: "deepseek".into(),
            local_first: true,
            sensitive_force_local: true,
        }
    }
}

/// 路由决策：给定任务是否敏感、预算与本地健康状态，决定走本地还是云端。
///
/// 规则（对应 default-policy.yaml 的 model 段）：
/// 1. 敏感任务强制本地（若本地不可用则报错，不回退）。
/// 2. 本地优先 + 本地健康 → 本地。
/// 3. 本地不可用或预算允许回退 → 云端。
pub fn decide(
    cfg: &ServeConfig,
    sensitive: bool,
    local_healthy: bool,
    budget: &Budget,
) -> Result<Backend, &'static str> {
    if sensitive && cfg.sensitive_force_local {
        if local_healthy {
            return Ok(Backend::Local);
        }
        return Err("sensitive task requires local, but local backend is unavailable");
    }
    if cfg.local_first && local_healthy {
        return Ok(Backend::Local);
    }
    // 回退云端：预算有云端 token 配额即允许（MVP 用 max_tokens 作为总预算上限的简化）
    if budget.max_tokens > 0 {
        Ok(Backend::Cloud)
    } else {
        Err("no budget for cloud fallback")
    }
}

/// 依据熔断器状态做路由闸门：熔断（open 或 half-open 试探未放行）直接拒绝，
/// 触发方应转入 `AwaitingHuman`；否则委托给 [`decide`] 继续常规路由。
///
/// `now_ms` 为当前时间，`turn` 为请求轮次（用于 half-open 单次试探语义）。
pub fn decide_with_breaker(
    cfg: &ServeConfig,
    sensitive: bool,
    local_healthy: bool,
    budget: &Budget,
    breaker: &mut CircuitBreaker,
    now_ms: u64,
    turn: u64,
) -> Result<Backend, &'static str> {
    if breaker.allow(now_ms, turn) == Decision::Reject {
        return Err("circuit open: consecutive model timeouts tripped the breaker");
    }
    decide(cfg, sensitive, local_healthy, budget)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ais_core::TaskSpec;

    fn budget(tokens: u64) -> Budget {
        Budget { max_tokens: tokens, ..Budget::default() }
    }

    #[test]
    fn local_first_and_healthy_goes_local() {
        let cfg = ServeConfig::default();
        assert_eq!(decide(&cfg, false, true, &budget(1000)), Ok(Backend::Local));
    }

    #[test]
    fn unhealthy_falls_back_to_cloud() {
        let cfg = ServeConfig::default();
        assert_eq!(decide(&cfg, false, false, &budget(1000)), Ok(Backend::Cloud));
    }

    #[test]
    fn sensitive_forces_local_and_errors_if_unavailable() {
        let cfg = ServeConfig::default();
        assert_eq!(decide(&cfg, true, true, &budget(1000)), Ok(Backend::Local));
        assert!(decide(&cfg, true, false, &budget(1000)).is_err());
    }

    #[test]
    fn no_budget_no_cloud_fallback() {
        let cfg = ServeConfig::default();
        assert!(decide(&cfg, false, false, &budget(0)).is_err());
    }

    #[test]
    fn task_spec_not_sensitive_by_default() {
        // TaskSpec 与路由解耦；敏感标记由上层依据意图/角色判定（此处仅验证类型可用）
        let spec = TaskSpec {
            id: "t".into(),
            idempotency_key: "k".into(),
            intent: "整理文件".into(),
            role: "assistant".into(),
            host_fingerprint: "fp".into(),
            budget: Budget::default(),
        };
        assert_eq!(spec.role, "assistant");
    }

    #[test]
    fn breaker_trips_and_routes_to_awaiting_human_path() {
        let cfg = ServeConfig::default();
        let budget = Budget::default(); // threshold=max_failures=3
        let mut breaker = CircuitBreaker::from_budget(&budget);

        // 连续 3 次超时：前两次放行并报失败，第三次报失败后熔断
        for turn in 0..3 {
            assert_eq!(decide_with_breaker(&cfg, false, true, &budget, &mut breaker, 0, turn), Ok(Backend::Local));
            breaker.on_result(false, 0, turn); // 模型超时 = 失败
        }
        assert!(breaker.is_open());

        // 熔断期新请求被拒绝（上层据此转入 awaiting_human）
        assert!(decide_with_breaker(&cfg, false, true, &budget, &mut breaker, 100, 10).is_err());
    }
}
