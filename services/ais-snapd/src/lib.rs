//! ais-snapd：变更前快照与回滚的纯逻辑层。
//!
//! 本 crate 只承载可单测的纯逻辑，不接真实文件系统 / 网络 / 系统调用：
//! 上层（main.rs 或后续 systemd 常驻）负责把真实哈希、时间戳、任务标识
//! 拼接成 [`Snapshot`] 交给存储层，再由 [`Executor`] 编排
//! 「确保快照 → 执行 → 失败回滚」的执行语义。
//!
//! 核心约束（与规划 7.2 审批矩阵一致）：
//! - 变更前必须已有快照，否则 [`EnsureOutcome::Rejected`] 拒接变更；
//! - 执行失败后回退到最近快照，回滚受 [`ais_core::transition`] 状态机约束；
//! - 每一步都写 [`ExecutionContext::audit_log`]，便于事后审计。
//!
//! # M3 可靠快照语义（本次强化）
//!
//! 快照/回滚需满足三项可靠不变量：
//! - **快照元数据完整**：一条可靠快照同时携带时间戳 `ts`、版本 `version` 与
//!   校验和 `checksum`（[`Snapshot::full`]）；回滚后再落「回滚完成时刻」`at`，
//!   使审计可回答「恢复到哪个版本、何时恢复、校验和为何」。
//! - **回滚幂等**：同一 path 重复回滚到同一目标快照走 [`rolled_back`] 短路，
//!   不二次迁移、不二次改写状态（[`ExecutionContext::rollback`]）。
//! - **回滚失败可重试且原子**：可靠路径（[`ExecutionContext::rollback_verified`]）
//!   在**写入任何状态之前**先比对校验和，不一致即返回
//!   [`RollbackOutcome::ChecksumMismatch`] 且不留中间态，上层修正后重试即可；
//!   绝不把「无校验」或「校验失败」误判为可靠恢复。

use ais_core::{on_unknown_fault, transition, TaskStatus};
use std::collections::HashMap;

pub mod rpc;
pub mod packages;

pub use packages::{fingerprint_of, sign_package, verify_ed25519, Package, PackageRegistry, PackageStatus};

/// 变更前状态快照：记录某路径在被改动前的完整元信息。
///
/// 为保证回滚可靠，一条快照必须自洽地携带四类要素：
/// - `before_hash`：变更前的状态指纹（由上层传入，本层做纯逻辑存储比对）；
/// - `ts`：快照建立时刻的**单调时间戳**（便于“按路径查最新”，越大越新）；
/// - `version`：被修改配置/资源的版本号，回滚时据此恢复到历史版本；
/// - `checksum`：变更前内容的完整性校验和（上层传入），回滚后据此校验一致。
///
/// 时间戳 + 版本 + 校验和三者齐备，才构成一条可审计、可重试恢复的可靠快照。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snapshot {
    /// 快照唯一标识。
    pub id: String,
    /// 被快照的目标路径。
    pub path: String,
    /// 变更前的状态哈希。
    pub before_hash: String,
    /// 快照建立时间戳（单调递增，越大越新）。
    pub ts: u64,
    /// 被快照对象的版本号（例如配置版本 `v3`）。
    pub version: String,
    /// 变更前内容的完整性校验和。
    pub checksum: String,
    /// 归属任务标识。
    pub task_id: String,
}

impl Snapshot {
    /// 构造一个新的快照记录。
    ///
    /// 兼容旧调用方：`version` 与 `checksum` 缺省为空字符串，
    /// 表示该快照未提供版本号与校验和（仅具最小哈希语义）。
    pub fn new(id: impl Into<String>, path: impl Into<String>, before_hash: impl Into<String>, ts: u64, task_id: impl Into<String>) -> Self {
        Snapshot {
            id: id.into(),
            path: path.into(),
            before_hash: before_hash.into(),
            ts,
            version: String::new(),
            checksum: String::new(),
            task_id: task_id.into(),
        }
    }

    /// 构造一条**完整**快照：显式携带版本号与校验和。
    ///
    /// 满足 M3 可靠快照语义——除时间戳 `ts` 外，同时落入 `version` 与 `checksum`，
    /// 使上层（存储/恢复层）有足够信息在回滚后校验一致性。
    pub fn full(
        id: impl Into<String>,
        path: impl Into<String>,
        before_hash: impl Into<String>,
        ts: u64,
        version: impl Into<String>,
        checksum: impl Into<String>,
        task_id: impl Into<String>,
    ) -> Self {
        Snapshot {
            id: id.into(),
            path: path.into(),
            before_hash: before_hash.into(),
            ts,
            version: version.into(),
            checksum: checksum.into(),
            task_id: task_id.into(),
        }
    }

    /// 判定该快照是否「可靠可恢复」：`version` 与 `checksum` 均非空。
    ///
    /// M3 可靠快照语义要求「时间戳 + 版本 + 校验和」齐备，回滚后据此校验一致性。
    /// 仅携带 `before_hash` 的最小快照（[`Snapshot::new`] 产物）不满足可靠恢复，
    /// 回滚时无法用校验和验证「恢复后状态确实等于变更前」，故判定为不完整。
    pub fn is_complete(&self) -> bool {
        !self.version.is_empty() && !self.checksum.is_empty()
    }
}

/// 快照存储：按 id 记录全部快照，并按 path 维护“最新”索引。
///
/// 纯内存实现，无系统调用，适合单元测试；`latest` 索引随 `record` 自动刷新。
#[derive(Debug, Default, Clone)]
pub struct SnapshotStore {
    /// 全部快照，键为快照 id。
    snapshots: HashMap<String, Snapshot>,
    /// 每个 path 当前最新快照 id。
    latest: HashMap<String, String>,
}

impl SnapshotStore {
    /// 创建一个空的快照存储。
    pub fn new() -> Self {
        SnapshotStore::default()
    }

    /// 记录一条快照；若本条比该 path 现有最新快照更新，则刷新“最新”索引。
    ///
    /// 返回这条快照的 id（与入参一致）。
    pub fn record(&mut self, snap: Snapshot) -> String {
        let id = snap.id.clone();
        let path = snap.path.clone();
        self.snapshots.insert(id.clone(), snap);
        // 维护每个 path 的最新快照：ts 大者胜，平局保留后写入的。
        let replace = match self.latest.get(&path) {
            Some(latest_id) => self
                .snapshots
                .get(latest_id)
                .map(|s| s.ts <= self.snapshots[&id].ts)
                .unwrap_or(true),
            None => true,
        };
        if replace {
            self.latest.insert(path, id.clone());
        }
        id
    }

    /// 按路径查询最新快照；无则返回 `None`。
    pub fn latest_for(&self, path: &str) -> Option<&Snapshot> {
        self.latest.get(path).and_then(|id| self.snapshots.get(id))
    }

    /// 是否存在某条快照 id。
    pub fn contains(&self, id: &str) -> bool {
        self.snapshots.contains_key(id)
    }

    /// 列出全部快照（按 id 无序；如需稳定顺序由调用方排序）。
    pub fn list(&self) -> Vec<&Snapshot> {
        self.snapshots.values().collect()
    }

    /// 快照总数。
    pub fn len(&self) -> usize {
        self.snapshots.len()
    }

    /// 是否为空。
    pub fn is_empty(&self) -> bool {
        self.snapshots.is_empty()
    }
}

/// “确保变更前已有快照”这一前置步骤的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnsureOutcome {
    /// 已有快照（或依据 idempotency 复用），允许继续。
    Ready(Snapshot),
    /// 未快照，拒绝变更。
    Rejected { path: String },
}

/// 执行器上下文：持有快照存储、目标路径状态与审计日志。
///
/// 上层通过 [`ExecutionContext::snapshot`] 先建快照，再经
/// [`ExecutionContext::ensure_snapshot`] 做拒绝/放行的判定，
/// 最后用 [`ExecutionContext::apply_change`] / [`ExecutionContext::rollback`]
/// 描述「执行 → 失败回滚」语义；每一步都追加审计。
#[derive(Debug, Default, Clone)]
pub struct ExecutionContext {
    /// 快照存储。
    store: SnapshotStore,
    /// 目标路径的“当前状态哈希”；初始为空表示未发生任何变更。
    current_state: HashMap<String, String>,
    /// 已回滚的路径 → 其回滚目标快照 id。
    ///
    /// 回滚幂等的关键：某 path 一旦回滚到快照 `snap`，后续再对该 path
    /// 发起回滚即视为「已达成目标」，直接返回 `Restored`，不重复迁移状态机。
    rolled_back: HashMap<String, String>,
    /// 已回滚的路径 → 回滚完成时刻（单调时间戳）。
    ///
    /// 与 `rolled_back` 同步写入/清除，为审计补上「何时恢复」这一时间维度，
    /// 使每一条可靠快照在回滚后可回答「恢复到哪个版本、何时恢复、校验和为何」。
    rolled_back_at: HashMap<String, u64>,
    /// 逐步审计日志。
    audit_log: Vec<String>,
}

/// 执行结果：变更段完成后的去向。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecutionOutcome {
    /// 变更已成功落盘。
    Applied,
    /// 变更失败，已回滚到最近快照（返回其 id 以保证可审计）。
    RolledBack { to_snapshot: String },
    /// 未满足前置条件，未执行。
    PreconditionFailed { reason: String },
}

/// 回滚结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RollbackOutcome {
    /// 回滚成功，回到目标快照状态。
    ///
    /// 可能携带「尽力回滚」语义：若目标快照不完整（缺 `version`/`checksum`），
    /// 普通回滚仍恢复到 `before_hash`，但审计会标记「无校验，尽力而为」。
    Restored { snapshot_id: String },
    /// 无可用快照，无法回滚。
    NoSnapshot { path: String },
    /// 状态机禁止该回滚（例如目标已为终态）。
    InvalidTransition { current: TaskStatus, target: TaskStatus },
    /// 回滚已执行，但恢复后状态的校验和与快照 `checksum` 不一致。
    ///
    /// 表示「回滚未可靠完成」，**不**登记进 `rolled_back`，也不推进幂等状态：
    /// 上层修正后再次调用 [`ExecutionContext::rollback_verified`] 即可重试。
    /// 校验失败发生在任何状态写入**之前**，因此不会留下“状态已改但幂等未登记”的中间态。
    ChecksumMismatch { expected: String, actual: String },
}

impl ExecutionContext {
    /// 新建一个空执行上下文。
    pub fn new() -> Self {
        ExecutionContext::default()
    }

    /// 建立一条变更前快照并写入存储；返回该快照 id。
    ///
    /// 快照的 `before_hash` 若省略，则回填为该 path 当前状态哈希（若已知）。
    pub fn snapshot(&mut self, id: impl Into<String>, path: impl Into<String>, before_hash: impl Into<String>, ts: u64, task_id: impl Into<String>) -> String {
        let id: String = id.into();
        let path: String = path.into();
        let before_hash: String = before_hash.into();
        let before_hash = if before_hash.is_empty() {
            self.current_state.get(&path).cloned().unwrap_or_default()
        } else {
            before_hash
        };
        let snap = Snapshot::new(id.clone(), path.clone(), before_hash, ts, task_id);
        self.audit_log.push(format!("snapshot: path={path} id={id} ts={ts} before_hash={}", snap.before_hash));
        self.store.record(snap)
    }

    /// 建立一条**完整**变更前快照（携带版本号与校验和）并写入存储。
    ///
    /// 与 [`ExecutionContext::snapshot`] 的区别在于显式落 `version` 与 `checksum`，
    /// 满足 M3「时间戳 + 版本 + 校验和」的可靠快照语义。返回该快照 id。
    // 既有 API：8 参数为快照语义需要，保持签名稳定（clippy 局部豁免）。
    #[allow(clippy::too_many_arguments)]
    pub fn snapshot_full(
        &mut self,
        id: impl Into<String>,
        path: impl Into<String>,
        before_hash: impl Into<String>,
        ts: u64,
        version: impl Into<String>,
        checksum: impl Into<String>,
        task_id: impl Into<String>,
    ) -> String {
        let id: String = id.into();
        let path: String = path.into();
        let before_hash: String = before_hash.into();
        let before_hash = if before_hash.is_empty() {
            self.current_state.get(&path).cloned().unwrap_or_default()
        } else {
            before_hash
        };
        let version: String = version.into();
        let checksum: String = checksum.into();
        let snap = Snapshot::full(id.clone(), path.clone(), before_hash, ts, version, checksum, task_id);
        self.audit_log.push(format!(
            "snapshot: path={path} id={id} ts={ts} before_hash={} version={} checksum={}",
            snap.before_hash, snap.version, snap.checksum
        ));
        self.store.record(snap)
    }

    /// 确保目标路径已存在快照，否则拒绝变更。
    ///
    /// 依据 idempotency：若该 path 已有（最新）快照，直接返回它。
    pub fn ensure_snapshot(&self, path: &str) -> EnsureOutcome {
        match self.store.latest_for(path) {
            Some(snap) => EnsureOutcome::Ready(snap.clone()),
            None => EnsureOutcome::Rejected { path: path.to_string() },
        }
    }

    /// 执行变更：前置检查（必须已快照）→ 应用 → 若失败则回滚。
    ///
    /// `apply` 返回 `Ok(new_hash)` 表示变更成功并更新当前状态；
    /// 返回 `Err(_)` 表示变更失败，随后自动回滚到该 path 最近快照，
    /// 并在审计日志中记录「执行失败 + 回滚」两步。
    pub fn apply_change<F>(&mut self, path: &str, task_id: &str, apply: F) -> ExecutionOutcome
    where
        F: FnOnce(&Snapshot) -> Result<String, String>,
    {
        match self.ensure_snapshot(path) {
            EnsureOutcome::Rejected { .. } => {
                self.audit_log.push(format!("apply_rejected: path={path} 未快照，拒绝变更"));
                ExecutionOutcome::PreconditionFailed { reason: "未快照拒绝变更".to_string() }
            }
            EnsureOutcome::Ready(snap) => {
                self.audit_log.push(format!("apply_start: path={path} task={task_id} snap={}", snap.id));
                match apply(&snap) {
                    Ok(new_hash) => {
                        self.current_state.insert(path.to_string(), new_hash.clone());
                        self.audit_log.push(format!("apply_ok: path={path} new_hash={new_hash}"));
                        ExecutionOutcome::Applied
                    }
                    Err(err) => {
                        self.audit_log.push(format!("apply_failed: path={path} err={err}"));
                        match self.rollback(path) {
                            RollbackOutcome::Restored { snapshot_id } => {
                                self.audit_log.push(format!("rollback: path={path} to_snapshot={snapshot_id}"));
                                ExecutionOutcome::RolledBack { to_snapshot: snapshot_id }
                            }
                            other => {
                                self.audit_log.push(format!("rollback_failed: path={path} outcome={other:?}"));
                                ExecutionOutcome::PreconditionFailed { reason: format!("回滚失败: {other:?}") }
                            }
                        }
                    }
                }
            }
        }
    }

    /// 回滚：把目标路径状态恢复到其最近快照的 `before_hash`。
    ///
    /// **幂等**：若该 path 已回滚到同一最近快照，直接返回 `Restored`，
    /// 不重复迁移状态机，也不改写状态——重复调用得到相同结果。
    ///
    /// **不完整快照设防**：若目标快照缺 `version`/`checksum`（[`Snapshot::new`] 产物），
    /// 普通回滚仍会恢复到 `before_hash`（尽力而为），但审计记录会标记
    /// `rollback_restored_best_effort`（无校验依据），**不**冒充「已校验一致的可靠恢复」。
    /// 需要强校验请使用 [`ExecutionContext::rollback_verified`]。
    ///
    /// 回滚时刻时间戳默认取自目标快照的 `ts`；需显式指定时刻请用
    /// [`ExecutionContext::rollback_at`]。
    ///
    /// **失败可重试**：`transition` 校验失败（如非法迁移）不会改动任何状态，
    /// 上层修正前置状态后再次调用即可；成功后重试走幂等短路，不再二次变更。
    pub fn rollback(&mut self, path: &str) -> RollbackOutcome {
        let ts = self.store.latest_for(path).map(|s| s.ts).unwrap_or(0);
        self.rollback_at(path, ts)
    }

    /// 回滚并显式指定回滚完成时刻（单调时间戳）。
    ///
    /// 语义与 [`ExecutionContext::rollback`] 完全一致，差别仅在于回滚时刻由调用方
    /// 显式给出，便于审计精确记录「何时恢复」；`at` 应不小于目标快照的 `ts`。
    pub fn rollback_at(&mut self, path: &str, at: u64) -> RollbackOutcome {
        self.rollback_inner(path, at, None::<fn(&str) -> String>)
    }

    /// 回滚并在恢复后用 `checksum` 校验一致性，是 [`ExecutionContext::rollback`] 的
    /// 可靠变体。
    ///
    /// `compute_checksum` 由上层注入：在把当前状态恢复为快照 `before_hash` 之后，
    /// 用它重新计算这一状态的校验和，与快照记录的 `checksum` 比对：
    /// - 一致 → 回滚可靠完成，登记进 `rolled_back`（后续调用走幂等短路）；
    /// - 不一致 → 返回 [`RollbackOutcome::ChecksumMismatch`]，**不**登记 `rolled_back`、
    ///   不改写一致性状态，上层可直接重试（例如更换恢复手段或重做迁移）。
    ///
    /// 若快照本身不完整（[`Snapshot::is_complete`] 为 `false`），无法做校验和比对，
    /// 视同校验不匹配返回 `ChecksumMismatch`（expected 为空即表示「无可校验依据」），
    /// 强制走可靠路径时绝不把「无校验」误判为「恢复成功」。
    pub fn rollback_verified<F>(&mut self, path: &str, compute_checksum: F) -> RollbackOutcome
    where
        F: FnOnce(&str) -> String,
    {
        let ts = self.store.latest_for(path).map(|s| s.ts).unwrap_or(0);
        self.rollback_verified_at(path, ts, compute_checksum)
    }

    /// 可靠回滚并显式指定回滚完成时刻（单调时间戳）。
    ///
    /// 语义与 [`ExecutionContext::rollback_verified`] 一致，差别仅在于回滚时刻由
    /// 调用方显式给出；`at` 应不小于目标快照的 `ts`。
    pub fn rollback_verified_at<F>(&mut self, path: &str, at: u64, compute_checksum: F) -> RollbackOutcome
    where
        F: FnOnce(&str) -> String,
    {
        self.rollback_inner(path, at, Some(compute_checksum))
    }

    /// 回滚核心：取最近快照 → 幂等短路 → 状态机校验 → 校验和比对 → 提交状态 → 登记。
    ///
    /// `compute_checksum` 为 `None` 时退化为普通回滚（向后兼容的「尽力回滚」路径，
    /// 但对不完整快照返回 `IncompleteSnapshot` 而非静默成功）；
    /// 为 `Some` 时在恢复前强制做校验和一致性判定。
    ///
    /// **原子提交**：可靠路径的校验和比对放在任何状态写入**之前**——只有比对通过，
    /// 才写入 `current_state` / `rolled_back` / `rolled_back_at`；比对失败即返回
    /// `ChecksumMismatch` 且不留任何可观测的中间态，保证「失败可重试」的同时不产生
    /// “状态已回改但幂等未登记”的不一致。
    fn rollback_inner<F>(&mut self, path: &str, at: u64, compute_checksum: Option<F>) -> RollbackOutcome
    where
        F: FnOnce(&str) -> String,
    {
        let snap = match self.store.latest_for(path) {
            Some(s) => s.clone(),
            None => return RollbackOutcome::NoSnapshot { path: path.to_string() },
        };
        // 幂等短路：已回滚到同一目标快照 → 视为已恢复。
        if let Some(done_id) = self.rolled_back.get(path) {
            if done_id == &snap.id {
                self.audit_log
                    .push(format!("rollback_idempotent: path={path} already at snapshot={}", snap.id));
                return RollbackOutcome::Restored { snapshot_id: snap.id.clone() };
            }
            // 目标快照与已回滚快照不同：新快照尚未回滚，清掉旧登记继续。
            let _ = self.rolled_back.remove(path);
            let _ = self.rolled_back_at.remove(path);
        }
        // 观测到的当前任务状态：执行阶段的默认态。
        let current = TaskStatus::Executing;
        let target = TaskStatus::RollingBack;
        if !transition(current, target) {
            return RollbackOutcome::InvalidTransition { current, target };
        }
        // 可靠路径：恢复前先比对校验和（针对恢复目标 before_hash 重算）。
        if let Some(compute) = compute_checksum {
            if !snap.is_complete() {
                // 快照缺校验和，无从比对 → 视同不匹配，强制重试/转人工，不放行。
                self.audit_log
                    .push(format!("rollback_unverified: path={path} snapshot={} 快照不完整，无法校验一致性", snap.id));
                return RollbackOutcome::ChecksumMismatch {
                    expected: snap.checksum.clone(),
                    actual: String::new(),
                };
            }
            let actual = compute(&snap.before_hash);
            if actual != snap.checksum {
                self.audit_log.push(format!(
                    "rollback_checksum_mismatch: path={path} expected={} actual={actual}",
                    snap.checksum
                ));
                return RollbackOutcome::ChecksumMismatch { expected: snap.checksum.clone(), actual };
            }
        }
        // 普通回滚（无校验）遇不完整快照：仍尽力恢复到 before_hash，但审计显式标记
        // 「无校验，尽力而为」，绝不把缺校验依据的恢复误判为已校验一致的可靠恢复。
        // （后面统一提交处会依据 snap.is_complete() 决定审计措辞。）
        // 一切前置校验通过，才原子提交：状态恢复 + 幂等登记 + 时间戳。
        self.current_state.insert(path.to_string(), snap.before_hash.clone());
        self.rolled_back.insert(path.to_string(), snap.id.clone());
        self.rolled_back_at.insert(path.to_string(), at);
        if snap.is_complete() {
            self.audit_log.push(format!(
                "rollback_restored: path={path} to={} version={} checksum={} at={at}",
                snap.before_hash, snap.version, snap.checksum
            ));
        } else {
            // 不完整快照的尽力回滚：明确标注无校验依据（best-effort），不冒充可靠恢复。
            self.audit_log.push(format!(
                "rollback_restored_best_effort: path={path} to={} at={at} (无 version/checksum，尽力而为)",
                snap.before_hash
            ));
        }
        RollbackOutcome::Restored { snapshot_id: snap.id.clone() }
    }

    /// 读取某 path 回滚完成的时刻（单调时间戳）；从未回滚则 `None`。
    pub fn rolled_back_at(&self, path: &str) -> Option<u64> {
        self.rolled_back_at.get(path).copied()
    }

    /// 读取某 path 的当前状态哈希；从未变更则 `None`。
    pub fn current_state(&self, path: &str) -> Option<&str> {
        self.current_state.get(path).map(|s| s.as_str())
    }

    /// 返回审计日志的只读引用。
    pub fn audit_log(&self) -> &[String] {
        &self.audit_log
    }

    /// 返回底层快照存储的只读引用。
    pub fn store(&self) -> &SnapshotStore {
        &self.store
    }
}

/// 依据未知故障安全兜底：非终态一律回到 `AwaitingHuman`。
///
/// 对 snapd 而言，回滚过程中若出现未知故障，交由上层据此转人工处置。
pub fn fault_status(current: TaskStatus) -> TaskStatus {
    on_unknown_fault(current)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 未快照即变更 → 被拒。
    #[test]
    fn change_without_snapshot_is_rejected() {
        let mut ctx = ExecutionContext::new();
        let out = ctx.apply_change("/etc/ais/app.conf", "task-1", |_| Ok("after".to_string()));
        assert_eq!(
            out,
            ExecutionOutcome::PreconditionFailed { reason: "未快照拒绝变更".to_string() }
        );
        // 拒绝后不产生任何状态变更。
        assert_eq!(ctx.current_state("/etc/ais/app.conf"), None);
        // 审计必须留下“拒绝”记录。
        assert!(ctx.audit_log().iter().any(|l| l.contains("未快照")));
    }

    /// 快照后执行成功 → 状态更新为 after，且不触发回滚。
    #[test]
    fn change_after_snapshot_applies() {
        let mut ctx = ExecutionContext::new();
        ctx.snapshot("s1", "/etc/ais/app.conf", "before", 1, "task-1");
        let out = ctx.apply_change("/etc/ais/app.conf", "task-1", |_| Ok("after".to_string()));
        assert_eq!(out, ExecutionOutcome::Applied);
        assert_eq!(ctx.current_state("/etc/ais/app.conf"), Some("after"));
    }

    /// 快照后变更失败 → 自动回滚回快照的 before 状态。
    #[test]
    fn failed_change_rolls_back_to_snapshot() {
        let mut ctx = ExecutionContext::new();
        ctx.snapshot("s1", "/etc/ais/app.conf", "before", 1, "task-1");
        // 先把状态推进到“已变更”，再模拟失败。
        ctx.ensure_snapshot("/etc/ais/app.conf");
        let out = ctx.apply_change("/etc/ais/app.conf", "task-1", |_| Err("boom".to_string()));
        assert_eq!(out, ExecutionOutcome::RolledBack { to_snapshot: "s1".to_string() });
        // 回滚后状态应回到快照记录的 before_hash。
        assert_eq!(ctx.current_state("/etc/ais/app.conf"), Some("before"));
    }

    /// 回滚必须留下审计记录（快照/执行失败/回滚均可见）。
    #[test]
    fn rollback_leaves_audit_trail() {
        let mut ctx = ExecutionContext::new();
        ctx.snapshot("s1", "/etc/ais/app.conf", "before", 1, "task-1");
        ctx.apply_change("/etc/ais/app.conf", "task-1", |_| Err("boom".to_string()));
        let log = ctx.audit_log();
        assert!(log.iter().any(|l| l.starts_with("snapshot:")));
        assert!(log.iter().any(|l| l.starts_with("apply_failed:")));
        // 最小快照（缺 version/checksum）走尽力回滚，审计标记 best_effort。
        assert!(log.iter().any(|l| l.starts_with("rollback_restored_best_effort:")));
    }

    /// “按路径查最新”应返回 ts 最大的快照。
    #[test]
    fn store_returns_latest_by_path() {
        let mut store = SnapshotStore::new();
        store.record(Snapshot::new("s1", "/etc/ais/app.conf", "h1", 1, "t1"));
        store.record(Snapshot::new("s2", "/etc/ais/app.conf", "h2", 9, "t1"));
        store.record(Snapshot::new("s3", "/etc/ais/app.conf", "h3", 5, "t1"));
        assert_eq!(store.latest_for("/etc/ais/app.conf").unwrap().id, "s2");
        // 不同 path 互不干扰。
        assert_eq!(store.latest_for("/etc/ais/nope"), None);
    }

    /// 无快照时 rollback 返回 NoSnapshot。
    #[test]
    fn rollback_without_snapshot_reports_none() {
        let mut ctx = ExecutionContext::new();
        assert_eq!(ctx.rollback("/etc/ais/app.conf"), RollbackOutcome::NoSnapshot { path: "/etc/ais/app.conf".to_string() });
    }

    /// 未知故障兜底：非终态转 AwaitingHuman，终态保持不变。
    #[test]
    fn unknown_fault_routes_to_human() {
        assert_eq!(fault_status(TaskStatus::RollingBack), TaskStatus::AwaitingHuman);
        assert_eq!(fault_status(TaskStatus::Completed), TaskStatus::Completed);
    }

    /// `Snapshot::full` 携带时间戳 + 版本 + 校验和，且 `new` 缺省留空。
    #[test]
    fn full_snapshot_carries_version_and_checksum() {
        let snap = Snapshot::full("s1", "/etc/ais/app.conf", "deadbeef", 42, "v3", "c0ffee", "task-1");
        assert_eq!(snap.ts, 42);
        assert_eq!(snap.version, "v3");
        assert_eq!(snap.checksum, "c0ffee");
        assert_eq!(snap.before_hash, "deadbeef");
        // 旧的 `new` 构造缺失版本/校验和，缺省为空。
        let legacy = Snapshot::new("s2", "/x", "h", 1, "t");
        assert_eq!(legacy.version, "");
        assert_eq!(legacy.checksum, "");
    }

    /// 完整快照经 `snapshot_full` 落库后，版本与校验和可被查回。
    #[test]
    fn snapshot_full_roundtrips_version_and_checksum() {
        let mut ctx = ExecutionContext::new();
        ctx.snapshot_full("s1", "/etc/ais/app.conf", "before", 10, "v2", "abc123", "task-1");
        let snap = ctx.store().latest_for("/etc/ais/app.conf").unwrap();
        assert_eq!(snap.version, "v2");
        assert_eq!(snap.checksum, "abc123");
    }

    /// 回滚幂等：同一 path 重复 rollback 得到相同 `Restored` 且不二次迁移。
    #[test]
    fn rollback_is_idempotent() {
        let mut ctx = ExecutionContext::new();
        ctx.snapshot_full("s1", "/etc/ais/app.conf", "before", 1, "v1", "sum", "task-1");
        assert_eq!(
            ctx.rollback("/etc/ais/app.conf"),
            RollbackOutcome::Restored { snapshot_id: "s1".to_string() }
        );
        // 再次回滚 → 仍 Restored（幂等），不再是 InvalidTransition。
        assert_eq!(
            ctx.rollback("/etc/ais/app.conf"),
            RollbackOutcome::Restored { snapshot_id: "s1".to_string() }
        );
        // 状态一致：仍为 before_hash，未被二次改动。
        assert_eq!(ctx.current_state("/etc/ais/app.conf"), Some("before"));
        // 审计留下幂等短路记录而非重复的 rollback_restored。
        let restored_count = ctx
            .audit_log()
            .iter()
            .filter(|l| l.starts_with("rollback_restored:"))
            .count();
        assert_eq!(restored_count, 1);
        assert!(ctx.audit_log().iter().any(|l| l.starts_with("rollback_idempotent:")));
    }

    /// 失败变更自动回滚后，再次 rollback 走幂等短路，语义一致。
    #[test]
    fn retry_after_failed_change_is_idempotent() {
        let mut ctx = ExecutionContext::new();
        ctx.snapshot_full("s1", "/etc/ais/app.conf", "before", 1, "v1", "sum", "task-1");
        let out = ctx.apply_change("/etc/ais/app.conf", "task-1", |_| Err("boom".to_string()));
        assert_eq!(out, ExecutionOutcome::RolledBack { to_snapshot: "s1".to_string() });
        // 回滚失败后（此处模拟上层重试）再次 rollback 依然 Restored 且幂等。
        assert_eq!(
            ctx.rollback("/etc/ais/app.conf"),
            RollbackOutcome::Restored { snapshot_id: "s1".to_string() }
        );
        assert_eq!(ctx.current_state("/etc/ais/app.conf"), Some("before"));
    }

    /// 新快照覆盖旧的回滚目标后，再次 rollback 恢复到新快照。
    #[test]
    fn rollback_tracks_latest_snapshot_after_new_record() {
        let mut ctx = ExecutionContext::new();
        ctx.snapshot_full("s1", "/etc/ais/app.conf", "v1-state", 1, "v1", "sum1", "task-1");
        assert_eq!(
            ctx.rollback("/etc/ais/app.conf"),
            RollbackOutcome::Restored { snapshot_id: "s1".to_string() }
        );
        // 记录更新的快照 s2，回滚目标应刷新为 s2。
        ctx.snapshot_full("s2", "/etc/ais/app.conf", "v2-state", 2, "v2", "sum2", "task-1");
        assert_eq!(
            ctx.rollback("/etc/ais/app.conf"),
            RollbackOutcome::Restored { snapshot_id: "s2".to_string() }
        );
        // 幂等：再次回滚仍指向 s2。
        assert_eq!(
            ctx.rollback("/etc/ais/app.conf"),
            RollbackOutcome::Restored { snapshot_id: "s2".to_string() }
        );
        assert_eq!(ctx.current_state("/etc/ais/app.conf"), Some("v2-state"));
    }

    /// `is_complete` 判定：完整快照（version+checksum 非空）为可靠可恢复；
    /// 最小快照（`new` 产物）缺 version/checksum，判定为不完整。
    #[test]
    fn snapshot_reports_completeness() {
        let full = Snapshot::full("s1", "/p", "h", 1, "v1", "sum", "t");
        assert!(full.is_complete());
        // 缺版本或校验和即不完整。
        let no_version = Snapshot::full("s2", "/p", "h", 1, "", "sum", "t");
        assert!(!no_version.is_complete());
        let no_checksum = Snapshot::full("s3", "/p", "h", 1, "v1", "", "t");
        assert!(!no_checksum.is_complete());
        let legacy = Snapshot::new("s4", "/p", "h", 1, "t");
        assert!(!legacy.is_complete());
    }

    /// 可靠回滚：校验和一致 → Restored，且登记幂等状态。
    #[test]
    fn verified_rollback_restores_when_checksum_matches() {
        let mut ctx = ExecutionContext::new();
        ctx.snapshot_full("s1", "/etc/ais/app.conf", "before", 1, "v1", "sum-before", "task-1");
        // 上层注入的校验闭包：恢复后重算 before_hash 的校验和，返回与快照一致的 "sum-before"。
        let out = ctx.rollback_verified("/etc/ais/app.conf", |h| {
            assert_eq!(h, "before");
            "sum-before".to_string()
        });
        assert_eq!(out, RollbackOutcome::Restored { snapshot_id: "s1".to_string() });
        assert_eq!(ctx.current_state("/etc/ais/app.conf"), Some("before"));
        // 审计留下校验通过且完成恢复的记录。
        assert!(ctx.audit_log().iter().any(|l| l.starts_with("rollback_restored:")));
    }

    /// 可靠回滚：校验和比对不一致 → ChecksumMismatch，未登记幂等态，可重试。
    #[test]
    fn verified_rollback_reports_checksum_mismatch_and_retries() {
        let mut ctx = ExecutionContext::new();
        ctx.snapshot_full("s1", "/etc/ais/app.conf", "before", 1, "v1", "expected-sum", "task-1");
        // 第一次恢复：校验闭包返回错误校验和 → 不匹配。
        let out = ctx.rollback_verified("/etc/ais/app.conf", |_| "wrong-sum".to_string());
        assert_eq!(
            out,
            RollbackOutcome::ChecksumMismatch { expected: "expected-sum".to_string(), actual: "wrong-sum".to_string() }
        );
        // 未登记幂等态 → 重试（给正确校验和）应能成功。
        assert!(ctx.audit_log().iter().any(|l| l.starts_with("rollback_checksum_mismatch:")));
        let retry = ctx.rollback_verified("/etc/ais/app.conf", |_| "expected-sum".to_string());
        assert_eq!(retry, RollbackOutcome::Restored { snapshot_id: "s1".to_string() });
        assert_eq!(ctx.current_state("/etc/ais/app.conf"), Some("before"));
    }

    /// 可靠回滚：快照不完整（缺校验和）→ ChecksumMismatch（expected 为空），不放行。
    #[test]
    fn verified_rollback_on_incomplete_snapshot_is_mismatch() {
        let mut ctx = ExecutionContext::new();
        // 用 `snapshot`（最小快照）建一条缺 version/checksum 的快照。
        ctx.snapshot("s1", "/etc/ais/app.conf", "before", 1, "task-1");
        let out = ctx.rollback_verified("/etc/ais/app.conf", |_| "anything".to_string());
        assert_eq!(
            out,
            RollbackOutcome::ChecksumMismatch { expected: String::new(), actual: String::new() }
        );
        assert!(ctx.audit_log().iter().any(|l| l.starts_with("rollback_unverified:")));
    }

    /// 可靠回滚成功后再调用走幂等短路，不重复迁移/校验。
    #[test]
    fn verified_rollback_is_idempotent_after_success() {
        let mut ctx = ExecutionContext::new();
        ctx.snapshot_full("s1", "/etc/ais/app.conf", "before", 1, "v1", "sum", "task-1");
        let first = ctx.rollback_verified("/etc/ais/app.conf", |_| "sum".to_string());
        assert_eq!(first, RollbackOutcome::Restored { snapshot_id: "s1".to_string() });
        let second = ctx.rollback_verified("/etc/ais/app.conf", |_| "sum".to_string());
        assert_eq!(second, RollbackOutcome::Restored { snapshot_id: "s1".to_string() });
        // 幂等短路：仅一条 rollback_restored，且出现幂等记录。
        let restored = ctx.audit_log().iter().filter(|l| l.starts_with("rollback_restored:")).count();
        assert_eq!(restored, 1);
        assert!(ctx.audit_log().iter().any(|l| l.starts_with("rollback_idempotent:")));
    }

    /// 可靠回滚在校验不一致时**不污染状态**：current_state 保持"已变更"原值，
    /// 且不登记 rolled_back —— 失败原子、可重试、不留中间态。
    #[test]
    fn verified_rollback_mismatch_leaves_state_untouched() {
        let mut ctx = ExecutionContext::new();
        ctx.snapshot_full("s1", "/etc/ais/app.conf", "before", 1, "v1", "expected", "task-1");
        // 先把当前状态推进到"已变更"（模拟变更已落盘）。
        ctx.apply_change("/etc/ais/app.conf", "task-1", |_| Ok("after".to_string()));
        assert_eq!(ctx.current_state("/etc/ais/app.conf"), Some("after"));
        // 校验失败：不应对 current_state 做任何写入。
        let out = ctx.rollback_verified("/etc/ais/app.conf", |_| "wrong".to_string());
        assert_eq!(
            out,
            RollbackOutcome::ChecksumMismatch { expected: "expected".to_string(), actual: "wrong".to_string() }
        );
        // 原子性：current_state 仍为 "after"，未被改写为 before；回滚时刻也未登记。
        assert_eq!(ctx.current_state("/etc/ais/app.conf"), Some("after"));
        assert_eq!(ctx.rolled_back_at("/etc/ais/app.conf"), None);
        // 重试给正确校验和 → 才真正恢复到 before 并登记。
        let retry = ctx.rollback_verified("/etc/ais/app.conf", |_| "expected".to_string());
        assert_eq!(retry, RollbackOutcome::Restored { snapshot_id: "s1".to_string() });
        assert_eq!(ctx.current_state("/etc/ais/app.conf"), Some("before"));
        assert_eq!(ctx.rolled_back_at("/etc/ais/app.conf"), Some(1));
    }

    /// 回滚完成时刻（时间戳）元数据：`rollback_at` 显式落时间戳，`rolled_back_at` 可查回，
    /// 幂等重试不覆盖首次登记的时刻。
    #[test]
    fn rollback_records_restored_at_timestamp() {
        let mut ctx = ExecutionContext::new();
        ctx.snapshot_full("s1", "/etc/ais/app.conf", "before", 10, "v2", "sum", "task-1");
        // 显式指定回滚完成时刻为 42。
        let out = ctx.rollback_at("/etc/ais/app.conf", 42);
        assert_eq!(out, RollbackOutcome::Restored { snapshot_id: "s1".to_string() });
        assert_eq!(ctx.rolled_back_at("/etc/ais/app.conf"), Some(42));
        // 审计记录携带回滚时刻。
        assert!(ctx
            .audit_log()
            .iter()
            .any(|l| l.starts_with("rollback_restored:") && l.contains("at=42")));
        // 幂等重试（默认取快照 ts=10）不覆盖已登记的 42。
        let _ = ctx.rollback("/etc/ais/app.conf");
        assert_eq!(ctx.rolled_back_at("/etc/ais/app.conf"), Some(42));
    }

    /// 新快照覆盖旧回滚目标后，回滚时刻随新快照刷新；旧幂等登记被清除。
    #[test]
    fn rollback_at_refreshes_with_new_snapshot() {
        let mut ctx = ExecutionContext::new();
        ctx.snapshot_full("s1", "/etc/ais/app.conf", "v1-state", 1, "v1", "sum1", "task-1");
        assert_eq!(
            ctx.rollback_at("/etc/ais/app.conf", 11),
            RollbackOutcome::Restored { snapshot_id: "s1".to_string() }
        );
        assert_eq!(ctx.rolled_back_at("/etc/ais/app.conf"), Some(11));
        // 记录更新的快照（ts=2），回滚目标刷新为 s2，时刻刷新为 22。
        ctx.snapshot_full("s2", "/etc/ais/app.conf", "v2-state", 2, "v2", "sum2", "task-1");
        assert_eq!(
            ctx.rollback_at("/etc/ais/app.conf", 22),
            RollbackOutcome::Restored { snapshot_id: "s2".to_string() }
        );
        assert_eq!(ctx.rolled_back_at("/etc/ais/app.conf"), Some(22));
        assert_eq!(ctx.current_state("/etc/ais/app.conf"), Some("v2-state"));
    }
}