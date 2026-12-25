# 检查点与持久化接入设计（CHECKPOINT-DESIGN）

> 状态：**已实现（`services/ais-agentd/src/store.rs`）** · 设计定稿 2026-12-24 · 实现落地 2026-12-24
> 目标 Issue：AOS-4（ais-agentd 状态机 + SQLite + 检查点）
> 对应故障注入：`tests/fault-injection.md` F1/F3/F10 已**自动化实测**（`cargo test -p ais-agentd`）。
> 实现要点：`TaskStore` trait + `MemoryStore`（默认，M1 语义不变）+ `SqliteStore`（rusqlite `bundled`），
> `AgentDaemon::new()` 保持内存、`AgentDaemon::open(StoreConfig::Sqlite{..})` 启用 WAL 持久化。

---

## 1. 范围与现状

### 1.1 现状（M1 已落地）

`services/ais-agentd/src/lib.rs` 的 `AgentDaemon` 当前是**纯内存**实现，四张逻辑表：

| 逻辑表 | 内存字段 | 键 | 值 | 语义 |
|---|---|---|---|---|
| tasks | `tasks` | `task_id: String` | `TaskStatus` | 任务当前状态 |
| idempotency | `idempotency` | `idempotency_key: String` | `task_id: String` | 宿主侧幂等去重（Pi RPC 无原生幂等，见 SPIKE-1） |
| gated | `gated` | `task_id: String` | `Risk` | L2/L3 需审批守卫的任务 |
| approvals | `approvals` | `task_id: String` | `bool` | 是否已通过审批守卫（默认无记录=未批=拒绝放行） |

方法签名（本文设计不改动，只在其上新增可选持久层）：

```rust
pub fn new() -> Self
pub fn submit(&mut self, spec: &TaskSpec) -> String
pub fn submit_gated(&mut self, spec: &TaskSpec, risk: Risk) -> String
pub fn submit_plan(&mut self, spec: &TaskSpec, plan: &plan::Plan) -> Result<String, SubmitError>
pub fn transition(&mut self, task_id: &str, to: TaskStatus) -> Result<(), SubmitError>
pub fn approve(&mut self, task_id: &str)
pub fn is_approved(&self, task_id: &str) -> bool
pub fn is_gated(&self, task_id: &str) -> bool
pub fn status(&self, task_id: &str) -> Option<TaskStatus>
```

- `core/src/lib.rs` 定义 `TaskStatus`（12 态，`TRANSITIONS`/`TERMINAL`/`on_unknown_fault`）与
  `TaskSpec { id, idempotency_key, intent, role, host_fingerprint, budget }`。
- `services/ais-policyd/src/lib.rs` 的 `ApprovalGate` 已用 **wall-clock**（`created_at_ms` /
  `expires_at_ms`，`now > expires_at_ms` 即 `Expired`）建模审批 TTL；`now_ms()` 取系统时钟。
  这为 F3 的「TTL 用 wall-clock 判断」提供了现成的语义锚点。

### 1.2 目标与约束

- 为 F1/F3 的崩溃恢复产出**可落地的持久化接入设计**；
- **不改变 M1 内存语义**：默认仍内存，SQLite 是**可选增量**；
- 设计具体到表结构、字段类型、索引、建表语句与 trait 方法签名。

---

## 2. 检查点粒度

> 决策：**以「每次状态迁移提交后」为检查点粒度**，即 `transition()` 成功写入内存后，
> 立即以单事务将 `(task_id, old_status, new_status)` 追加落盘。`submit*` 三类入口
> （建任务/记幂等/记 gated）各自构成原子检查点。

选择「每步状态迁移后」而非「定时/定批」的理由：

1. **对齐状态机语义**：`transition` 是唯一状态变更通道，迁移即「已提交步骤」的边界。
   F1「已提交步骤不重复副作用」要求恢复后能精确区分「已落盘（已提交）」与
   「未落盘（可能丢）」——只有每步落盘才能做到「最近检查点」。
2. **幂等去重安全**：`idempotency_key` 必须在任务成功创建**同一步**写入，否则崩溃后
   重放会重复建任务/重复副作用。内存版本已保证同一步，持久层必须保持这一原子性
   （见 §4.2）。
3. **F3 语义完整**：`NeedsApproval` 是「已提交、等待外部审批」的稳定中间态，必须落盘，
   否则 crash 后无法回到 needs_approval。
4. 写放大可控：状态迁移是低频操作（比模型推理/工具执行低多个数量级），单事务每步
   一次 INSERT 的成本可忽略。

> 非目标：**不检查点执行器内部进度**（单步执行中数据由 ais-snapd 快照负责，回滚语义
> 在 snapd，不在 agentd 的检查点层）。检查点覆盖的是**状态机层**的三张表。

---

## 3. 持久化介质选型：SQLite WAL 为主

### 3.1 对比结论

| 维度 | SQLite WAL | JSON 行追加（append-only）| RocksDB |
|---|---|---|---|
| 原子性 | 单文件事务 + WAL，崩溃后自动回滚半事务 | 需自写 fsync + 段恢复 + 损坏检测 | 强，但依赖多文件 + manifest |
| 查询 | SQL，按 task_id/status 索引查询/审计 | 全量扫描或自建索引 | KV，需自建二级索引 |
| 依赖 | 单 C 库（`rusqlite` bundled 免系统依赖）| 零依赖但需自实现重放/Dedup | 重 C++，交叉编译/打包负担大 |
| 审计/契约对齐 | 天然映射到 `event.schema.json` / evidence 包 | 需自定义格式 | 需自定义格式 |
| 崩溃恢复 | WAL 已提交事务重放，未提交丢弃 | 需自写 truncate 到最近 fsync 点 | 优，但生态运维重 |
| 打包（本地优先发行版）| `bundled` 静态链接，无系统 sqlite 依赖 | 最轻 | 重 |

**结论**：SQLite WAL。理由：

1. **AOS-4 已点名 SQLite + 检查点**，选型与立项规划一致；
2. **事件审计与 evidence 包**（AOS-14）未来要按 `contracts/evidence.schema.json` /
   `event.schema.json` 导出，SQL 的行式模型可直接映射，JSON 行/RocksDB 都要额外迁一层；
3. **本地优先发行版的可打包性**：`rusqlite` 的 `bundled` feature 把 SQLite 静态编进
   `ais-agentd`，不要求 Ubuntu 镜像预装 `libsqlite3`（发行版最小化原则）；
4. **WAL 语义**恰好满足「F10 磁盘满写失败不宣称完成」：SQLite 写失败返回 error，
   由上层拒绝推进状态并告警停机，天然满足 `fault-injection.md` F10。

> 明确**不选** JSON 行的原因：丢失事务性——「建任务 + 记幂等 + 记 gated」必须原子，
> append-only JSON 要自己实现段崩溃恢复 + 幂等重放，复杂度与风险都不值得；其唯一优势
> （零依赖）已被 `bundled` 静态 SQLite 抹平。不选 RocksDB 的原因：打包体积、
> 交叉编译与维护成本对「内置智能体电脑系统发行版」是负资产，且 KV 模型对审计导出不友好。

### 3.2 连接与 WAL 参数（具体落地方案）

```text
PRAGMA journal_mode = WAL;
PRAGMA synchronous  = NORMAL;   // WAL 下 NORMAL 已保证「已提交事务崩溃不丢」，
                                // 配合 fullfsync 在关键检查点可升 FULL
PRAGMA foreign_keys = ON;
PRAGMA busy_timeout = 5000;
// checkpoint 策略：由 SQLite 自动 WAL 检查点；`wal_autocheckpoint` 默认 1000 页。
```

数据库文件路径：`/var/lib/ais/agentd/agentd.sqlite3`（发行版运行时），
测试用环境变量 `AIS_AGENTD_DB` 覆盖，缺省为空 = 纯内存（见 §5）。

---

## 4. 持久化表结构与恢复语义

> 建表以 SQLite DDL 呈现；类型中 `TEXT` 存枚举的 `Debug`/`serde` 字符串名，
> 与内存 `TaskStatus`/`Risk` 的 `Serialize` 保持一致。

### 4.1 三张核心表

**tasks**（任务状态表，替代内存 `tasks`）：

```sql
CREATE TABLE IF NOT EXISTS tasks (
    task_id          TEXT PRIMARY KEY,
    task_status      TEXT NOT NULL,                -- TaskStatus 的字符串名，如 "NeedsApproval"
    idempotency_key  TEXT NOT NULL,
    intent           TEXT NOT NULL,
    role             TEXT NOT NULL,
    host_fingerprint TEXT NOT NULL,
    budget_json      TEXT NOT NULL,                -- Budget 的 serde_json
    created_at_ms    INTEGER NOT NULL,
    updated_at_ms    INTEGER NOT NULL              -- 最近一次迁移的 wall-clock
);
CREATE INDEX IF NOT EXISTS idx_tasks_status ON tasks(task_status);
CREATE UNIQUE INDEX IF NOT EXISTS idx_tasks_idem ON tasks(idempotency_key);
```

- `task_id` 主键即内存 `tasks` 的键；`task_status` 即 `TaskStatus`。
- `idempotency_key` 上建唯一索引，使幂等去重从「先查 idempotency 表再查 tasks」收敛为
  **单条唯一冲突驱动**（见 §4.2）。

**idempotency**（幂等键表，替代内存 `idempotency`）：

```sql
CREATE TABLE IF NOT EXISTS idempotency (
    idempotency_key TEXT PRIMARY KEY,
    task_id         TEXT NOT NULL,
    created_at_ms   INTEGER NOT NULL,
    FOREIGN KEY (task_id) REFERENCES tasks(task_id)
);
```

> 说明：若采用下文的「唯一索引 + UPSERT」路径，`idempotency` 表成为冗余，可保留作
> 兼容/查询用途；两者并列给出，落地时二选一即可（推荐保留 `idx_tasks_idem` 作为唯一
> 事实源，`idempotency` 表仅作日志）。

**gated**（审批守卫表，替代内存 `gated`）：

```sql
CREATE TABLE IF NOT EXISTS gated (
    task_id   TEXT PRIMARY KEY,
    risk      TEXT NOT NULL,                        -- Risk 的字符串名（"L2"/"L3"）
    FOREIGN KEY (task_id) REFERENCES tasks(task_id)
);
```

**approvals**（审批已通过表，替代内存 `approvals`，兼做 F3 TTL 锚点）：

```sql
CREATE TABLE IF NOT EXISTS approvals (
    task_id          TEXT PRIMARY KEY,
    approved         INTEGER NOT NULL,              -- 0/1，替代 bool
    approved_at_ms   INTEGER NOT NULL,              -- wall-clock 批准时刻
    expires_at_ms    INTEGER NOT NULL,              -- 审批 TTL 截止 wall-clock
    approver         TEXT,                          -- 已放行审批人（可空，双人时逗号分隔或另表）
    FOREIGN KEY (task_id) REFERENCES tasks(task_id)
);
```

> **为什么 approvals 要新增 `expires_at_ms`**：M1 内存版 `approvals: HashMap<String,bool>`
> 只有布尔、无 TTL，而 F3 要求「恢复后仍 needs_approval，TTL 继续」。持久层把 TTL 的
> wall-clock 截止时间一并落盘，与 policyd `ApprovalRequest.expires_at_ms` 对齐，见 §4.4。

### 4.2 提交路径的原子与幂等（F1 核心）

> 核心目标：**「建任务 + 记幂等 + 记 gated」在单事务内原子完成**；已提交步骤（已迁移
> 的状态）在崩溃重现后不得重复副作用。

`submit_inner` 的持久化等价物（伪签名，为方法级设计，不落地代码）：

```rust
// 事务内：
//   1. SELECT task_id FROM tasks WHERE idempotency_key = ?    → 命中即返回已有 id
//      （等价于内存 idempotency.get 命中分支，零新建）
//   2. INSERT OR IGNORE INTO tasks(task_id, task_status='Queued', ...)
//      —— 依赖 task_id 主键 + idempotency_key 唯一索引，双键并发/重放去重
//   3. INSERT INTO gated(task_id, risk) 仅当 risk ∈ {L2,L3}
//   4. COMMIT（WAL：提交即 crash-safe）
```

幂等保障分两层：

1. **应用层幂等**（与内存一致）：`idempotency_key → task_id` 映射常驻，重放返回既有
   `task_id`，不重复建任务。持久化后这条映射落在 `idx_tasks_idem` 唯一索引上，**即使
   agentd 进程崩溃重启，映射依然存在**——这是 F1「已提交步骤不重复副作用」的第一道闸。
2. **事务原子性**：步骤 2–3 至 COMMIT 要么全成功要么全无；崩溃发生在 COMMIT 前则
   WAL 丢弃半事务，重放走幂等分支重建；崩溃发生在 COMMIT 后则状态已在库中，恢复时
   直接读回 `Queued`，不会二次执行。

**已提交步骤语义**：每步 `transition()` 在持久层对应：

```sql
UPDATE tasks
   SET task_status   = :new,
       updated_at_ms = :now
 WHERE task_id       = :id
   AND task_status   = :old;    -- 乐观锁：old 不匹配则 InvalidTransition/并发冲突
```

> `AND task_status = :old` 是**条件更新（乐观并发控制）**，把内存版
> `transition(cur,to)` 的前置校验与状态写入合并在同一 SQL 内原子完成，杜绝
> 崩溃/并发下的丢更新。受影响行数=0 时回读当前态区分 `InvalidTransition` 与 `ApprovalRequired`
> （后者需先查 gated + approvals，见 §4.4）。

### 4.3 恢复算法（最近检查点重建三张表）

启动时 `AgentDaemon::load(db_path)` 的恢复流程：

```text
1. 打开 SQLite（不存在则建 schema + 首事务，视为空库）。
2. PRAGMA journal_mode=WAL 生效；SQLite 自动回滚未提交事务、重放已提交。
   —— 「最近检查点」由 WAL 保证：库中已有的是最近一次 COMMIT 的完整快照。
3. SELECT * FROM tasks     → 重建内存 tasks（或直接以库为事实源，见 §5 双模式）。
4. SELECT * FROM gated     → 重建 gated。
5. SELECT * FROM approvals → 重建 approvals。
6. 对每个「非终态」任务，按 $6（TTL 复核规则）做 TTL 复核，决定是否需要从
   NeedsApproval 推进为 Expired。
7. 清理：终态任务保留（审计/evidence 需要），不删不压缩。
```

恢复后内存三表与崩溃前最后一次 COMMIT 状态一致。**未覆盖点**：两次 COMMIT 之间、
单事务内部（步骤 2–3 原子，故不存在半任务）；唯一可能丢失的是「最后一次迁移刚
`transition()` 返回 `Ok` 但尚未 COMMIT」——若把 `transition()` 设计为「写后即事务提交」，
则 `Ok` 返回与 COMMIT 同边界，**不存在「返回成功但未落盘」的窗口**（见 §6 一致性声明）。

### 4.4 F3：审批等待中的崩溃恢复（TTL 用 wall-clock）

F3 场景：L2 任务迁移到 `NeedsApproval` → agentd 进程在**宿主关机的同时被杀** → 重启。

要求：恢复后任务**仍为 needs_approval**，且**审批 TTL 继续走**（不是重启后重置计时）。

设计要点：

1. **`NeedsApproval` 落盘**：`NeedsApproval` 是普通状态迁移，§4.2 的 `transition` 已把它
   `UPDATE` 进 `tasks.task_status`，故崩溃后 `tasks` 里该任务就是 `"NeedsApproval"`。
   恢复直接读回 `NeedsApproval`，**不重置**。
2. **TTL 语义用 wall-clock**：审批有效期不由「进程存活时长」计，而由**绝对时间戳**计：
   - 进入 `NeedsApproval` 时写入 `approvals.expires_at_ms = now + ttl_ms`（TTL 时长由
     policyd 审批矩阵给定，如 L2 默认 5 分钟）；
   - 恢复时用 `now_ms()`（wall-clock）与 `expires_at_ms` 比较：
     - `now < expires_at_ms` → 仍 needs_approval，TTL 继续（未被打断，因为基准是绝对时钟）；
     - `now >= expires_at_ms` → 推进 `NeedsApproval → Expired`，并转 `Expired → Rejected`
       （与 `TRANSITIONS` 表一致）。
   - 这是把 policyd `ApprovalGate::verify_grant` 的 `now_ms() > expires_at_ms` 判断
     **下沉到 agentd 持久层**，两处共用同一 wall-clock 常量与 `expires_at_ms` 字段，语义同源。
3. **`approvals.approved` 与 gated 联动不变**：`approve()` 仍只置位 approved（落盘为
   `approved=1, approved_at_ms=now, expires_at_ms=now+ttl`），`is_approved()` 读该表；
   守卫判定顺序仍为「gated?（否→放行）→ approved?（否→ApprovalRequired）→
   TTL 是否过期（是→Expired 而非 ApprovalRequired）」。

> 关键不变式：**内存版见真除 `expires_at_ms` 外字段全集**。落地时把 `approvals` 从
> `HashMap<String,bool>` 扩展为带 TTL 的结构体（或并表），仅此一处与 M1 内存版不同；
> 其余 `transition` / `approve` / `is_gated` / `is_approved` 对外签名与行为完全不变。

### 4.5 变更审计（服务于 F10 / AOS-14）

为了「磁盘满写失败不宣称完成」与「事件审计落库」，建议追加一张只追加审计表（可选，
M2 evidence 包会用到）：

```sql
CREATE TABLE IF NOT EXISTS state_events (
    seq        INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id    TEXT NOT NULL,
    old_status TEXT,
    new_status TEXT NOT NULL,
    ts_ms      INTEGER NOT NULL,
    source     TEXT NOT NULL,        -- "submit" | "transition" | "approve" | "ttl_expire"
    note       TEXT
);
CREATE INDEX IF NOT EXISTS idx_state_events_task ON state_events(task_id, seq);
```

`transition()` 落盘时在**同一事务**内追加一行 `state_events`；SQLite 写失败（磁盘满、
只读根）则整个事务失败 → `transition` 返回错误 → 调用方不宣称完成并告警停机，
直接满足 F10。

---

## 5. 增量接入路径：默认仍内存、可选持久层

> 原则：**M1 内存语义一行不改，持久层作为可插拔背板叠加**。不动 `core`、不动其他服务。

### 5.1 存储 trait（字段与方法签名，可翻译为代码）

```rust
/// 持久化背板抽象：M1 内存实现与 M2 SQLite 实现共同实现。
/// 方法按「一状态变更一事务」设计；返回 Result 以接 F10 写失败。
pub trait TaskStore {
    fn load(&mut self) -> Result<(), StoreError>;                 // 启动恢复（§4.3）
    fn insert_task(&mut self, spec: &TaskSpec, risk: Option<Risk>, now_ms: u64)
        -> Result<Option<String>, StoreError>;                    // submit 原子（§4.2），
                                                                  // 返回去重命中的已有 task_id（Some=幂等命中）
    fn update_status(&mut self, task_id: &str, from: TaskStatus, to: TaskStatus, now_ms: u64)
        -> Result<StatusUpdateOutcome, StoreError>;               // transition 乐观锁（§4.2）
    fn set_approved(&mut self, task_id: &str, approver: Option<&str>, now_ms: u64, ttl_ms: u64)
        -> Result<(), StoreError>;                                // approve（§4.4）
    fn get_status(&self, task_id: &str) -> Option<TaskStatus>;
    fn is_gated(&self, task_id: &str) -> bool;
    fn approved_until(&self, task_id: &str) -> Option<u64>;       // 供 is_approved + TTL 判定
}

pub enum StatusUpdateOutcome {
    Applied,                       // 迁移成功并落盘
    Stale { current: TaskStatus }, // 乐观锁失配：from 与实际不符
    GatedBlocked,                  // NeedsApproval→Executing 且 gated 且未批（ApprovalRequired）
    Expired,                       // NeedsApproval→Executing 时 TTL 已过期（→转 Expired）
}

pub enum StoreError {
    Io(String),                    // 磁盘满 / 只读根 / 打开失败（F10、F11）
    Schema(String),
    Corrupt(String),               // 库损坏，拒绝启动并告警
}
```

### 5.2 双模式组装（默认内存）

```rust
pub struct AgentDaemon {
    store: Box<dyn TaskStore>,     // 组装点：默认 MemoryStore，无 DB 则持久 disabled
}

pub enum StoreConfig {
    Memory,                        // 默认，行为与 M1 逐字节一致
    Sqlite { path: PathBuf, ttl_default_ms: u64 },
}

impl AgentDaemon {
    /// 保持 `new()` 默认内存（M1 语义不变）。
    pub fn new() -> Self { Self::with_store(Box::new(MemoryStore::default())) }

    /// 新增构造：读配置启动 SQLite 背板并执行 §4.3 恢复。
    pub fn open(cfg: StoreConfig) -> Result<Self, StoreError> { /* ... */ }
}
```

- **默认内存**：`AgentDaemon::new()` 仍然 `MemoryStore`，所有既有单测、契约、调用方
  **零改动**，`is_gated`/`is_approved`/`status` 等只读方法语义不变。
- **启用持久**：`open(StoreConfig::Sqlite { .. })` 由 `main.rs`（M1 占位，M2 接入
  systemd 后）根据 `/etc/ais/config` 或 `AIS_AGENTD_DB` 选择；未配置则回退内存，保证
  发行版初始状态与 M1 一致。
- **MemoryStore 与 SqliteStore 通过同一 trait 互换**：单测可注入「崩溃点」用的
  `PausableStore` 包装器（`kill -9` 等价为在 `update_status` 后、COMMIT 前注入 panic），
  这正是 F1/F3 自动化测试的挂点（见 §7）。

---

## 6. 一致性与边界声明

- **「返回成功 = 已提交」**：`transition()` / `submit*` 返回 `Ok` 与 WAL COMMIT 同一边界，
  不存在「返回成功却未落盘」；反之返回 `Err`（含 `StoreError::Io`）则状态未推进，
  不宣称完成（F10）。
- **最近检查点 = 最近 COMMIT**：WAL 语义保证库中内容即最近一次完整事务快照；半事务被
  回滚，不会出现「建了 task 没记 idempotency」的中间态。
- **恢复只重建三表 + 审计表**；执行器局部进度、snapd 快照、policyd nonce 消费状态不归
  agentd 检查点管（各自有独立持久化/幂等边界，见 ADR-0009、AOS-7）。
- **TTL 单一事实源**：`expires_at_ms`（wall-clock）一处写入、多处读取，恢复不重置计时，
  与 policyd `ApprovalRequest.expires_at_ms` 同字段同语义。

## 7. 验证计划（落地后自动化，当前未实测）

- **F1**（kill 后最近检查点恢复）：`PausableStore` 在「迁移提交后」注入 panic 等价
  kill，重启 `open()` 后断言：任务处于最近检查点、已迁出步骤不重复副作用、
  幂等键重放返回同一 `task_id`。
- **F3**（审批等待中关宿主）：提交 L2 → `NeedsApproval` 落盘 → 注入 panic → 恢复后断言
  `status == NeedsApproval`；注入超过 `ttl_default_ms` 的 wall-clock 前进后断言自动
  `Expired → Rejected`，且未重置计时。
- **F10**（磁盘满写失败）：以只读/满盘路径启动，断言 `transition` 返回
  `StoreError::Io` 且状态未推进、不宣称完成。
- 上述用例在 `fault-injection.md` 标注为「已设计、待 SQLite 落地后自动化」。

## 8. 关联

- ISSUES.md：AOS-4（状态机 + SQLite + 检查点）、AOS-9（M1 崩溃注入 + CI 矩阵）、
  AOS-14（证据包导出）。
- ARCHITECTURE-NOTES §2.2（ais-agentd 边界：M1 内存、M2 换 SQLite WAL + 检查点）、§4 下一步。
- ADR-0004（本地优先）、ADR-0009（审批守卫接线）
  —— 本文 approvals 表的 TTL 扩展即把 `ApprovalGate` 的 wall-clock 判断下沉到 agentd。
- tests/fault-injection.md：F1、F3（本文落地设计）、F4、F10（依赖本层的 TTL/写失败语义）。
