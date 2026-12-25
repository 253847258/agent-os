// ais-agentd 持久化背板抽象（M2：SQLite WAL + 检查点，对齐 docs/CHECKPOINT-DESIGN.md）。
//
// 原则：M1 内存语义一行不改，持久层作为可插拔背板叠加；不动 core、不动其他服务。
// - MemoryStore：默认，行为与 M1 逐字节一致。
// - SqliteStore：SQLite WAL，提供 F1（kill 后最近检查点恢复）、
//   F3（审批等待中关宿主恢复仍 needs_approval + TTL 继续）、F10（磁盘满写失败不宣称完成）。
//
// 「返回成功 = 已提交」：transition/submit 返回 Ok 与 WAL COMMIT 同一边界，
// 不存在「返回成功却未落盘」；返回 Err 则状态未推进。

use ais_core::{Risk, TaskStatus};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

use crate::bot::{Bot, BotRegistry, BotSpec, BotStatus};

/// 子任务等待策略（借鉴 Pi Durable 的 `waiting` 语义：allSettled / failFast / any）。
///
/// 记录在父→子 owner 边上，由 [`AgentDaemon::parent_blocked`] 判定「父任务是否
/// 被未完成子任务阻塞、是否应恢复、是否应中止其余子任务」。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WaitPolicy {
    /// 所有子任务终态后才放行父任务。
    AllSettled,
    /// 任一子任务失败/拒绝/回滚即放行父任务，并建议中止其余子任务。
    FailFast,
    /// 任一子任务终态即放行父任务。
    Any,
}

impl WaitPolicy {
    /// 稳定字符串标签（RPC/存储用，与 event.schema 风格一致）。
    pub fn as_str(&self) -> &'static str {
        match self {
            WaitPolicy::AllSettled => "allSettled",
            WaitPolicy::FailFast => "failFast",
            WaitPolicy::Any => "any",
        }
    }

    /// 从稳定标签还原（未知标签返回 None，向前兼容）。
    /// 命名 `parse` 以避免与 `std::str::FromStr::from_str` 混淆。
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "allSettled" => Some(WaitPolicy::AllSettled),
            "failFast" => Some(WaitPolicy::FailFast),
            "any" => Some(WaitPolicy::Any),
            _ => None,
        }
    }
}

/// 父→子 owner 边（一个子任务如何挂在其父任务下）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildLink {
    /// 子任务 id。
    pub child_id: String,
    /// 父任务 id（owner）。
    pub parent_id: String,
    /// 父任务的等待策略。
    pub policy: WaitPolicy,
    /// 后台子任务：父任务 abort/空闲等待不影响它（借鉴 Pi background task）。
    pub background: bool,
}

/// 任务图节点（借鉴 Pi Durable `watchTaskGraph` 的节点语义）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskGraphNode {
    pub task_id: String,
    pub status: TaskStatus,
    /// owner 父任务 id；None = 顶层任务（由对话/提交者直接拥有）。
    pub owner: Option<String>,
    /// 作为子任务时其父的等待策略；None = 顶层任务。
    pub policy: Option<WaitPolicy>,
    pub background: bool,
}

/// 父任务阻塞判定结果（由 [`AgentDaemon::parent_blocked`] 返回）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParentBlock {
    /// 父任务是否被未终态子任务阻塞（true = 仍应等待）。
    pub blocked: bool,
    /// 是否应恢复父任务（策略已满足）。
    pub resume: bool,
    /// 是否应中止其余仍在运行的子任务（failFast 触发）。
    pub abort_rest: bool,
}

/// 持久化背板抽象：M1 内存实现与 M2 SQLite 实现共同实现。
/// 方法按「一状态变更一事务」设计；返回 Result 以接 F10 写失败。
///
/// `Send + Sync`：背板须可跨线程共享（RPC 服务端用 `Arc<Mutex<AgentDaemon>>` 多线程处理连接）。
pub trait TaskStore: Send + Sync {
    /// 启动恢复：从持久介质重建内存状态（SqliteStore 读库；MemoryStore 无操作）。
    fn load(&mut self) -> Result<(), StoreError>;

    /// submit 原子：插入任务（+ 幂等键 + 可选 gated），返回去重命中的已有 task_id
    /// （Some = 幂等命中，零新建）。
    fn insert_task(&mut self, task_id: &str, idempotency_key: &str, risk: Option<Risk>) -> Result<Option<String>, StoreError>;

    /// transition 乐观锁：`from` 匹配才更新到 `to`，返回受影响行为判定结果。
    fn update_status(&mut self, task_id: &str, from: TaskStatus, to: TaskStatus) -> Result<StatusUpdateOutcome, StoreError>;

    /// approve：记录审批通过 + 审批时刻 + TTL 截止 wall-clock。
    fn set_approved(&mut self, task_id: &str, approver: Option<&str>, now_ms: u64, ttl_ms: u64) -> Result<(), StoreError>;

    fn get_status(&self, task_id: &str) -> Option<TaskStatus>;

    fn is_gated(&self, task_id: &str) -> bool;

    /// 审批通过后的 TTL 截止 wall-clock；None = 未批或已过期。
    fn approved_until(&self, task_id: &str) -> Option<u64>;

    /// 记录父→子 owner 边（M7 任务图）。同一 child 重复 link 为幂等覆盖（崩溃重放安全）。
    fn link_child(
        &mut self,
        parent_id: &str,
        child_id: &str,
        policy: WaitPolicy,
        background: bool,
    ) -> Result<(), StoreError>;

    /// 某父任务的全部直接子任务边（按 link 顺序）。
    fn get_children(&self, parent_id: &str) -> Vec<ChildLink>;

    /// 某子任务的 owner 边；None = 顶层任务。
    fn get_parent(&self, child_id: &str) -> Option<ChildLink>;

    /// 全任务图快照：所有任务节点（含状态与 owner），供任务面板/编排器渲染。
    fn task_graph(&self) -> Result<Vec<TaskGraphNode>, StoreError>;

    /// 注册 BOT（M9-P1.5 持久化）。幂等：同 name 返回既有 bot_id。
    fn register_bot(
        &mut self,
        spec: &BotSpec,
        anchor_task_id: &str,
        now_ms: u64,
    ) -> Result<(String, Bot), StoreError>;

    /// 全部 BOT（按创建序）。
    fn list_bots(&self) -> Vec<Bot>;

    /// 按 bot_id 查 BOT。
    fn get_bot(&self, bot_id: &str) -> Option<Bot>;

    /// 按 name 查 BOT（幂等键）。
    fn get_bot_by_name(&self, name: &str) -> Option<Bot>;

    /// 置 BOT 状态。
    fn set_bot_status(&mut self, bot_id: &str, status: BotStatus) -> Result<(), StoreError>;
}

/// `update_status` 的结果（乐观并发 + 审批守卫的合并判定）。
#[derive(Debug, PartialEq, Eq)]
pub enum StatusUpdateOutcome {
    /// 迁移成功并落盘。
    Applied,
    /// 乐观锁失配：from 与实际不符。
    Stale { current: TaskStatus },
}

/// 存储层错误（接 F10 磁盘满 / F11 只读根 / 库损坏）。
#[derive(Debug, PartialEq, Eq)]
pub enum StoreError {
    Io(String),
    Corrupt(String),
    Schema(String),
}

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            StoreError::Io(s) => write!(f, "存储 I/O 错误：{s}"),
            StoreError::Corrupt(s) => write!(f, "存储损坏：{s}"),
            StoreError::Schema(s) => write!(f, "存储 schema 错误：{s}"),
        }
    }
}

impl std::error::Error for StoreError {}

/// 内存背板：行为与 M1 逐字节一致（默认）。
///
/// 同时保留与 `AgentDaemon` 原先完全相同的四张逻辑表与幂等语义，
/// 作为 SqliteStore 的对照基准与测试黄金准则。
#[derive(Default)]
pub struct MemoryStore {
    tasks: HashMap<String, TaskStatus>,
    idempotency: HashMap<String, String>,
    gated: HashMap<String, Risk>,
    approvals: HashMap<String, bool>,
    /// M7 任务图：child_id → owner 边（parent/policy/background）。
    links: HashMap<String, ChildLink>,
    /// M9-P1.5：BOT 注册表（委托给逻辑层 BotRegistry）。
    bots: BotRegistry,
}

impl MemoryStore {
    pub fn new() -> Self {
        Self::default()
    }

    /// 命中即返回已有 task_id（零新建）。
    pub fn idempotent_id(&self, key: &str) -> Option<&str> {
        self.idempotency.get(key).map(|s| s.as_str())
    }

    /// 便捷：任务是否存在（供测试对照用）。
    #[cfg(test)]
    pub(crate) fn contains_task(&self, task_id: &str) -> bool {
        self.tasks.contains_key(task_id)
    }
}

impl TaskStore for MemoryStore {
    fn load(&mut self) -> Result<(), StoreError> {
        Ok(())
    }

    fn insert_task(
        &mut self,
        task_id: &str,
        idempotency_key: &str,
        risk: Option<Risk>,
    ) -> Result<Option<String>, StoreError> {
        if let Some(existing) = self.idempotency.get(idempotency_key) {
            return Ok(Some(existing.clone()));
        }
        self.tasks.insert(task_id.to_string(), TaskStatus::Queued);
        self.idempotency.insert(idempotency_key.to_string(), task_id.to_string());
        if let Some(r) = risk {
            if matches!(r, Risk::L2 | Risk::L3) {
                self.gated.insert(task_id.to_string(), r);
            }
        }
        Ok(None)
    }

    fn update_status(
        &mut self,
        task_id: &str,
        from: TaskStatus,
        to: TaskStatus,
    ) -> Result<StatusUpdateOutcome, StoreError> {
        let cur = self.tasks.get(task_id).copied().unwrap_or(TaskStatus::Queued);
        if cur != from {
            return Ok(StatusUpdateOutcome::Stale { current: cur });
        }
        self.tasks.insert(task_id.to_string(), to);
        Ok(StatusUpdateOutcome::Applied)
    }

    fn set_approved(
        &mut self,
        task_id: &str,
        _approver: Option<&str>,
        _now_ms: u64,
        _ttl_ms: u64,
    ) -> Result<(), StoreError> {
        self.approvals.insert(task_id.to_string(), true);
        Ok(())
    }

    fn get_status(&self, task_id: &str) -> Option<TaskStatus> {
        self.tasks.get(task_id).copied()
    }

    fn is_gated(&self, task_id: &str) -> bool {
        self.gated.contains_key(task_id)
    }

    fn approved_until(&self, task_id: &str) -> Option<u64> {
        // 内存版无 TTL：已批返回「无限大」以保持 is_approved 语义（bool 真值）。
        self.approvals.get(task_id).copied().filter(|&b| b).map(|_| u64::MAX)
    }

    fn link_child(
        &mut self,
        parent_id: &str,
        child_id: &str,
        policy: WaitPolicy,
        background: bool,
    ) -> Result<(), StoreError> {
        self.links.insert(
            child_id.to_string(),
            ChildLink {
                child_id: child_id.to_string(),
                parent_id: parent_id.to_string(),
                policy,
                background,
            },
        );
        Ok(())
    }

    fn get_children(&self, parent_id: &str) -> Vec<ChildLink> {
        let mut v: Vec<ChildLink> = self
            .links
            .values()
            .filter(|l| l.parent_id == parent_id)
            .cloned()
            .collect();
        v.sort_by(|a, b| a.child_id.cmp(&b.child_id));
        v
    }

    fn get_parent(&self, child_id: &str) -> Option<ChildLink> {
        self.links.get(child_id).cloned()
    }

    fn task_graph(&self) -> Result<Vec<TaskGraphNode>, StoreError> {
        let mut ids: Vec<String> = self.tasks.keys().cloned().collect();
        ids.sort();
        let nodes = ids
            .into_iter()
            .map(|task_id| {
                let link = self.links.get(&task_id);
                TaskGraphNode {
                    status: self.tasks.get(&task_id).copied().unwrap_or(TaskStatus::Queued),
                    owner: link.as_ref().map(|l| l.parent_id.clone()),
                    policy: link.as_ref().map(|l| l.policy),
                    background: link.as_ref().map(|l| l.background).unwrap_or(false),
                    task_id,
                }
            })
            .collect();
        Ok(nodes)
    }

    fn register_bot(
        &mut self,
        spec: &BotSpec,
        anchor_task_id: &str,
        now_ms: u64,
    ) -> Result<(String, Bot), StoreError> {
        Ok(self.bots.register(spec.clone(), anchor_task_id.to_string(), now_ms))
    }

    fn list_bots(&self) -> Vec<Bot> {
        self.bots.list().into_iter().cloned().collect()
    }

    fn get_bot(&self, bot_id: &str) -> Option<Bot> {
        self.bots.get(bot_id).cloned()
    }

    fn get_bot_by_name(&self, name: &str) -> Option<Bot> {
        self.bots.get_by_name(name).cloned()
    }

    fn set_bot_status(&mut self, bot_id: &str, status: BotStatus) -> Result<(), StoreError> {
        self.bots.set_status(bot_id, status);
        Ok(())
    }
}

/// SQLite WAL 背板：对齐 CHECKPOINT-DESIGN §3/§4 建表与事务语义。
///
/// 内部用 `Mutex<Connection>` 保证 `Send + Sync`：SQLite 单连接非线程安全，
/// 而 RPC 服务端用多线程处理连接（`Arc<Mutex<AgentDaemon>>`），故以互斥锁串行化写。
pub struct SqliteStore {
    conn: std::sync::Mutex<rusqlite::Connection>,
}

impl SqliteStore {
    /// 打开（或创建）指定路径的 SQLite 库，启用 WAL，建表，并执行启动恢复 load。
    pub fn open(path: &std::path::Path) -> Result<Self, StoreError> {
        let conn = rusqlite::Connection::open(path)
            .map_err(|e| StoreError::Io(format!("open {}: {e}", path.display())))?;
        let mut store = SqliteStore { conn: std::sync::Mutex::new(conn) };
        store
            .conn
            .lock()
            .map_err(|_| StoreError::Corrupt("连接锁中毒".into()))?
            .execute_batch(
                "PRAGMA journal_mode = WAL;
                 PRAGMA synchronous  = NORMAL;
                 PRAGMA foreign_keys = ON;
                 PRAGMA busy_timeout = 5000;",
            )
            .map_err(|e| StoreError::Schema(format!("pragma: {e}")))?;
        store.migrate()?;
        Ok(store)
    }

    fn migrate(&mut self) -> Result<(), StoreError> {
        self.conn
            .lock()
            .map_err(|_| StoreError::Corrupt("连接锁中毒".into()))?
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS tasks (
                    task_id          TEXT PRIMARY KEY,
                    task_status      TEXT NOT NULL,
                    idempotency_key  TEXT NOT NULL,
                    created_at_ms    INTEGER NOT NULL,
                    updated_at_ms    INTEGER NOT NULL
                 );
                 CREATE UNIQUE INDEX IF NOT EXISTS idx_tasks_idem ON tasks(idempotency_key);
                 CREATE TABLE IF NOT EXISTS gated (
                    task_id   TEXT PRIMARY KEY,
                    risk      TEXT NOT NULL,
                    FOREIGN KEY (task_id) REFERENCES tasks(task_id)
                 );
                 CREATE TABLE IF NOT EXISTS approvals (
                    task_id          TEXT PRIMARY KEY,
                    approved         INTEGER NOT NULL,
                    approved_at_ms   INTEGER NOT NULL,
                    expires_at_ms    INTEGER NOT NULL,
                    approver         TEXT,
                    FOREIGN KEY (task_id) REFERENCES tasks(task_id)
                 );
                 CREATE TABLE IF NOT EXISTS task_links (
                    child_id     TEXT PRIMARY KEY,
                    parent_id    TEXT NOT NULL,
                    policy       TEXT NOT NULL,
                    background   INTEGER NOT NULL,
                    FOREIGN KEY (child_id)  REFERENCES tasks(task_id),
                    FOREIGN KEY (parent_id) REFERENCES tasks(task_id)
                 );
                 CREATE INDEX IF NOT EXISTS idx_links_parent ON task_links(parent_id);
                 CREATE TABLE IF NOT EXISTS bots (
                    bot_id          TEXT PRIMARY KEY,
                    name            TEXT NOT NULL UNIQUE,
                    model           TEXT,
                    tools           TEXT NOT NULL,
                    risk_budget     TEXT NOT NULL,
                    status          TEXT NOT NULL,
                    anchor_task_id  TEXT NOT NULL,
                    created_at_ms   INTEGER NOT NULL
                 );",
            )
            .map_err(|e| StoreError::Schema(format!("migrate: {e}")))
    }
}

impl TaskStore for SqliteStore {
    fn load(&mut self) -> Result<(), StoreError> {
        // `load` 在 SqliteStore 里是「读回当前库状态」为主，但 agentd 的组装方式是
        // open 后直接用库查询（get_status / is_gated / approved_until 都实时查库），
        // 因此启动恢复由「首次查询自然读库」完成，无需预先全量灌入内存。
        // 这里仅做一次库健康校验（能 SELECT 即库可用、WAL 已重放已提交事务）。
        self.lock()?
            .query_row("SELECT COUNT(*) FROM tasks", [], |r| r.get::<_, i64>(0))
            .map_err(|e| StoreError::Io(format!("load: {e}")))?;
        Ok(())
    }

    fn insert_task(
        &mut self,
        task_id: &str,
        idempotency_key: &str,
        risk: Option<Risk>,
    ) -> Result<Option<String>, StoreError> {
        let now = now_ms();
        let mut conn = self.lock()?;
        let tx = conn
            .transaction()
            .map_err(|e| StoreError::Io(format!("begin: {e}")))?;

        // 幂等：先查 idempotency_key，命中即返回已有 task_id（零新建）。
        let hit: Option<String> = tx
            .query_row(
                "SELECT task_id FROM tasks WHERE idempotency_key = ?1",
                [idempotency_key],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| StoreError::Io(format!("idem check: {e}")))?;
        if let Some(existing) = hit {
            return Ok(Some(existing));
        }

        // 建任务（依赖 task_id 主键 + idempotency_key 唯一索引做去重）；
        // INSERT OR IGNORE 在极端并发/重放下也安全（唯一冲突即忽略，随后幂等查出）。
        tx.execute(
            "INSERT OR IGNORE INTO tasks (task_id, task_status, idempotency_key, created_at_ms, updated_at_ms)
             VALUES (?1, 'Queued', ?2, ?3, ?3)",
            rusqlite::params![task_id, idempotency_key, now],
        )
        .map_err(|e| StoreError::Io(format!("insert task: {e}")))?;

        if let Some(r) = risk {
            if matches!(r, Risk::L2 | Risk::L3) {
                tx.execute(
                    "INSERT INTO gated (task_id, risk) VALUES (?1, ?2)",
                    rusqlite::params![task_id, format!("{r:?}")],
                )
                .map_err(|e| StoreError::Io(format!("insert gated: {e}")))?;
            }
        }

        tx.commit().map_err(|e| StoreError::Io(format!("commit: {e}")))?;
        Ok(None)
    }

    fn update_status(
        &mut self,
        task_id: &str,
        from: TaskStatus,
        to: TaskStatus,
    ) -> Result<StatusUpdateOutcome, StoreError> {
        let now = now_ms();
        let conn = self.lock()?;
        // 乐观锁：from 不匹配则受影响 0 行 → Stale。
        let n = conn
            .execute(
                "UPDATE tasks SET task_status = ?1, updated_at_ms = ?2
                 WHERE task_id = ?3 AND task_status = ?4",
                rusqlite::params![format!("{to:?}"), now, task_id, format!("{from:?}")],
            )
            .map_err(|e| StoreError::Io(format!("update: {e}")))?;

        if n == 1 {
            return Ok(StatusUpdateOutcome::Applied);
        }
        // 回读当前态区分「任务不存在」与「乐观锁失配」。
        drop(conn);
        let cur = self.get_status(task_id).unwrap_or(TaskStatus::Queued);
        Ok(StatusUpdateOutcome::Stale { current: cur })
    }

    fn set_approved(
        &mut self,
        task_id: &str,
        approver: Option<&str>,
        now_ms: u64,
        ttl_ms: u64,
    ) -> Result<(), StoreError> {
        let expires = now_ms + ttl_ms;
        self.lock()?
            .execute(
                "INSERT INTO approvals (task_id, approved, approved_at_ms, expires_at_ms, approver)
                 VALUES (?1, 1, ?2, ?3, ?4)
                 ON CONFLICT(task_id) DO UPDATE SET
                    approved = 1, approved_at_ms = ?2, expires_at_ms = ?3, approver = ?4",
                rusqlite::params![task_id, now_ms, expires, approver],
            )
            .map_err(|e| StoreError::Io(format!("approve: {e}")))?;
        Ok(())
    }

    fn get_status(&self, task_id: &str) -> Option<TaskStatus> {
        let conn = self.lock().ok()?;
        conn.query_row(
            "SELECT task_status FROM tasks WHERE task_id = ?1",
            [task_id],
            |r| r.get::<_, String>(0),
        )
        .optional()
        .ok()
        .flatten()
        .and_then(|s| parse_status(&s))
    }

    fn is_gated(&self, task_id: &str) -> bool {
        match self.lock() {
            Ok(conn) => conn
                .query_row("SELECT 1 FROM gated WHERE task_id = ?1", [task_id], |_| Ok(()))
                .is_ok(),
            Err(_) => false,
        }
    }

    fn approved_until(&self, task_id: &str) -> Option<u64> {
        let conn = self.lock().ok()?;
        match conn.query_row(
            "SELECT approved, expires_at_ms FROM approvals WHERE task_id = ?1",
            [task_id],
            |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)),
        ) {
            Ok((approved, expires)) => {
                if approved == 1 {
                    Some(expires.max(0) as u64)
                } else {
                    None
                }
            }
            _ => None,
        }
    }

    fn link_child(
        &mut self,
        parent_id: &str,
        child_id: &str,
        policy: WaitPolicy,
        background: bool,
    ) -> Result<(), StoreError> {
        self.lock()?
            .execute(
                "INSERT INTO task_links (child_id, parent_id, policy, background)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(child_id) DO UPDATE SET
                    parent_id = ?2, policy = ?3, background = ?4",
                rusqlite::params![child_id, parent_id, policy.as_str(), background as i64],
            )
            .map_err(|e| StoreError::Io(format!("link_child: {e}")))?;
        Ok(())
    }

    fn get_children(&self, parent_id: &str) -> Vec<ChildLink> {
        let conn = match self.lock() {
            Ok(c) => c,
            Err(_) => return Vec::new(),
        };
        let mut stmt = match conn.prepare(
            "SELECT child_id, parent_id, policy, background FROM task_links
             WHERE parent_id = ?1 ORDER BY child_id",
        ) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        let rows = stmt.query_map([parent_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
            ))
        });
        match rows {
            Ok(iter) => iter
                .flatten()
                .filter_map(|(child_id, parent_id, policy, bg)| {
                    Some(ChildLink {
                        child_id,
                        parent_id,
                        policy: WaitPolicy::parse(&policy)?,
                        background: bg != 0,
                    })
                })
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    fn get_parent(&self, child_id: &str) -> Option<ChildLink> {
        let conn = self.lock().ok()?;
        conn.query_row(
            "SELECT child_id, parent_id, policy, background FROM task_links WHERE child_id = ?1",
            [child_id],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, i64>(3)?,
                ))
            },
        )
        .optional()
        .ok()
        .flatten()
        .and_then(|(child_id, parent_id, policy, bg)| {
            Some(ChildLink {
                child_id,
                parent_id,
                policy: WaitPolicy::parse(&policy)?,
                background: bg != 0,
            })
        })
    }

    fn task_graph(&self) -> Result<Vec<TaskGraphNode>, StoreError> {
        let conn = self.lock()?;
        let mut stmt = conn
            .prepare(
                "SELECT t.task_id, t.task_status, l.parent_id, l.policy, l.background
                 FROM tasks t LEFT JOIN task_links l ON l.child_id = t.task_id
                 ORDER BY t.created_at_ms, t.task_id",
            )
            .map_err(|e| StoreError::Io(format!("task_graph: {e}")))?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, Option<String>>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<i64>>(4)?,
                ))
            })
            .map_err(|e| StoreError::Io(format!("task_graph query: {e}")))?;
        let mut nodes = Vec::new();
        for row in rows.flatten() {
            let (task_id, status, parent, policy, bg) = row;
            nodes.push(TaskGraphNode {
                status: parse_status(&status).unwrap_or(TaskStatus::Queued),
                owner: parent.clone(),
                policy: policy.as_deref().and_then(WaitPolicy::parse),
                background: bg.map(|b| b != 0).unwrap_or(false),
                task_id,
            });
        }
        Ok(nodes)
    }

    fn register_bot(
        &mut self,
        spec: &BotSpec,
        anchor_task_id: &str,
        now_ms: u64,
    ) -> Result<(String, Bot), StoreError> {
        // 幂等：同名返回既有。
        if let Some(existing) = self.get_bot_by_name(&spec.name) {
            return Ok((existing.bot_id.clone(), existing));
        }
        let bot_id = format!("bot-{}-{}", spec.name, now_ms);
        let tools_json = serde_json::to_string(&spec.tools).map_err(|e| StoreError::Schema(e.to_string()))?;
        self.lock()?
            .execute(
                "INSERT INTO bots (bot_id, name, model, tools, risk_budget, status, anchor_task_id, created_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                rusqlite::params![
                    bot_id,
                    spec.name,
                    spec.model,
                    tools_json,
                    risk_to_str(spec.risk_budget),
                    BotStatus::Idle.as_str(),
                    anchor_task_id,
                    now_ms as i64,
                ],
            )
            .map_err(|e| StoreError::Io(format!("register_bot: {e}")))?;
        Ok((bot_id.clone(), Bot {
            bot_id,
            name: spec.name.clone(),
            model: spec.model.clone(),
            tools: spec.tools.clone(),
            risk_budget: spec.risk_budget,
            status: BotStatus::Idle,
            created_at_ms: now_ms,
            anchor_task_id: anchor_task_id.to_string(),
        }))
    }

    fn list_bots(&self) -> Vec<Bot> {
        let conn = match self.lock() {
            Ok(c) => c,
            Err(_) => return Vec::new(),
        };
        let mut stmt = match conn.prepare(
            "SELECT bot_id, name, model, tools, risk_budget, status, anchor_task_id, created_at_ms
             FROM bots ORDER BY created_at_ms",
        ) {
            Ok(s) => s,
            Err(_) => return Vec::new(),
        };
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?, r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?, r.get::<_, String>(3)?,
                r.get::<_, String>(4)?, r.get::<_, String>(5)?,
                r.get::<_, String>(6)?, r.get::<_, i64>(7)?,
            ))
        });
        match rows {
            Ok(iter) => iter.flatten().filter_map(row_to_bot).collect(),
            Err(_) => Vec::new(),
        }
    }

    fn get_bot(&self, bot_id: &str) -> Option<Bot> {
        let conn = self.lock().ok()?;
        conn.query_row(
            "SELECT bot_id, name, model, tools, risk_budget, status, anchor_task_id, created_at_ms
             FROM bots WHERE bot_id = ?1",
            [bot_id],
            |r| Ok((
                r.get::<_, String>(0)?, r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?, r.get::<_, String>(3)?,
                r.get::<_, String>(4)?, r.get::<_, String>(5)?,
                r.get::<_, String>(6)?, r.get::<_, i64>(7)?,
            )),
        ).optional().ok().flatten().and_then(row_to_bot)
    }

    fn get_bot_by_name(&self, name: &str) -> Option<Bot> {
        let conn = self.lock().ok()?;
        conn.query_row(
            "SELECT bot_id, name, model, tools, risk_budget, status, anchor_task_id, created_at_ms
             FROM bots WHERE name = ?1",
            [name],
            |r| Ok((
                r.get::<_, String>(0)?, r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?, r.get::<_, String>(3)?,
                r.get::<_, String>(4)?, r.get::<_, String>(5)?,
                r.get::<_, String>(6)?, r.get::<_, i64>(7)?,
            )),
        ).optional().ok().flatten().and_then(row_to_bot)
    }

    fn set_bot_status(&mut self, bot_id: &str, status: BotStatus) -> Result<(), StoreError> {
        self.lock()?
            .execute("UPDATE bots SET status = ?2 WHERE bot_id = ?1", rusqlite::params![bot_id, status.as_str()])
            .map_err(|e| StoreError::Io(format!("set_bot_status: {e}")))?;
        Ok(())
    }
}

/// 数据库行 → Bot。
fn row_to_bot(row: (String, String, Option<String>, String, String, String, String, i64)) -> Option<Bot> {
    let (bot_id, name, model, tools_json, risk_budget, status, anchor_task_id, created_at_ms) = row;
    let tools: Vec<String> = serde_json::from_str(&tools_json).ok()?;
    Some(Bot {
        bot_id,
        name,
        model,
        tools,
        risk_budget: risk_from_str(&risk_budget)?,
        status: status_from_str(&status)?,
        created_at_ms: created_at_ms.max(0) as u64,
        anchor_task_id,
    })
}

fn risk_to_str(r: Risk) -> &'static str {
    match r {
        Risk::L0 => "L0", Risk::L1 => "L1", Risk::L2 => "L2", Risk::L3 => "L3",
    }
}

fn risk_from_str(s: &str) -> Option<Risk> {
    Some(match s {
        "L0" => Risk::L0, "L1" => Risk::L1, "L2" => Risk::L2, "L3" => Risk::L3,
        _ => return None,
    })
}

fn status_from_str(s: &str) -> Option<BotStatus> {
    Some(match s {
        "idle" => BotStatus::Idle,
        "busy" => BotStatus::Busy,
        "stopped" => BotStatus::Stopped,
        _ => return None,
    })
}

impl SqliteStore {
    fn lock(&self) -> Result<std::sync::MutexGuard<'_, rusqlite::Connection>, StoreError> {
        self.conn.lock().map_err(|_| StoreError::Corrupt("连接锁中毒".into()))
    }
}

fn parse_status(s: &str) -> Option<TaskStatus> {
    use TaskStatus::*;
    Some(match s {
        "Queued" => Queued,
        "Planning" => Planning,
        "NeedsApproval" => NeedsApproval,
        "Executing" => Executing,
        "Verifying" => Verifying,
        "AwaitingHuman" => AwaitingHuman,
        "RollingBack" => RollingBack,
        "Completed" => Completed,
        "RolledBack" => RolledBack,
        "Rejected" => Rejected,
        "Expired" => Expired,
        "Failed" => Failed,
        _ => return None,
    })
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// 让 `Option<rusqlite::Result<T>>` 支持 `.optional()`（已由 rusqlite 提供 OptionalExtension）。
use rusqlite::OptionalExtension;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_store_matches_legacy_semantics() {
        let mut s = MemoryStore::new();
        assert_eq!(s.insert_task("t1", "k1", None).unwrap(), None);
        assert_eq!(s.insert_task("t2", "k1", None).unwrap(), Some("t1".to_string()));
        assert!(s.contains_task("t1"));
        assert!(!s.contains_task("t2"));
    }

    #[test]
    fn sqlite_roundtrip_and_restore() {
        let dir = std::env::temp_dir().join(format!("ais-agentd-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.sqlite3");
        let _ = std::fs::remove_file(&path);

        {
            let mut s = SqliteStore::open(&path).unwrap();
            s.load().unwrap();
            assert_eq!(s.insert_task("t1", "k1", Some(Risk::L2)).unwrap(), None);
            assert_eq!(s.get_status("t1"), Some(TaskStatus::Queued));
            assert!(s.is_gated("t1"));
            assert_eq!(
                s.update_status("t1", TaskStatus::Queued, TaskStatus::Planning).unwrap(),
                StatusUpdateOutcome::Applied
            );
            assert_eq!(s.get_status("t1"), Some(TaskStatus::Planning));
        }
        // 重新打开：模拟进程重启，状态应从库恢复。
        {
            let mut s = SqliteStore::open(&path).unwrap();
            s.load().unwrap();
            assert_eq!(s.get_status("t1"), Some(TaskStatus::Planning));
            assert!(s.is_gated("t1"));
            // 幂等键存活：同 key 重放返回既有 task_id。
            assert_eq!(s.insert_task("t2", "k1", None).unwrap(), Some("t1".to_string()));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sqlite_optimistic_lock_stale() {
        let dir = std::env::temp_dir().join(format!("ais-agentd-test2-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.sqlite3");
        let _ = std::fs::remove_file(&path);
        let mut s = SqliteStore::open(&path).unwrap();
        s.insert_task("t1", "k1", None).unwrap();
        // from 不匹配 → Stale。
        assert_eq!(
            s.update_status("t1", TaskStatus::Planning, TaskStatus::Executing).unwrap(),
            StatusUpdateOutcome::Stale { current: TaskStatus::Queued }
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sqlite_task_graph_survives_restart() {
        let dir = std::env::temp_dir().join(format!("ais-agentd-graph-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("g.sqlite3");
        let _ = std::fs::remove_file(&path);

        {
            let mut s = SqliteStore::open(&path).unwrap();
            s.load().unwrap();
            s.insert_task("p1", "kp", None).unwrap();
            s.insert_task("c1", "kc", None).unwrap();
            s.link_child("p1", "c1", WaitPolicy::FailFast, false).unwrap();
            let graph = s.task_graph().unwrap();
            assert_eq!(graph.len(), 2);
            let c1 = graph.iter().find(|n| n.task_id == "c1").unwrap();
            assert_eq!(c1.owner.as_deref(), Some("p1"));
            assert_eq!(c1.policy, Some(WaitPolicy::FailFast));
        }
        // 重启：owner 边与策略应恢复。
        {
            let mut s = SqliteStore::open(&path).unwrap();
            s.load().unwrap();
            let children = s.get_children("p1");
            assert_eq!(children.len(), 1);
            assert_eq!(children[0].child_id, "c1");
            assert_eq!(children[0].policy, WaitPolicy::FailFast);
            assert_eq!(s.get_parent("c1").unwrap().parent_id, "p1");
            let graph = s.task_graph().unwrap();
            assert_eq!(graph.len(), 2);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn memory_store_task_graph_and_children() {
        let mut s = MemoryStore::new();
        s.insert_task("p1", "kp", None).unwrap();
        s.insert_task("c1", "k1", None).unwrap();
        s.insert_task("c2", "k2", None).unwrap();
        s.link_child("p1", "c1", WaitPolicy::Any, false).unwrap();
        s.link_child("p1", "c2", WaitPolicy::Any, true).unwrap();
        assert_eq!(s.get_children("p1").len(), 2);
        assert_eq!(s.get_parent("c1").unwrap().parent_id, "p1");
        assert_eq!(s.get_parent("c2").unwrap().background, true);
        let graph = s.task_graph().unwrap();
        assert_eq!(graph.len(), 3);
    }

    #[test]
    fn sqlite_bots_survive_restart() {
        let dir = std::env::temp_dir().join(format!("ais-agentd-bots-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("b.sqlite3");
        let _ = std::fs::remove_file(&path);

        let spec = BotSpec {
            name: "ops-bot".into(),
            model: Some("local-qwen".into()),
            tools: vec!["file".into(), "shell".into()],
            risk_budget: Risk::L2,
        };
        {
            let mut s = SqliteStore::open(&path).unwrap();
            s.load().unwrap();
            let (bot_id, bot) = s.register_bot(&spec, "anchor-ops-bot", 100).unwrap();
            assert_eq!(bot.anchor_task_id, "anchor-ops-bot");
            // 幂等：同名返回既有。
            let (bot_id2, _) = s.register_bot(&spec, "anchor-other", 200).unwrap();
            assert_eq!(bot_id, bot_id2);
            // 状态持久化。
            s.set_bot_status(&bot_id, BotStatus::Stopped).unwrap();
        }
        // 重启：BOT 与状态恢复。
        {
            let mut s = SqliteStore::open(&path).unwrap();
            s.load().unwrap();
            let bots = s.list_bots();
            assert_eq!(bots.len(), 1);
            assert_eq!(bots[0].name, "ops-bot");
            assert_eq!(bots[0].status, BotStatus::Stopped);
            assert_eq!(bots[0].tools, vec!["file".to_string(), "shell".to_string()]);
            assert_eq!(bots[0].risk_budget, Risk::L2);
            assert_eq!(s.get_bot_by_name("ops-bot").unwrap().anchor_task_id, "anchor-ops-bot");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}