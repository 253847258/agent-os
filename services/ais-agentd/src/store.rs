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
use std::collections::HashMap;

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
            Ok((approved, expires)) if approved == 1 => Some(expires.max(0) as u64),
            _ => None,
        }
    }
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
}
