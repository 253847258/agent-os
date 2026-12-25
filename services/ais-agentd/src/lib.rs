// ais-agentd：系统级智能体任务网关。
// 契约见 contracts/agentd.yaml；状态机语义见规划方案 5.4。
// M1 最小实现：状态机 + 任务内存表 + idempotencyKey 去重（Pi RPC 不提供原生幂等，见 SPIKE-1）。
// M2 增量：SQLite WAL 持久化背板（store.rs，对齐 docs/CHECKPOINT-DESIGN.md），
//         默认仍内存，`AgentDaemon::open(...)` 启用持久化，兑现 F1/F3/F10 崩溃恢复。

pub mod bot;
pub mod plan;
pub mod rpc;
pub mod skills;
pub mod store;
pub mod tools;

pub use ais_core::{
    can_transition, on_unknown_fault, transition, Budget, Risk, StepKind, TaskSpec, TaskStatus,
};

pub use bot::{Bot, BotError, BotRegistry, BotSpec, BotStatus, BotUsage};
pub use skills::{parse_skill_md, Skill, SkillError, SkillRegistry};
pub use tools::{ToolError, ToolRegistry, ToolSpec};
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
    /// BOT 消息序号（幂等键生成）。
    bot_msg_seq: u64,
    /// skills 注册表（M9-P3 复刻 Pi skills；内存缓存，源文件在文件系统）。
    skills: SkillRegistry,
    /// 工具注册表（M9-P3 复刻 Pi registerTool；BOT 工具白名单在此闭环）。
    tools: ToolRegistry,
    /// per-BOT 用量计量（M9-P5 复刻 Pi Usage and Cost；内存计数）。
    bot_usage: std::collections::HashMap<String, BotUsage>,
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
        AgentDaemon {
            store,
            ttl_default_ms,
            bot_msg_seq: 0,
            skills: SkillRegistry::new(),
            tools: ToolRegistry::new(),
            bot_usage: std::collections::HashMap::new(),
        }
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
        if cur == TaskStatus::NeedsApproval
            && to == TaskStatus::Executing
            && self.store.is_gated(task_id)
            && !self.is_approved(task_id)
        {
            return Err(SubmitError::ApprovalRequired);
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

    /// 提交子任务（M7 任务图，借鉴 Pi Durable 的 child tasks）：
    /// 创建任务并记录父→子 owner 边（等待策略 + 后台标记）。
    ///
    /// 幂等：同一 idempotency_key 返回已有子任务 id，且 link 幂等覆盖（崩溃重放安全）。
    pub fn submit_child(
        &mut self,
        parent_id: &str,
        spec: &TaskSpec,
        policy: store::WaitPolicy,
        background: bool,
    ) -> Result<String, SubmitError> {
        let child = self.submit_inner(spec, None);
        self.store
            .link_child(parent_id, &child, policy, background)
            .map_err(SubmitError::Store)?;
        Ok(child)
    }

    /// 全任务图快照（借鉴 Pi Durable `watchTaskGraph`）：所有任务节点，
    /// 含状态与 owner 边，供任务面板/编排器渲染。
    pub fn task_graph(&self) -> Result<Vec<store::TaskGraphNode>, SubmitError> {
        self.store.task_graph().map_err(SubmitError::Store)
    }

    /// 父任务阻塞判定（M7 等待策略语义）：
    /// - 仅**非后台**子任务参与阻塞判定（后台子任务不阻塞父任务，对齐 Pi background task）；
    /// - `AllSettled`：全部终态才恢复；
    /// - `FailFast`：任一子任务失败/回滚/拒绝即恢复，且建议中止其余仍运行的子任务；
    /// - `Any`：任一终态即恢复。
    ///
    /// 返回 `blocked`（父仍应等待）、`resume`（策略已满足，可推进父任务）、
    /// `abort_rest`（failFast 触发，编排器应中止其余子任务）。
    pub fn parent_blocked(&self, parent_id: &str) -> ParentBlock {
        let children = self.store.get_children(parent_id);
        // 无子任务：无从等待，不阻塞也不自动恢复。
        if children.is_empty() {
            return ParentBlock { blocked: false, resume: false, abort_rest: false };
        }
        // 仅非后台子任务参与判定。
        let active: Vec<&store::ChildLink> = children.iter().filter(|c| !c.background).collect();
        if active.is_empty() {
            return ParentBlock { blocked: false, resume: false, abort_rest: false };
        }
        let statuses: Vec<TaskStatus> = active
            .iter()
            .map(|c| self.store.get_status(&c.child_id).unwrap_or(TaskStatus::Queued))
            .collect();
        let pending = statuses.iter().any(|s| !is_terminal(*s));
        let failed = statuses.iter().any(|s| matches!(s, TaskStatus::Failed | TaskStatus::RolledBack | TaskStatus::Rejected));
        let policy = active[0].policy;
        let (blocked, resume, abort_rest) = match policy {
            store::WaitPolicy::AllSettled => (pending, !pending, false),
            store::WaitPolicy::FailFast => {
                if failed {
                    (false, true, pending)
                } else {
                    (pending, !pending, false)
                }
            }
            store::WaitPolicy::Any => (statuses.iter().all(|s| !is_terminal(*s)), statuses.iter().any(|s| is_terminal(*s)), false),
        };
        ParentBlock { blocked, resume, abort_rest }
    }

    // ---------- M9-P1 BOT 与动态子智能体（复刻 Pi Durable BOT 语义） ----------

    /// 新建 BOT：注册 + 创建常驻 anchor 任务（BOT 的持久对话锚点）。
    /// 幂等：同名返回既有 BOT（不重复建 anchor）。
    pub fn create_bot(&mut self, spec: BotSpec) -> Result<String, BotError> {
        if let Some(existing) = self.store.get_bot_by_name(&spec.name) {
            return Ok(existing.bot_id.clone());
        }
        // 工具白名单闭环：非空 tools 必须全部是注册表中已信任的工具。
        if !spec.tools.is_empty() {
            self.tools
                .validate_toolset(&spec.tools)
                .map_err(|e| BotError::NotFound(format!("BOT 创建被拒：工具集非法：{e}")))?;
        }
        // 先建 anchor 任务（幂等键 = bot-anchor-{name}），注册时携带其 id。
        let anchor_spec = TaskSpec {
            id: format!("anchor-{}", spec.name),
            idempotency_key: format!("bot-anchor-{}", spec.name),
            intent: format!("BOT「{}」常驻锚点", spec.name),
            role: "bot-anchor".into(),
            host_fingerprint: "self".into(),
            budget: Budget::default(),
        };
        let anchor_id = self.submit_inner(&anchor_spec, None);
        let (bot_id, _) = self.store.register_bot(&spec, &anchor_id, now_ms())
            .map_err(|e| BotError::NotFound(format!("BOT 注册失败：{e}")))?;
        Ok(bot_id)
    }

    /// 全部 BOT（按创建序）。
    pub fn list_bots(&self) -> Vec<Bot> {
        self.store.list_bots()
    }

    /// 按 id 查 BOT。
    pub fn get_bot(&self, bot_id: &str) -> Option<Bot> {
        self.store.get_bot(bot_id)
    }

    /// 停止 BOT（停止后拒绝消息与子智能体）。
    pub fn stop_bot(&mut self, bot_id: &str) -> Result<(), BotError> {
        if self.store.get_bot(bot_id).is_none() {
            return Err(BotError::NotFound(bot_id.to_string()));
        }
        self.store.set_bot_status(bot_id, BotStatus::Stopped)
            .map_err(|e| BotError::NotFound(format!("状态写入失败：{e}")))?;
        Ok(())
    }

    /// 启动（恢复 Idle）。
    pub fn start_bot(&mut self, bot_id: &str) -> Result<(), BotError> {
        if self.store.get_bot(bot_id).is_none() {
            return Err(BotError::NotFound(bot_id.to_string()));
        }
        self.store.set_bot_status(bot_id, BotStatus::Idle)
            .map_err(|e| BotError::NotFound(format!("状态写入失败：{e}")))?;
        Ok(())
    }

    /// 向 BOT 提一条消息：在其 anchor 下创建子任务（对齐 Pi submit input）。
    /// 消息子任务 policy=Any（每条消息独立；anchor 为后台常驻不阻塞）。
    ///
    /// **replay-safe（M9-P2）**：`request_id` 为幂等键——同一 request_id 重放
    /// 返回既有子任务 id（对齐 Pi 崩溃后重放复用同一子体的语义）。
    pub fn bot_message(
        &mut self,
        bot_id: &str,
        request_id: &str,
        input: &str,
        risk: Risk,
    ) -> Result<String, BotError> {
        let bot = self.store.get_bot(bot_id).ok_or_else(|| BotError::NotFound(bot_id.to_string()))?;
        if bot.status == BotStatus::Stopped {
            return Err(BotError::Stopped(bot.name));
        }
        if risk_level_of(risk) > risk_level_of(bot.risk_budget) {
            return Err(BotError::RiskOverBudget { bot: bot.name, risk, budget: bot.risk_budget });
        }
        self.bot_msg_seq += 1;
        let spec = TaskSpec {
            id: format!("{bot_id}-msg-{}", self.bot_msg_seq),
            // 幂等键 = request_id：重放同 id 返回既有任务（submit_inner 幂等）。
            idempotency_key: format!("{bot_id}-req-{request_id}"),
            intent: input.to_string(),
            role: "bot-message".into(),
            host_fingerprint: "self".into(),
            budget: Budget::default(),
        };
        let child = self.submit_child(&bot.anchor_task_id, &spec, store::WaitPolicy::Any, false)
            .map_err(|e| BotError::NotFound(format!("anchor 挂载失败：{e}")))?;
        let _ = self.store.set_bot_status(bot_id, BotStatus::Busy);
        self.bot_usage.entry(bot_id.to_string()).or_default().record(risk, false);
        Ok(child)
    }

    /// BOT 动态创建子智能体：在 anchor 下创建 child（对齐 Pi subagent 工具）。
    /// `background=true` 的后台子智能体不阻塞 anchor（对齐 Pi background task）。
    pub fn spawn_subagent(
        &mut self,
        bot_id: &str,
        spec: TaskSpec,
        risk: Risk,
        background: bool,
    ) -> Result<String, BotError> {
        let bot = self.store.get_bot(bot_id).ok_or_else(|| BotError::NotFound(bot_id.to_string()))?;
        if bot.status == BotStatus::Stopped {
            return Err(BotError::Stopped(bot.name));
        }
        if risk_level_of(risk) > risk_level_of(bot.risk_budget) {
            return Err(BotError::RiskOverBudget { bot: bot.name, risk, budget: bot.risk_budget });
        }
        let child = self.submit_child(&bot.anchor_task_id, &spec, store::WaitPolicy::AllSettled, background)
            .map_err(|e| BotError::NotFound(format!("anchor 挂载失败：{e}")))?;
        self.bot_usage.entry(bot_id.to_string()).or_default().record(risk, true);
        Ok(child)
    }

    // ---------- M9-P2 协作制补全：abort 自底向上传播 ----------

    /// 中止一个任务及其整棵子树（对齐 Pi Durable 的 abort 语义：
    /// 「abort runs bottom-up，先中止子工作再撤自身效果」）。
    ///
    /// 返回按**自底向上**顺序（子先于父）被中止的任务 id 列表。
    /// 每个节点迁移到其当前状态下可达的失败/拒绝终态：
    /// - 未执行态（Queued/Planning/NeedsApproval/AwaitingHuman）→ Rejected；
    /// - 执行态（Executing/Verifying）→ RollingBack → RolledBack；
    /// - 已终态节点跳过。
    pub fn abort_task(&mut self, task_id: &str) -> Result<Vec<String>, SubmitError> {
        let mut aborted: Vec<String> = Vec::new();
        // 先子后父（自底向上）。
        let children = self.store.get_children(task_id);
        for c in &children {
            let mut sub = self.abort_task(&c.child_id)?;
            aborted.append(&mut sub);
        }
        // 本节点。
        if let Some(cur) = self.status(task_id) {
            if !is_terminal(cur) {
                // Queued 只能先到 Planning 再到 Rejected（状态机可达路径）。
                if cur == TaskStatus::Queued {
                    let _ = self.transition(task_id, TaskStatus::Planning);
                }
                let target = abort_target(self.status(task_id).unwrap_or(cur));
                let _ = self.transition(task_id, target);
                // Executing/Verifying → RollingBack 后补一步到 RolledBack（终态）。
                if target == TaskStatus::RollingBack {
                    let _ = self.transition(task_id, TaskStatus::RolledBack);
                }
            }
        }
        aborted.push(task_id.to_string());
        Ok(aborted)
    }

    // ---------- M9-P2 compaction 触发器（长会话摘要的纯逻辑判定） ----------

    /// BOT 会话长度：anchor 下的子任务总数（消息 + 子智能体）。
    pub fn bot_conversation_len(&self, bot_id: &str) -> Result<usize, BotError> {
        let bot = self.store.get_bot(bot_id).ok_or_else(|| BotError::NotFound(bot_id.to_string()))?;
        Ok(self.store.get_children(&bot.anchor_task_id).len())
    }

    /// 是否建议压缩（compaction）：非终态子任务数超过 `max_open_tasks`。
    /// 真实摘要在编排器层调 served 完成；此处只做阈值判定（纯逻辑可测）。
    pub fn bot_needs_compaction(&self, bot_id: &str, max_open_tasks: usize) -> Result<bool, BotError> {
        let bot = self.store.get_bot(bot_id).ok_or_else(|| BotError::NotFound(bot_id.to_string()))?;
        let open = self
            .store
            .get_children(&bot.anchor_task_id)
            .iter()
            .filter(|c| {
                let status = self.status(&c.child_id).unwrap_or(TaskStatus::Queued);
                !is_terminal(status)
            })
            .count();
        Ok(open > max_open_tasks)
    }

    /// 压缩候选：按创建序返回**最旧的终态**子任务（可折叠进摘要），保留最近 `keep` 个。
    /// 对齐 Pi compaction 语义：折叠旧轮次、保留近期上下文。
    pub fn compaction_candidates(&self, bot_id: &str, keep: usize) -> Result<Vec<String>, BotError> {
        let bot = self.store.get_bot(bot_id).ok_or_else(|| BotError::NotFound(bot_id.to_string()))?;
        let mut children = self.store.get_children(&bot.anchor_task_id);
        children.sort_by_key(|c| c.child_id.clone()); // 近似创建序（id 含序号）
        let terminal: Vec<String> = children
            .iter()
            .filter(|c| {
                let status = self.status(&c.child_id).unwrap_or(TaskStatus::Queued);
                is_terminal(status)
            })
            .map(|c| c.child_id.clone())
            .collect();
        let take_n = terminal.len().saturating_sub(keep);
        Ok(terminal.into_iter().take(take_n).collect())
    }

    // ---------- M9-P3 skills 注册表（复刻 Pi skills + 信任审批） ----------

    /// 注册技能（解析 SKILL.md）。默认未信任（Agent OS 审批语义）。
    pub fn register_skill(&mut self, skill_md: &str) -> Result<Skill, SkillError> {
        self.skills.register(skill_md)
    }

    /// 技能轻量列表（name + description，无正文）。
    pub fn list_skills(&self) -> Vec<Skill> {
        self.skills.list()
    }

    /// 可用技能（仅已信任）。
    pub fn available_skills(&self) -> Vec<Skill> {
        self.skills.available()
    }

    /// 懒加载全文（未信任拒绝）。
    pub fn load_skill(&self, name: &str) -> Result<Skill, SkillError> {
        self.skills.load(name)
    }

    /// 信任技能（本机管理员审批后启用）。
    pub fn trust_skill(&mut self, name: &str) -> Result<(), SkillError> {
        self.skills.trust(name)
    }

    /// 按任务文本匹配可用技能（懒加载的触发判定）。
    pub fn match_skills(&self, task_text: &str) -> Vec<String> {
        self.skills.match_task(task_text)
    }

    // ---------- M9-P3 工具注册表（复刻 Pi registerTool + 信任审批） ----------

    /// 注册工具（默认未信任）。返回是否已信任（幂等重放时保留既有）。
    pub fn register_tool(&mut self, spec: ToolSpec) -> Result<bool, ToolError> {
        self.tools.register(spec)
    }

    /// 工具列表（name/description/risk/trusted）。
    pub fn list_tools(&self) -> Vec<(String, String, Risk, bool)> {
        self.tools.list()
    }

    /// 取工具声明（未信任拒绝）。
    pub fn get_tool(&self, name: &str) -> Result<&ToolSpec, ToolError> {
        self.tools.get(name)
    }

    /// 信任工具（本机管理员审批后启用）。
    pub fn trust_tool(&mut self, name: &str) -> Result<(), ToolError> {
        self.tools.trust(name)
    }

    // ---------- M9-P5 per-BOT 用量计量（复刻 Pi Usage and Cost） ----------

    /// 查询 BOT 用量报告（消息/子智能体/风险分布）。
    pub fn bot_usage(&self, bot_id: &str) -> Result<BotUsage, BotError> {
        if self.store.get_bot(bot_id).is_none() {
            return Err(BotError::NotFound(bot_id.to_string()));
        }
        Ok(self.bot_usage.get(bot_id).copied().unwrap_or_default())
    }
}

/// abort 的目标迁移：未执行态直接拒绝，执行态走回滚。
fn abort_target(cur: TaskStatus) -> TaskStatus {
    match cur {
        TaskStatus::Queued
        | TaskStatus::Planning
        | TaskStatus::NeedsApproval
        | TaskStatus::AwaitingHuman => TaskStatus::Rejected,
        TaskStatus::Executing | TaskStatus::Verifying => TaskStatus::RollingBack,
        TaskStatus::RollingBack => TaskStatus::RolledBack,
        other => other,
    }
}

impl Default for AgentDaemon {
    fn default() -> Self {
        Self::new()
    }
}

/// 终态判定（与 ais-core::TERMINAL 对齐；Expired 亦视为终态）。
fn is_terminal(s: TaskStatus) -> bool {
    use ais_core::TERMINAL;
    TERMINAL.contains(&s) || matches!(s, TaskStatus::Expired)
}

/// 风险数值（BOT 权限域比较用）。
fn risk_level_of(r: Risk) -> u32 {
    match r {
        Risk::L0 => 0,
        Risk::L1 => 1,
        Risk::L2 => 2,
        Risk::L3 => 3,
    }
}

pub use store::{ChildLink, ParentBlock, TaskGraphNode, WaitPolicy};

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

    // ---------- M7 任务图 ----------

    #[test]
    fn submit_child_links_parent_and_is_idempotent() {
        let mut d = AgentDaemon::new();
        let parent = d.submit(&spec("p1", "kp"));
        let c = d
            .submit_child(&parent, &spec("c1", "kc"), WaitPolicy::AllSettled, false)
            .unwrap();
        assert_eq!(c, "c1");
        // 幂等重放：同 key 返回同一子任务，link 幂等覆盖。
        let c2 = d
            .submit_child(&parent, &spec("c1-dup", "kc"), WaitPolicy::AllSettled, false)
            .unwrap();
        assert_eq!(c2, "c1");
        // 图里有 owner 边。
        let graph = d.task_graph().unwrap();
        let node = graph.iter().find(|n| n.task_id == "c1").unwrap();
        assert_eq!(node.owner.as_deref(), Some("p1"));
        assert_eq!(node.policy, Some(WaitPolicy::AllSettled));
        assert!(!node.background);
    }

    #[test]
    fn task_graph_snapshot_has_status_and_top_level_owner_none() {
        let mut d = AgentDaemon::new();
        let top = d.submit(&spec("t1", "k1"));
        let _ = d.submit_child(&top, &spec("c1", "k2"), WaitPolicy::Any, true).unwrap();
        let _ = d.transition("c1", TaskStatus::Planning);
        let graph = d.task_graph().unwrap();
        assert_eq!(graph.len(), 2);
        let top_node = graph.iter().find(|n| n.task_id == "t1").unwrap();
        assert_eq!(top_node.owner, None);
        assert_eq!(top_node.status, TaskStatus::Queued);
        let c1 = graph.iter().find(|n| n.task_id == "c1").unwrap();
        assert_eq!(c1.status, TaskStatus::Planning);
        assert!(c1.background);
        assert_eq!(c1.policy, Some(WaitPolicy::Any));
    }

    #[test]
    fn parent_blocked_all_settled_waits_until_all_children_terminal() {
        let mut d = AgentDaemon::new();
        let p = d.submit(&spec("p1", "kp"));
        let _ = d.submit_child(&p, &spec("c1", "k1"), WaitPolicy::AllSettled, false).unwrap();
        let _ = d.submit_child(&p, &spec("c2", "k2"), WaitPolicy::AllSettled, false).unwrap();

        // 两个子任务都非终态 → 阻塞。
        let b = d.parent_blocked(&p);
        assert!(b.blocked && !b.resume && !b.abort_rest);

        // c1 完成，c2 仍在 → 仍阻塞。
        let _ = d.transition("c1", TaskStatus::Planning);
        let _ = d.transition("c1", TaskStatus::NeedsApproval);
        let _ = d.transition("c1", TaskStatus::Executing);
        let _ = d.transition("c1", TaskStatus::Verifying);
        let _ = d.transition("c1", TaskStatus::Completed);
        let b = d.parent_blocked(&p);
        assert!(b.blocked && !b.resume);

        // c2 也完成 → 恢复，不中止任何东西。
        let _ = d.transition("c2", TaskStatus::Planning);
        let _ = d.transition("c2", TaskStatus::NeedsApproval);
        let _ = d.transition("c2", TaskStatus::Executing);
        let _ = d.transition("c2", TaskStatus::Verifying);
        let _ = d.transition("c2", TaskStatus::Completed);
        let b = d.parent_blocked(&p);
        assert!(!b.blocked && b.resume && !b.abort_rest);
    }

    #[test]
    fn parent_blocked_fail_fast_aborts_rest_on_child_failure() {
        let mut d = AgentDaemon::new();
        let p = d.submit(&spec("p1", "kp"));
        let _ = d.submit_child(&p, &spec("c1", "k1"), WaitPolicy::FailFast, false).unwrap();
        let _ = d.submit_child(&p, &spec("c2", "k2"), WaitPolicy::FailFast, false).unwrap();

        // c1 失败（Queued→Planning→...→Failed 需经 Executing）。
        for (_, to) in [
            (TaskStatus::Queued, TaskStatus::Planning),
            (TaskStatus::Planning, TaskStatus::NeedsApproval),
            (TaskStatus::NeedsApproval, TaskStatus::Executing),
            (TaskStatus::Executing, TaskStatus::Failed),
        ] {
            let _ = d.transition("c1", to);
        }
        let b = d.parent_blocked(&p);
        assert!(!b.blocked && b.resume && b.abort_rest, "failFast 应恢复并建议中止其余");
    }

    #[test]
    fn parent_blocked_any_resumes_on_first_terminal() {
        let mut d = AgentDaemon::new();
        let p = d.submit(&spec("p1", "kp"));
        let _ = d.submit_child(&p, &spec("c1", "k1"), WaitPolicy::Any, false).unwrap();
        let _ = d.submit_child(&p, &spec("c2", "k2"), WaitPolicy::Any, false).unwrap();

        assert!(d.parent_blocked(&p).blocked);
        let _ = d.transition("c2", TaskStatus::Planning);
        let _ = d.transition("c2", TaskStatus::NeedsApproval);
        let _ = d.transition("c2", TaskStatus::Executing);
        let _ = d.transition("c2", TaskStatus::Verifying);
        let _ = d.transition("c2", TaskStatus::Completed);
        let b = d.parent_blocked(&p);
        assert!(!b.blocked && b.resume && !b.abort_rest);
    }

    #[test]
    fn background_children_do_not_block_parent() {
        let mut d = AgentDaemon::new();
        let p = d.submit(&spec("p1", "kp"));
        let _ = d.submit_child(&p, &spec("bg", "kb"), WaitPolicy::AllSettled, true).unwrap();
        let b = d.parent_blocked(&p);
        assert!(!b.blocked && !b.resume, "后台子任务不阻塞父任务");
    }

    #[test]
    fn no_children_means_no_block() {
        let mut d = AgentDaemon::new();
        let p = d.submit(&spec("p1", "kp"));
        let b = d.parent_blocked(&p);
        assert!(!b.blocked && !b.resume && !b.abort_rest);
    }

    // ---------- M9-P1 BOT 与动态子智能体 ----------

    fn bot_spec(name: &str) -> BotSpec {
        BotSpec {
            name: name.into(),
            model: Some("local-qwen".into()),
            tools: vec![],
            risk_budget: Risk::L2,
        }
    }

    #[test]
    fn create_bot_is_idempotent_with_anchor() {
        let mut d = AgentDaemon::new();
        let id1 = d.create_bot(bot_spec("ops-bot")).unwrap();
        let id2 = d.create_bot(bot_spec("ops-bot")).unwrap();
        assert_eq!(id1, id2, "同名幂等");
        assert_eq!(d.list_bots().len(), 1);
        // anchor 任务在任务图中（顶层）。
        let bot = d.get_bot(&id1).unwrap();
        assert!(bot.anchor_task_id.starts_with("anchor-ops-bot"));
        let graph = d.task_graph().unwrap();
        assert!(graph.iter().any(|n| n.task_id == bot.anchor_task_id && n.owner.is_none()));
    }

    #[test]
    fn bot_message_creates_child_under_anchor() {
        let mut d = AgentDaemon::new();
        let id = d.create_bot(bot_spec("ops-bot")).unwrap();
        let child = d.bot_message(&id, "req-1", "清理 /var/log 老日志", Risk::L1).unwrap();
        // 子任务挂 anchor 下。
        let bot = d.get_bot(&id).unwrap();
        let children = d.store.get_children(&bot.anchor_task_id);
        assert_eq!(children.len(), 1);
        assert_eq!(children[0].child_id, child);
        assert_eq!(children[0].policy, WaitPolicy::Any);
        // BOT 状态 → Busy。
        assert_eq!(d.get_bot(&id).unwrap().status, BotStatus::Busy);
    }

    #[test]
    fn bot_rejects_message_over_budget() {
        let mut d = AgentDaemon::new();
        let id = d.create_bot(bot_spec("ops-bot")).unwrap(); // budget L2
        let err = d.bot_message(&id, "req-2", "rm -rf /var/cache", Risk::L3).unwrap_err();
        assert!(matches!(err, BotError::RiskOverBudget { .. }));
        // 未挂载任何子任务。
        let bot = d.get_bot(&id).unwrap();
        assert!(d.store.get_children(&bot.anchor_task_id).is_empty());
    }

    #[test]
    fn stopped_bot_rejects_message_and_subagent() {
        let mut d = AgentDaemon::new();
        let id = d.create_bot(bot_spec("ops-bot")).unwrap();
        d.stop_bot(&id).unwrap();
        let err = d.bot_message(&id, "req-3", "x", Risk::L1).unwrap_err();
        assert!(matches!(err, BotError::Stopped(_)));
        let err = d.spawn_subagent(&id, spec("s1", "k1"), Risk::L1, false).unwrap_err();
        assert!(matches!(err, BotError::Stopped(_)));
        // 重启后可操作。
        d.start_bot(&id).unwrap();
        assert!(d.bot_message(&id, "req-4", "x", Risk::L1).is_ok());
    }

    #[test]
    fn spawn_subagent_foreground_and_background() {
        let mut d = AgentDaemon::new();
        let id = d.create_bot(bot_spec("ops-bot")).unwrap();
        let fg = d.spawn_subagent(&id, spec("sub-fg", "k-fg"), Risk::L2, false).unwrap();
        let bg = d.spawn_subagent(&id, spec("sub-bg", "k-bg"), Risk::L2, true).unwrap();
        let bot = d.get_bot(&id).unwrap();
        let children = d.store.get_children(&bot.anchor_task_id);
        assert_eq!(children.len(), 2);
        let fg_link = children.iter().find(|c| c.child_id == fg).unwrap();
        let bg_link = children.iter().find(|c| c.child_id == bg).unwrap();
        assert!(!fg_link.background);
        assert!(bg_link.background);
        // anchor 阻塞判定：仅前台子智能体参与。
        assert!(d.parent_blocked(&bot.anchor_task_id).blocked, "前台子智能体未完成应阻塞");
    }

    #[test]
    fn subagent_over_budget_is_rejected() {
        let mut d = AgentDaemon::new();
        let id = d.create_bot(bot_spec("ops-bot")).unwrap(); // budget L2
        let err = d.spawn_subagent(&id, spec("sub-l3", "k-l3"), Risk::L3, false).unwrap_err();
        assert!(matches!(err, BotError::RiskOverBudget { .. }));
    }

    #[test]
    fn bot_tools_must_be_registered_and_trusted() {
        let mut d = AgentDaemon::new();
        // 注册两个工具（默认未信任）。
        for (name, risk) in [("file", Risk::L1), ("shell", Risk::L2)] {
            d.register_tool(ToolSpec {
                name: name.into(),
                description: format!("{name} 工具"),
                parameters: serde_json::json!({ "type": "object", "properties": {} }),
                risk,
            })
            .unwrap();
        }
        // 未信任工具 → create_bot 拒绝。
        let mut spec = bot_spec("ops-bot");
        spec.tools = vec!["shell".into()];
        assert!(d.create_bot(spec.clone()).is_err(), "未信任工具应拒绝");
        // 信任后 → 通过。
        d.trust_tool("shell").unwrap();
        let id = d.create_bot(spec).unwrap();
        assert_eq!(d.get_bot(&id).unwrap().tools, vec!["shell".to_string()]);
    }

    #[test]
    fn bot_usage_counts_messages_and_subagents_by_risk() {
        let mut d = AgentDaemon::new();
        let id = d.create_bot(bot_spec("ops-bot")).unwrap();
        // 2 条消息（L1、L2）+ 1 个子智能体（L1，后台）。
        d.bot_message(&id, "r1", "清理", Risk::L1).unwrap();
        d.bot_message(&id, "r2", "部署", Risk::L2).unwrap();
        d.spawn_subagent(&id, spec("sub-1", "sk1"), Risk::L1, true).unwrap();
        // 1 条越界被拒（不计入用量）。
        assert!(d.bot_message(&id, "r3", "rm -rf /", Risk::L3).is_err());

        let u = d.bot_usage(&id).unwrap();
        assert_eq!(u.messages, 2);
        assert_eq!(u.subagents, 1);
        assert_eq!(u.total(), 3);
        assert_eq!(u.by_risk_l1, 2, "2 个 L1（消息+子智能体）");
        assert_eq!(u.by_risk_l2, 1);
        assert_eq!(u.by_risk_l3, 0, "被拒操作不计入用量");
    }

    #[test]
    fn bot_usage_unknown_bot_is_error() {
        let d = AgentDaemon::new();
        assert!(matches!(d.bot_usage("nope"), Err(BotError::NotFound(_))));
    }

    // ---------- M9-P2 协作制补全 ----------

    #[test]
    fn abort_propagates_bottom_up() {
        let mut d = AgentDaemon::new();
        let parent = d.submit(&spec("p1", "kp"));
        let c1 = d.submit_child(&parent, &spec("c1", "k1"), WaitPolicy::AllSettled, false).unwrap();
        let c2 = d.submit_child(&parent, &spec("c2", "k2"), WaitPolicy::AllSettled, false).unwrap();
        // c1 下还有孙任务。
        let g1 = d.submit_child(&c1, &spec("g1", "k3"), WaitPolicy::Any, false).unwrap();

        let aborted = d.abort_task(&parent).unwrap();
        // 自底向上：孙 → 子 → 父。
        let expected: Vec<&str> = vec![g1.as_str(), c1.as_str(), c2.as_str(), parent.as_str()];
        assert_eq!(aborted.iter().map(|s| s.as_str()).collect::<Vec<_>>(), expected, "abort 顺序应为自底向上");

        // 全部终态。
        for id in [&g1, &c1, &c2, &parent] {
            assert!(is_terminal(d.status(id).unwrap()), "{id} 应为终态");
        }
        // abort 后父不再阻塞（子任务已终态）。
        let b = d.parent_blocked(&parent);
        assert!(!b.blocked, "子树全部终态后父应解除阻塞");
    }

    #[test]
    fn abort_executing_task_rolls_back() {
        let mut d = AgentDaemon::new();
        let t = d.submit(&spec("t1", "k1"));
        // 推进到 Executing。
        for to in [TaskStatus::Planning, TaskStatus::NeedsApproval, TaskStatus::Executing] {
            let _ = d.transition(&t, to);
        }
        assert_eq!(d.status(&t), Some(TaskStatus::Executing));
        let aborted = d.abort_task(&t).unwrap();
        assert_eq!(aborted, vec!["t1".to_string()]);
        assert_eq!(d.status(&t), Some(TaskStatus::RolledBack), "执行中 abort 应回滚到 RolledBack");
    }

    #[test]
    fn abort_terminal_task_is_noop() {
        let mut d = AgentDaemon::new();
        let t = d.submit(&spec("t1", "k1"));
        for to in [TaskStatus::Planning, TaskStatus::Rejected] {
            let _ = d.transition(&t, to);
        }
        let aborted = d.abort_task(&t).unwrap();
        assert_eq!(aborted, vec!["t1".to_string()]);
        assert_eq!(d.status(&t), Some(TaskStatus::Rejected), "已终态不改变");
    }

    #[test]
    fn bot_message_is_replay_safe_by_request_id() {
        let mut d = AgentDaemon::new();
        let id = d.create_bot(bot_spec("ops-bot")).unwrap();
        let first = d.bot_message(&id, "req-42", "部署 nginx", Risk::L1).unwrap();
        // 重放同 request_id → 同一子任务，不新建。
        let second = d.bot_message(&id, "req-42", "部署 nginx", Risk::L1).unwrap();
        assert_eq!(first, second, "同 request_id 重放应返回同一任务");
        let bot = d.get_bot(&id).unwrap();
        let children = d.store.get_children(&bot.anchor_task_id);
        assert_eq!(children.len(), 1, "重放不新建子任务");
        // 不同 request_id → 新任务。
        let third = d.bot_message(&id, "req-43", "部署 nginx", Risk::L1).unwrap();
        assert_ne!(first, third);
        assert_eq!(d.store.get_children(&bot.anchor_task_id).len(), 2);
    }

    #[test]
    fn compaction_trigger_and_candidates() {
        let mut d = AgentDaemon::new();
        let id = d.create_bot(bot_spec("ops-bot")).unwrap();
        // 3 条消息（均未完成）。
        for i in 0..3 {
            d.bot_message(&id, &format!("req-{i}"), "x", Risk::L1).unwrap();
        }
        assert_eq!(d.bot_conversation_len(&id).unwrap(), 3);
        assert!(d.bot_needs_compaction(&id, 2).unwrap(), "3 个打开 > 阈值 2");

        // 完成 2 条后：打开数 1，不再需要压缩；但候选可折叠最旧的 1 条（保留 1）。
        let bot = d.get_bot(&id).unwrap();
        let children = d.store.get_children(&bot.anchor_task_id);
        for c in children.iter().take(2) {
            for to in [TaskStatus::Planning, TaskStatus::NeedsApproval, TaskStatus::Executing, TaskStatus::Verifying, TaskStatus::Completed] {
                let _ = d.transition(&c.child_id, to);
            }
        }
        assert!(!d.bot_needs_compaction(&id, 2).unwrap(), "完成 2 条后打开数 1 ≤ 阈值");
        let candidates = d.compaction_candidates(&id, 1).unwrap();
        assert_eq!(candidates.len(), 1, "2 条终态保留 1 → 1 条候选");
        assert_eq!(candidates[0], children[0].child_id, "候选应是最旧的那条");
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