//! ais-agentd 的 BOT 注册表与动态子智能体（M9-P1，复刻 Pi Durable 的 BOT 语义）。
//!
//! 对齐《Pi BOT 复刻开发规划》P1：
//! - **BOT** = 有身份（名字）+ 模型绑定 + 工具集白名单 + 权限域（risk_budget）的
//!   长驻智能体（对齐 Pi 的 durable conversation per agent）；
//! - **动态子智能体**：BOT 在自身对话上下文里创建 child 任务（ownership 复用任务图
//!   owner 边），支持前台（父等待）/后台（anchor 不阻塞）；
//! - **消息唤醒**：bot_message 向 BOT 提一条输入 = 在其 anchor 任务下创建子任务；
//! - **安全**：BOT 的 risk_budget 是权限上限（P5 与 policyd 联动；本模块先承载字段
//!   与校验，不越过 agentd 既有审批守卫——所有子任务仍走 submit 语义）。

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// BOT 用量报告（M9-P5 复刻 Pi Durable 的「Usage and Cost」：per-conversation 计量）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotUsage {
    /// 消息数（bot_message 成功次数）。
    pub messages: u64,
    /// 子智能体数（spawn_subagent 成功次数）。
    pub subagents: u64,
    /// 按风险分级的消息+子智能体计数（L0-L3）。
    pub by_risk_l0: u64,
    pub by_risk_l1: u64,
    pub by_risk_l2: u64,
    pub by_risk_l3: u64,
}

impl BotUsage {
    /// 记录一次操作（消息或子智能体）。
    pub fn record(&mut self, risk: ais_core::Risk, is_subagent: bool) {
        if is_subagent {
            self.subagents += 1;
        } else {
            self.messages += 1;
        }
        match risk {
            ais_core::Risk::L0 => self.by_risk_l0 += 1,
            ais_core::Risk::L1 => self.by_risk_l1 += 1,
            ais_core::Risk::L2 => self.by_risk_l2 += 1,
            ais_core::Risk::L3 => self.by_risk_l3 += 1,
        }
    }

    /// 总操作数。
    pub fn total(&self) -> u64 {
        self.messages + self.subagents
    }
}

/// BOT 状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BotStatus {
    Idle,
    Busy,
    Stopped,
}

impl BotStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            BotStatus::Idle => "idle",
            BotStatus::Busy => "busy",
            BotStatus::Stopped => "stopped",
        }
    }
}

/// BOT 规格（create_bot 入参）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BotSpec {
    /// 唯一名（幂等键）。
    pub name: String,
    /// 绑定模型（None = served 默认路由）。
    pub model: Option<String>,
    /// 工具集白名单。
    pub tools: Vec<String>,
    /// 权限域上限：BOT 及其子智能体的任务风险不得高于此（默认 L2）。
    pub risk_budget: ais_core::Risk,
}

/// BOT 记录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Bot {
    pub bot_id: String,
    pub name: String,
    pub model: Option<String>,
    pub tools: Vec<String>,
    pub risk_budget: ais_core::Risk,
    pub status: BotStatus,
    pub created_at_ms: u64,
    /// anchor 任务 id（BOT 的持久对话锚点；子智能体/消息都挂在它之下）。
    pub anchor_task_id: String,
}

/// BOT 注册表错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BotError {
    /// 同名 BOT 已存在。
    Duplicate(String),
    /// 未知 bot。
    NotFound(String),
    /// 权限域越界：任务风险高于 BOT 的 risk_budget。
    RiskOverBudget { bot: String, risk: ais_core::Risk, budget: ais_core::Risk },
    /// BOT 已停止：不接受消息与子智能体。
    Stopped(String),
}

impl std::fmt::Display for BotError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BotError::Duplicate(n) => write!(f, "同名 BOT 已存在：{n}"),
            BotError::NotFound(n) => write!(f, "BOT 不存在：{n}"),
            BotError::RiskOverBudget { bot, risk, budget } => {
                write!(f, "BOT {bot} 的权限域越界：任务风险 {risk:?} > 预算 {budget:?}")
            }
            BotError::Stopped(n) => write!(f, "BOT 已停止，拒绝操作：{n}"),
        }
    }
}

impl std::error::Error for BotError {}

/// 风险数值（与其余模块同约定）。
fn risk_level(r: ais_core::Risk) -> u32 {
    match r {
        ais_core::Risk::L0 => 0,
        ais_core::Risk::L1 => 1,
        ais_core::Risk::L2 => 2,
        ais_core::Risk::L3 => 3,
    }
}

/// BOT 注册表（内存；SQLite 持久化由 store 层 `bots` 表承担，见 store.rs）。
///
/// 协作语义（对齐 Pi Durable）：
/// - create_bot 幂等（同 name 返回既有 bot）；
/// - 每个 BOT 建一个 **anchor 任务**（后台）作为持久对话锚点；
/// - bot_message / spawn_subagent 都在 anchor 下创建 child 任务（任务图天然可见）。
#[derive(Default)]
pub struct BotRegistry {
    /// bot_id → Bot。
    bots: HashMap<String, Bot>,
    /// name → bot_id（幂等索引）。
    name_index: HashMap<String, String>,
    seq: u64,
}

impl BotRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// 注册 BOT（幂等：同名返回既有）。`anchor_task_id` 由调用方（AgentDaemon）
    /// 为 BOT 创建的常驻任务 id。
    pub fn register(
        &mut self,
        spec: BotSpec,
        anchor_task_id: String,
        now_ms: u64,
    ) -> (String, Bot) {
        if let Some(existing) = self.name_index.get(&spec.name) {
            let bot = self.bots.get(existing).cloned().expect("索引应命中");
            return (bot.bot_id.clone(), bot);
        }
        self.seq += 1;
        let bot_id = format!("bot-{}", self.seq);
        let bot = Bot {
            bot_id: bot_id.clone(),
            name: spec.name.clone(),
            model: spec.model,
            tools: spec.tools,
            risk_budget: spec.risk_budget,
            status: BotStatus::Idle,
            created_at_ms: now_ms,
            anchor_task_id,
        };
        self.bots.insert(bot_id.clone(), bot.clone());
        self.name_index.insert(spec.name, bot_id.clone());
        (bot_id, bot)
    }

    /// 全部 BOT（按创建序）。
    pub fn list(&self) -> Vec<&Bot> {
        let mut v: Vec<&Bot> = self.bots.values().collect();
        v.sort_by_key(|b| b.created_at_ms);
        v
    }

    /// 按 bot_id 查。
    pub fn get(&self, bot_id: &str) -> Option<&Bot> {
        self.bots.get(bot_id)
    }

    /// 按名字查（幂等键）。
    pub fn get_by_name(&self, name: &str) -> Option<&Bot> {
        self.name_index.get(name).and_then(|id| self.bots.get(id))
    }

    /// 置状态。
    pub fn set_status(&mut self, bot_id: &str, status: BotStatus) -> Option<BotStatus> {
        let bot = self.bots.get_mut(bot_id)?;
        bot.status = status;
        Some(status)
    }

    /// 校验任务风险是否在 BOT 权限域内（越界拒绝）。
    pub fn check_budget(&self, bot_id: &str, risk: ais_core::Risk) -> Result<(), BotError> {
        let bot = self.bots.get(bot_id).ok_or_else(|| BotError::NotFound(bot_id.to_string()))?;
        if risk_level(risk) > risk_level(bot.risk_budget) {
            return Err(BotError::RiskOverBudget {
                bot: bot.name.clone(),
                risk,
                budget: bot.risk_budget,
            });
        }
        Ok(())
    }

    /// BOT 是否已停止。
    pub fn is_stopped(&self, bot_id: &str) -> bool {
        matches!(self.bots.get(bot_id).map(|b| b.status), Some(BotStatus::Stopped))
    }

    /// BOT 的 anchor 任务 id。
    pub fn anchor(&self, bot_id: &str) -> Option<String> {
        self.bots.get(bot_id).map(|b| b.anchor_task_id.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(name: &str) -> BotSpec {
        BotSpec {
            name: name.into(),
            model: None,
            tools: vec!["file".into(), "shell".into()],
            risk_budget: ais_core::Risk::L2,
        }
    }

    #[test]
    fn register_is_idempotent_by_name() {
        let mut r = BotRegistry::new();
        let (id1, b1) = r.register(spec("ops-bot"), "anchor-1".into(), 100);
        let (id2, _) = r.register(spec("ops-bot"), "anchor-2".into(), 200);
        assert_eq!(id1, id2, "同名幂等");
        assert_eq!(b1.anchor_task_id, "anchor-1", "既有记录不被覆盖");
        assert_eq!(r.list().len(), 1);
    }

    #[test]
    fn budget_check_rejects_over_risk() {
        let mut r = BotRegistry::new();
        let (id, _) = r.register(spec("ops-bot"), "a".into(), 100);
        assert!(r.check_budget(&id, ais_core::Risk::L1).is_ok());
        assert!(r.check_budget(&id, ais_core::Risk::L2).is_ok());
        assert!(matches!(
            r.check_budget(&id, ais_core::Risk::L3),
            Err(BotError::RiskOverBudget { .. })
        ));
    }

    #[test]
    fn stop_and_lifecycle() {
        let mut r = BotRegistry::new();
        let (id, _) = r.register(spec("ops-bot"), "a".into(), 100);
        r.set_status(&id, BotStatus::Stopped);
        assert!(r.is_stopped(&id));
        assert_eq!(r.get(&id).unwrap().status, BotStatus::Stopped);
        r.set_status(&id, BotStatus::Idle);
        assert!(!r.is_stopped(&id));
    }

    #[test]
    fn get_by_name_and_anchor() {
        let mut r = BotRegistry::new();
        let (id, _) = r.register(spec("ops-bot"), "anchor-9".into(), 100);
        assert_eq!(r.get_by_name("ops-bot").unwrap().bot_id, id);
        assert_eq!(r.anchor(&id), Some("anchor-9".to_string()));
        assert!(r.get_by_name("nope").is_none());
        assert!(r.get("nope").is_none());
    }
}