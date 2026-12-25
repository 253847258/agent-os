//! 纯逻辑熔断器（circuit breaker）。
//!
//! 语义（落地 fault-injection.md F9：模型连续超时 → 熔断 → awaiting_human）：
//! - 连续失败次数达到阈值的「熔断」（open），后续请求直接被拒绝；
//! - open 状态经历可配置的冷却时长后进入 half-open，放行单个试探请求；
//! - half-open 试探成功则 close（恢复），失败则重新 open 并重新计时冷却。
//!
//! 本模块不接任何真实 IO：时间由调用方显式传入（`now_ms`），
//! 结果以纯函数/结构表达，便于单元测试与故障注入。

/// 熔断器状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CircuitState {
    /// 闭合：正常放行请求。
    Closed,
    /// 熔断：直接拒绝请求（路由至 awaiting_human 路径）。
    Open,
    /// 半开：冷却后放行单个试探请求。
    HalfOpen,
}

/// 一次请求试探的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// 放行请求。
    Allow,
    /// 拒绝请求（熔断期或 half-open 试探未通过）。
    Reject,
}

/// 纯逻辑熔断器。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CircuitBreaker {
    /// 连续失败次数达到该值即熔断。
    threshold: u32,
    /// 冷却时长（毫秒）。
    cooldown_ms: u64,
    /// 当前状态。
    state: CircuitState,
    /// 当前连续失败计数（仅在 `Closed`/`HalfOpen` 下有意义）。
    consecutive_failures: u32,
    /// 状态进入 `Open` 的时间戳（毫秒），用于计算冷却窗口。
    opened_at_ms: u64,
    /// 半开试探请求的轮次编号（用于「单次试探」语义）。
    half_open_turn: u64,
}

impl CircuitBreaker {
    /// 依据预算参数构造一个初始闭合的熔断器。
    ///
    /// 阈值为 0 视为「禁用熔断」，始终 `Allow`。
    pub fn new(threshold: u32, cooldown_ms: u64) -> Self {
        CircuitBreaker {
            threshold,
            cooldown_ms,
            state: CircuitState::Closed,
            consecutive_failures: 0,
            opened_at_ms: 0,
            half_open_turn: 0,
        }
    }

    /// 从 `Budget` 派生参数构造。
    pub fn from_budget(budget: &ais_core::Budget) -> Self {
        Self::new(budget.circuit_break_threshold, budget.circuit_break_cooldown_ms)
    }

    /// 当前状态。
    pub fn state(&self) -> CircuitState {
        self.state
    }

    /// 当前连续失败计数。
    pub fn consecutive_failures(&self) -> u32 {
        self.consecutive_failures
    }

    /// 是否正在熔断（open）。
    pub fn is_open(&self) -> bool {
        self.state == CircuitState::Open
    }

    /// 进入下一轮：在放行请求前询问是否允许。
    ///
    /// `now_ms` 为当前时间；`now_turn` 为调用方为 half-open 试探测得的当前轮次
    /// 编号（用于保证「单次试探」语义，见 [`Self::on_result`]）。无并发场景下可传 `0`。
    pub fn allow(&mut self, now_ms: u64, now_turn: u64) -> Decision {
        if self.threshold == 0 {
            return Decision::Allow;
        }
        match self.state {
            CircuitState::Closed | CircuitState::HalfOpen => Decision::Allow,
            CircuitState::Open => {
                if now_ms.saturating_sub(self.opened_at_ms) >= self.cooldown_ms {
                    self.state = CircuitState::HalfOpen;
                    self.half_open_turn = now_turn;
                    Decision::Allow
                } else {
                    Decision::Reject
                }
            }
        }
    }

    /// 汇报一次请求结果，驱动状态迁移。
    ///
    /// - `success`：请求成功与否；
    /// - `now_ms`：当前时间；
    /// - `turn`：请求发起的轮次编号，用于识别「是否是当前半开试探」。
    ///
    /// 规则：`Closed`/`HalfOpen` 下成功清零计数并回到 `Closed`；
    /// 失败则计数 +1，达到阈值转 `Open`（half-open 试探失败立即重新 `Open`）。
    /// 若汇报的轮次不是当前半开试探（旧响应），直接忽略，避免误判。
    pub fn on_result(&mut self, success: bool, now_ms: u64, turn: u64) {
        if self.threshold == 0 {
            return;
        }
        match self.state {
            CircuitState::Closed => {
                if success {
                    self.consecutive_failures = 0;
                } else {
                    self.consecutive_failures += 1;
                    if self.consecutive_failures >= self.threshold {
                        self.open(now_ms);
                    }
                }
            }
            CircuitState::HalfOpen => {
                if turn != self.half_open_turn {
                    // 非当前试探的迟到响应，忽略，保持 half-open 等待试探结果。
                    return;
                }
                if success {
                    self.state = CircuitState::Closed;
                    self.consecutive_failures = 0;
                } else {
                    self.open(now_ms);
                }
            }
            CircuitState::Open => {
                // 熔断期不应有被放行的请求；防御性忽略。
            }
        }
    }

    /// 直接强制重置为闭合（供测试或人工复位）。
    pub fn reset(&mut self) {
        self.state = CircuitState::Closed;
        self.consecutive_failures = 0;
        self.opened_at_ms = 0;
        self.half_open_turn = 0;
    }

    fn open(&mut self, now_ms: u64) {
        self.state = CircuitState::Open;
        self.consecutive_failures = 0;
        self.opened_at_ms = now_ms;
        self.half_open_turn = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consecutive_failures_trip_open() {
        let mut cb = CircuitBreaker::new(3, 1000);
        // 前两次失败仍放行
        for turn in 0..2 {
            assert_eq!(cb.allow(0, turn), Decision::Allow);
            cb.on_result(false, 0, turn);
        }
        assert_eq!(cb.state(), CircuitState::Closed);
        // 第三次失败达到阈值 → open
        assert_eq!(cb.allow(0, 2), Decision::Allow);
        cb.on_result(false, 0, 2);
        assert!(cb.is_open());
    }

    #[test]
    fn open_rejects_new_requests() {
        let mut cb = CircuitBreaker::new(2, 1000);
        for turn in 0..2 {
            assert_eq!(cb.allow(0, turn), Decision::Allow);
            cb.on_result(false, 0, turn);
        }
        assert!(cb.is_open());
        // 冷却窗口内的新请求被拒
        assert_eq!(cb.allow(500, 10), Decision::Reject);
        assert_eq!(cb.allow(999, 11), Decision::Reject);
    }

    #[test]
    fn half_open_after_cooldown_and_success_closes() {
        let mut cb = CircuitBreaker::new(2, 1000);
        for turn in 0..2 {
            assert_eq!(cb.allow(0, turn), Decision::Allow);
            cb.on_result(false, 0, turn);
        }
        assert!(cb.is_open());
        // 冷却结束后放行一个试探请求，进入 half-open
        assert_eq!(cb.allow(1000, 20), Decision::Allow);
        assert_eq!(cb.state(), CircuitState::HalfOpen);
        // 试探成功 → close
        cb.on_result(true, 1000, 20);
        assert_eq!(cb.state(), CircuitState::Closed);
        assert!(!cb.is_open());
        assert_eq!(cb.consecutive_failures(), 0);
    }

    #[test]
    fn half_open_failure_reopens_and_recooldowns() {
        let mut cb = CircuitBreaker::new(2, 1000);
        for turn in 0..2 {
            assert_eq!(cb.allow(0, turn), Decision::Allow);
            cb.on_result(false, 0, turn);
        }
        assert!(cb.is_open());
        // 冷却后试探
        assert_eq!(cb.allow(1000, 20), Decision::Allow);
        // 试探失败 → 重新 open
        cb.on_result(false, 1000, 20);
        assert!(cb.is_open());
        // 新的冷却窗口内继续拒绝
        assert_eq!(cb.allow(1500, 30), Decision::Reject);
    }

    #[test]
    fn success_resets_consecutive_count() {
        let mut cb = CircuitBreaker::new(3, 1000);
        assert_eq!(cb.allow(0, 0), Decision::Allow);
        cb.on_result(false, 0, 0);
        assert_eq!(cb.allow(1, 1), Decision::Allow);
        cb.on_result(false, 1, 1);
        assert_eq!(cb.consecutive_failures(), 2);
        // 一次成功清零
        assert_eq!(cb.allow(2, 2), Decision::Allow);
        cb.on_result(true, 2, 2);
        assert_eq!(cb.consecutive_failures(), 0);
        assert_eq!(cb.state(), CircuitState::Closed);
    }

    #[test]
    fn zero_threshold_disables_breaker() {
        let mut cb = CircuitBreaker::new(0, 1000);
        for turn in 0..100 {
            assert_eq!(cb.allow(0, turn), Decision::Allow);
            cb.on_result(false, 0, turn);
        }
        assert_eq!(cb.state(), CircuitState::Closed);
    }

    #[test]
    fn from_budget_uses_parametrized_fields() {
        let budget = ais_core::Budget {
            circuit_break_threshold: 5,
            circuit_break_cooldown_ms: 42,
            ..ais_core::Budget::default()
        };
        let mut cb = CircuitBreaker::from_budget(&budget);
        for turn in 0..5 {
            assert_eq!(cb.allow(0, turn), Decision::Allow);
            cb.on_result(false, 0, turn);
        }
        assert!(cb.is_open());
        // 冷却 42ms 内拒绝
        assert_eq!(cb.allow(41, 100), Decision::Reject);
        // 42ms 后放行试探
        assert_eq!(cb.allow(42, 101), Decision::Allow);
        assert_eq!(cb.state(), CircuitState::HalfOpen);
    }
}
