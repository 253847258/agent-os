//! ais-otad：镜像级 OTA（A/B 双槽位 + 校验和 + 原子切换 + 失败回滚）纯逻辑层。
//!
//! 本模块只负责 OTA 的可测纯逻辑，把**原子更新语义**做成可注入接口，不接真实
//! 网络/系统调用：
//!
//! - 物理槽位与运行角色解耦：物理 A/B 槽是 `SlotId::A/B` 的纯标识，槽上的运行
//!   角色是 `SlotRole`（`Active`/`Standby`/`Booting`/`Failed`）。一次 OTA 只改变
//!   “角色快照”这一条记录（指针切换），不搬动任何镜像数据。
//! - 校验和（checksum）：`verify` 阶段用签名（占位）+ SHA-256 匹配 + 槽位约束校验
//!   清单；`stage` 时把期望哈希绑定到待写槽，`activate` 前通过可注入的 [`Checksum`]
//!   复核算子**重算**待写槽实际内容哈希并比对，保证切槽前内容未被篡改、且与清单
//!   一致。
//! - 写新 slot：先把新镜像“写入”Standby 物理槽（staging 隔离），旧 Active 全程
//!   可运行，写入失败只影响待写槽。
//! - 原子切换指针：`activate` 通过一次原子 `store.write` 把 `active_slot` 指针切到
//!   新槽，并把新槽置为 `Booting`（引导尝试期），同时持久化一个非易失的 boot
//!   尝试标记（`tried_boot` + `boot_attempts`），供掉电/重启后判断是否需要回滚。
//! - 失败回滚：升级成功前若引导失败，逆向切回旧 Active，并把新槽标 `Failed`；旧
//!   槽的镜像内容从未被覆盖，因此回滚是纯指针切回，天然可回退。
//!
//! # 原子更新语义（M3 强化）
//!
//! dual-slot 原子更新的本质是：**旧槽始终是完整可回退的状态**。新镜像先写进
//! Standby 槽（隔离暂存），校验通过后通过一次原子“指针切换”把 Standby 提为
//! Active；切换前旧 Active 保持不变，因此切换失败时系统仍能从旧 Active 启动。
//!
//! 为表达这一语义，引擎把“槽位状态”抽象为可注入的 [`SlotStore`] trait；引擎通过
//! 它读写两条槽的持久状态，而不直接持有可变字段。真实实现落到分区表 / boot 标志
//! 位（如 eMMC boot 分区 / GPT 属性位），测试注入内存实现。
//!
//! 流程：`verify` → `stage` → `activate`（校验和复核 + 切槽）→ `confirm_boot`
//! （引导成功落定）；任何失败走 `rollback`（未切槽）或 `rollback_boot_failure`
//! （已切槽，逆向恢复旧 Active）。

pub mod rpc;

use core::fmt;
use serde::{Deserialize, Serialize};

/// 物理槽位标识：A/B 两枚物理分区，是纯标识而非运行状态。
///
/// 它与 [`SlotRole`]（运行角色）正交：一次 OTA 只在两条物理槽之间轮转角色，
/// 不改变物理槽本身。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum SlotId {
    /// 物理 A 槽。
    A,
    /// 物理 B 槽。
    B,
}

impl SlotId {
    /// 另一枚物理槽。
    pub fn other(self) -> SlotId {
        match self {
            SlotId::A => SlotId::B,
            SlotId::B => SlotId::A,
        }
    }
}

/// 槽位运行角色（区别于物理槽）。
///
/// A/B 双分区里一次只有一枚是 `Active`（正在运行），另一枚 `Standby`（待写入）。
/// `Booting` 表示该槽已切为当前启动目标、处于引导尝试期；`Failed` 表示该槽校验
/// 或启动失败、禁止再被选为待写槽，需人工恢复。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SlotRole {
    Active,
    Standby,
    Booting,
    Failed,
}

/// 兼容旧命名：`Slot` 现等价于物理槽 [`SlotId`]。
///
/// 保留 `Slot` 别名只是为了让既有调用方（清单里的 `from_slot`/`to_slot`）不破，但
/// 语义上它是**物理槽**，运行角色请用 [`SlotRole`]。后续版本将移除该别名。
pub type Slot = SlotId;

/// 一次 OTA 的更新清单。
///
/// - `version`：目标版本号。
/// - `sha256`：目标镜像的 SHA-256（十六进制小写字符串）。
/// - `signature`：镜像签名（占位校验只用长度）。
/// - `from_slot`：源物理槽（升级来源，必须是当前 Active）。
/// - `to_slot`：写入的目标物理槽（必须是当前 Standby）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateManifest {
    pub version: String,
    pub sha256: String,
    pub signature: String,
    pub from_slot: Slot,
    pub to_slot: Slot,
}

/// 升级结果/当前阶段。
///
/// 流程：`verify` → `stage` → `activate`（切槽）→ `confirm_boot`（落定），或失败
/// `rollback`/`rollback_boot_failure` 回原 Active。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum UpgradeState {
    /// 尚未开始。
    Idle,
    /// 清单已通过校验。
    Verified,
    /// 镜像已写入目标槽（staged）。
    Staged,
    /// 已切换目标槽为 Active（原 Active 降 Standby），等待引导确认。
    Activated,
    /// 新 Active 引导成功，升级落定。
    Booted,
    /// 升级失败，已回滚到原 Active 槽。
    RolledBack,
}

/// 槽位状态的持久化快照。
///
/// 引擎通过 [`SlotStore`] 读写该快照，从而把“指针”与“镜像内容”解耦——切换槽位
/// 只改这一条记录，不移动任何镜像数据。
///
/// 除 `active`/`standby` 两枚运行角色外，快照还包含**非易失的 boot 尝试标记**：
///
/// - `tried_boot`：本次已切换的槽是否已经开始过 boot（`confirm_boot` 会置真）。
///   掉电/重启后据此判断新 Active 是否“从未成功引导过”，从而决定是否回滚。
/// - `boot_attempts`：已累计的引导尝试次数（单调递增，用于引导看门狗限次）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlotStates {
    /// 当前运行（Active）的物理槽。
    pub active: SlotId,
    /// 待写入（Standby）的物理槽。
    pub standby: SlotId,
    /// 被标记为 Failed 的物理槽（引导失败后置位；`None` 表示无失败槽）。
    pub failed: Option<SlotId>,
    /// 当前 Active 槽是否已成功引导过（非易失）。
    pub tried_boot: bool,
    /// 累计引导尝试次数（非易失，单调递增）。
    pub boot_attempts: u32,
}

/// 槽位状态的持久化接口（可注入，测试用内存实现，生产落到分区标志）。
///
/// `write` 必须是原子的：要么完整落盘新快照，要么保持旧值（如幂等写标志块 / eMMC
/// boot 分区标志 / GPT 属性位）。这是 dual-slot 原子切换的落点——一次 `write` 同时
/// 更新 `active` 指针与 `tried_boot` 标记，不存在“半切换”的中间态。
pub trait SlotStore {
    /// 读取当前槽位状态快照。
    fn read(&self) -> SlotStates;
    /// 原子写入新的槽位状态快照。
    ///
    /// 返回 `Err(StoreError)` 表示本次原子落盘失败、旧快照保持不变，调用方（引擎）
    /// 据此保持状态机原位，不推进也不清除 staged 绑定。
    fn write(&mut self, states: SlotStates) -> Result<(), StoreError>;
}

/// 阶段信息：引擎当前升级阶段与已 staged 目标内容（内存态）。
#[derive(Debug, Clone, PartialEq, Eq)]
struct Stage {
    /// 状态机所处阶段。
    state: UpgradeState,
    /// 已 staged 的目标物理槽（校验通过并绑定哈希后的待写槽）。
    staged_slot: Option<SlotId>,
    /// 已 staged 内容的期望 SHA-256（与清单一致）。
    staged_sha256: Option<String>,
}

/// 升级引擎：持有 A/B 两槽的可注入持久化后端，走 verity→stage→activate→confirm
/// 状态机，并在任何失败时保持旧 Active 可回退。
pub struct Otad<S: SlotStore> {
    store: S,
    /// 校验和复核算子（切槽前重算待写槽内容哈希，防写入后篡改）。
    checksum: Box<dyn Checksum>,
    stage: Stage,
}

impl<S: SlotStore> fmt::Debug for Otad<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // 复核算子是 trait object，无法派生 Debug；只打印状态机与后端类型名。
        f.debug_struct("Otad")
            .field("stage_state", &self.stage.state)
            .field("staged_slot", &self.stage.staged_slot)
            .finish_non_exhaustive()
    }
}

/// 签名占位校验的最小长度（字节数）。
pub const MIN_SIGNATURE_LEN: usize = 16;

/// 持久化后端错误：`SlotStore::write` 无法原子落盘时返回，引擎据此保持旧快照、
/// 不推进状态机（不产生“半切换”）。
///
/// 与 [`VerifyError`]（校验/状态机拒绝）正交：`VerifyError` 是“不该做”，
/// `StoreError` 是“做不成”（后端故障，旧状态保留）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoreError;

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "槽位状态持久化失败（原子写未落盘）")
    }
}

impl core::error::Error for StoreError {}

/// 校验和复核算子（可注入）：读取物理槽**实际镜像内容**并重算 SHA-256。
///
/// trait 带 `Send + Sync`：引擎（含校验和算子）会被 RPC 服务端放进 `Arc<Mutex<_>>`
/// 跨线程持有，算子必须是线程安全对象。
///
/// 这是 dual-slot 原子更新“写新槽 → 复核内容 → 切指针”链条里防篡改的关键落点：
/// 引擎在 `stage` 时把清单期望哈希绑定到待写槽，`activate` 切槽前调用本算子重算
/// 待写槽的真实内容哈希，与期望比对一致才允许切换。真实实现应读取该物理槽分区的
/// 镜像字节流计算 SHA-256；测试注入内存映射以模拟“写后内容被篡改”。
pub trait Checksum: Send + Sync {
    /// 重算给定物理槽当前镜像内容的 SHA-256（十六进制小写字符串）。
    ///
    /// 返回 `None` 表示该槽尚无可用镜像内容（例如从未被写过），调用方应视作复核
    /// 失败（不允许切换到空槽）。
    fn checksum(&self, slot: SlotId) -> Option<String>;
}

/// 无镜像内容的常量后端：任何槽都“无内容”，用于校验和复核必须失败的用例。
///
/// 真实系统中不存在“无内容还允许切换”的空槽，此实现主要作测试哨兵。
#[derive(Debug, Clone, Copy, Default)]
pub struct EmptyChecksum;

impl Checksum for EmptyChecksum {
    fn checksum(&self, _slot: SlotId) -> Option<String> {
        None
    }
}

/// 校验/状态机错误（用于把拒绝原因区分清楚）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VerifyError {
    /// 签名为空或长度不足（占位校验阈值 16 字节）。
    InvalidSignature,
    /// SHA-256 与预期不匹配。
    HashMismatch,
    /// 目标槽是 Active，不允许直接写入。
    TargetSlotIsActive,
    /// 源槽与目标槽相同，升级无意义。
    SlotsIdentical,
    /// 源槽不是当前 Active（清单与现场状态不一致）。
    SourceNotActive,
    /// 写入目标槽后内容校验和复核失败（疑似被篡改）。
    StagedChecksumError,
    /// 当前阶段不允许执行该操作（状态机顺序约束）。
    IllegalState,
}

impl core::fmt::Display for VerifyError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let msg = match self {
            VerifyError::InvalidSignature => "签名无效（过短或为空）",
            VerifyError::HashMismatch => "镜像哈希与清单不匹配",
            VerifyError::TargetSlotIsActive => "目标槽是 Active，禁止写入",
            VerifyError::SlotsIdentical => "源槽与目标槽相同",
            VerifyError::SourceNotActive => "源槽不是当前 Active，清单与现场不一致",
            VerifyError::StagedChecksumError => "暂存镜像校验和复核失败",
            VerifyError::IllegalState => "当前阶段不允许该操作",
        };
        write!(f, "{msg}")
    }
}

impl core::error::Error for VerifyError {}

impl SlotStates {
    /// 构造一个初始快照：`active` 槽 Active、另一枚 Standby、无失败槽、尚未引导尝试。
    pub fn initial(active: SlotId) -> Self {
        SlotStates {
            active,
            standby: active.other(),
            failed: None,
            tried_boot: false,
            boot_attempts: 0,
        }
    }

    /// 该物理槽当前的运行角色。
    ///
    /// 优先级：`Failed`（失败标记）最高——即使该槽仍被 `standby` 指针指向，只要被
    /// 标记为失败，就报告 `Failed` 以禁止再被选为待写槽，需人工重镜像恢复。
    pub fn role_of(&self, slot: SlotId) -> SlotRole {
        if self.failed == Some(slot) {
            SlotRole::Failed
        } else if slot == self.active {
            SlotRole::Active
        } else if slot == self.standby {
            SlotRole::Standby
        } else {
            SlotRole::Failed
        }
    }

    /// 校验快照自洽：active 与 standby 必须指向两枚不同物理槽，且 failed 槽不得与
    /// active 相同（一台系统至少要有一个可运行的 Active）。
    pub fn is_consistent(&self) -> bool {
        self.active != self.standby && self.failed != Some(self.active)
    }
}

impl<S: SlotStore> Otad<S> {
    /// 以给定后端构造引擎；`active`/`standby` 两槽必须是互斥的两枚物理槽。
    ///
    /// 校验和复核算子默认 [`EmptyChecksum`]（无镜像内容，复核必失败），真实实现须
    /// 通过 [`Self::with_checksum`] 注入读分区算子的校验和。
    pub fn new(store: S) -> Self {
        Otad {
            store,
            checksum: Box::new(EmptyChecksum),
            stage: Stage { state: UpgradeState::Idle, staged_slot: None, staged_sha256: None },
        }
    }

    /// 注入校验和复核算子（读取物理槽镜像内容重算 SHA-256）。
    pub fn with_checksum(mut self, checksum: impl Checksum + 'static) -> Self {
        self.checksum = Box::new(checksum);
        self
    }

    /// 从“当前 Active 物理槽”推演出另一枚物理槽，得到待写槽。
    ///
    /// A/B 系统里非 Active 槽即 Standby。此方法对任意物理槽都成立（不存在
    /// `Booting`/`Failed` 这样的“角色”作为槽位），因此永不返回 `None`。
    pub fn standby_of(active: Slot) -> SlotId {
        active.other()
    }

    /// 当前升级阶段（只读）。
    pub fn state(&self) -> &UpgradeState {
        &self.stage.state
    }

    /// 当前槽位状态快照（只读）。
    pub fn snapshot(&self) -> SlotStates {
        self.store.read()
    }

    /// 校验阶段（verify）：校验清单合法且目标槽可写。
    ///
    /// 顺序：签名 → 哈希 → 槽位约束（目标非 Active、源槽非相同、源槽是当前 Active）。
    /// 任一失败返回 `Err`，成功则状态进入 `Verified`。此阶段不写入任何槽位。
    pub fn verify(&mut self, manifest: &UpdateManifest, actual_sha256: &str) -> Result<(), VerifyError> {
        verify_manifest(manifest, actual_sha256)?;
        // 清单的源槽必须与现场 active 一致，否则拒绝（防止拿错环境的清单升级）。
        let states = self.store.read();
        if manifest.from_slot != states.active {
            return Err(VerifyError::SourceNotActive);
        }
        self.stage.state = UpgradeState::Verified;
        Ok(())
    }

    /// 暂存阶段（stage）：把镜像“写入”目标槽，并绑定期望哈希供切槽前复核。
    ///
    /// 必须在 `Verified` 之后。写目标槽（Standby）是非破坏性的：旧 Active 全程
    /// 可运行，失败只影响待写槽。成功后状态进入 `Staged`，并记录待写槽与其期望
    /// SHA-256，供 `activate` 切槽前做二次校验和复核。
    pub fn stage(&mut self, manifest: &UpdateManifest) -> Result<(), VerifyError> {
        self.ensure_state(&UpgradeState::Verified)?;
        let states = self.store.read();
        // 目标槽必须是当前 standby；否则说明清单与引擎状态不一致。
        if manifest.to_slot != states.standby {
            return Err(VerifyError::TargetSlotIsActive);
        }
        // 目标槽不得是已标 Failed 的槽（需先人工重镜像清除失败标记）。
        if states.failed == Some(manifest.to_slot) {
            return Err(VerifyError::TargetSlotIsActive);
        }
        // 绑定期望哈希：把清单哈希记入 staged，切槽前复核内容未被篡改。
        self.stage.staged_slot = Some(manifest.to_slot);
        self.stage.staged_sha256 = Some(manifest.sha256.clone());
        self.stage.state = UpgradeState::Staged;
        Ok(())
    }

    /// 激活阶段（activate）：**原子切槽**，把目标槽置为 Active（`Booting` 尝试期），
    /// 原 Active 降 Standby，并持久化 `tried_boot = false` + `boot_attempts + 1`。
    ///
    /// 必须在 `Staged` 之后。切槽前先对暂存内容做**校验和复核**（用注入的复核算子
    /// 读取待写槽实际哈希，与 staged 期望哈希比对），防止写入后内容被篡改；复核
    /// 失败返回 [`VerifyError::StagedChecksumError`] 且**不切换指针**。
    ///
    /// 切槽是一次原子写：`active` 指针 + `tried_boot` 标记 + `boot_attempts` 在同一条
    /// 快照中一并落盘，不存在“半切换”状态。旧 Active 的镜像内容未被覆盖，因此一旦
    /// 后续引导失败仍可原样回退。
    pub fn activate(&mut self, manifest: &UpdateManifest) -> Result<(), VerifyError> {
        self.ensure_state(&UpgradeState::Staged)?;
        let states = self.store.read();
        if manifest.to_slot != states.standby {
            return Err(VerifyError::TargetSlotIsActive);
        }

        // 校验和复核：待写槽内容的实际哈希必须等于 staged 时期望哈希（防止写入后
        // 内容被篡改）。注入的复核算子读取待写槽真实镜像字节流重算 SHA-256 后比对。
        let expected = match self.stage.staged_sha256.clone() {
            Some(h) => h,
            // 状态机被误用时（已进入 Staged 却缺失 staged 绑定）——防御性拒绝而非 panic。
            None => return Err(VerifyError::IllegalState),
        };
        if let Err(e) = self.recheck_checksum(manifest.to_slot, &expected) {
            return Err(e);
        }

        // 原子切换指针：目标槽升 Active（Booting 尝试期），旧 Active 降 Standby。
        let old_active = states.active;
        let new_active = manifest.to_slot;
        let next = SlotStates {
            active: new_active,
            standby: old_active,
            failed: None,
            tried_boot: false, // 尚未引导确认，掉电后据此回滚
            boot_attempts: states.boot_attempts.saturating_add(1),
        };
        // 原子落盘失败时保持旧快照、状态机不推进；staged 绑定原样保留，可重试。
        if self.store.write(next).is_err() {
            return Err(VerifyError::IllegalState);
        }

        // 清空 staged 绑定，进入“等待引导确认”态。
        self.stage.staged_slot = None;
        self.stage.staged_sha256 = None;
        self.stage.state = UpgradeState::Activated;
        Ok(())
    }

    /// 引导确认（confirm_boot）：新 Active 引导成功，落定为稳定 `Active`。
    ///
    /// 只能在 `Activated` 之后调用。成功后持久化 `tried_boot = true`（非易失），
    /// 并锁定完成态 `Booted`，避免后续误回滚。
    pub fn confirm_boot(&mut self) -> Result<(), VerifyError> {
        self.ensure_state(&UpgradeState::Activated)?;
        let mut states = self.store.read();
        // 引导成功：置已引导标记为真（掉电后不再回滚）。
        states.tried_boot = true;
        if self.store.write(states).is_err() {
            return Err(VerifyError::IllegalState);
        }
        self.stage.state = UpgradeState::Booted;
        Ok(())
    }

    /// 引导失败自动回滚（rollback_boot_failure）：恢复原 Active，新槽标 `Failed`。
    ///
    /// 旧 Active 的镜像内容从未被覆盖，因此回滚是纯指针切回，不涉及镜像搬运。
    /// 只能在发生过切槽（`Activated`）之后调用才有意义；通过持久化的 `tried_boot`/
    /// `active` 现场判据确认“确实切到了目标槽”，否则返回 [`VerifyError::IllegalState`]。
    pub fn rollback_boot_failure(&mut self, manifest: &UpdateManifest) -> Result<(), VerifyError> {
        self.ensure_state(&UpgradeState::Activated)?;
        let states = self.store.read();
        // 切换后 active == to_slot 且尚未成功引导；否则拒绝，避免污染从未升级的引擎。
        if states.active != manifest.to_slot {
            return Err(VerifyError::IllegalState);
        }
        // 若已成功引导（tried_boot），不应走“引导失败”回滚——应走完整降级流程。
        if states.tried_boot {
            return Err(VerifyError::IllegalState);
        }
        let rolled_back_active = states.standby; // 原 Active
        // 回滚后：active 恢复原 Active；standby 取“既非原 Active 也非失败槽”的一枚；
        // 失败槽（目标槽）标记为 Failed，禁止再被选为待写槽，需人工重镜像恢复。
        let failed_slot = manifest.to_slot;
        let next = SlotStates {
            active: rolled_back_active,
            standby: rolled_back_active.other(),
            failed: Some(failed_slot),
            tried_boot: false,
            boot_attempts: states.boot_attempts,
        };
        if self.store.write(next).is_err() {
            return Err(VerifyError::IllegalState);
        }
        self.stage.state = UpgradeState::RolledBack;
        Ok(())
    }

    /// 回滚阶段（rollback）：升级尚未切槽时，丢弃已 staged 内容回到 `Verified`。
    ///
    /// 若还在 `Staged`/`Verified`，则只需丢弃待写槽绑定、状态退回 `Verified`，旧
    /// Active 全程未受影响。若已 `Activated`，请调用 [`Self::rollback_boot_failure`]。
    pub fn rollback(&mut self) -> Result<(), VerifyError> {
        match self.stage.state {
            UpgradeState::Staged => {
                // 丢弃已 staged 的 Standby 绑定：旧 Active 未动，Standby 内容可被下次覆盖。
                self.stage.staged_slot = None;
                self.stage.staged_sha256 = None;
                self.stage.state = UpgradeState::Verified;
                Ok(())
            }
            UpgradeState::Verified => Ok(()),
            UpgradeState::Idle => Err(VerifyError::IllegalState),
            UpgradeState::Activated | UpgradeState::Booted | UpgradeState::RolledBack => {
                Err(VerifyError::IllegalState)
            }
        }
    }

    fn ensure_state(&self, expected: &UpgradeState) -> Result<(), VerifyError> {
        if &self.stage.state == expected {
            Ok(())
        } else {
            Err(VerifyError::IllegalState)
        }
    }

    /// 切槽前的校验和复核：用注入的 [`Checksum`] 算子重算待写槽实际内容哈希并比对。
    ///
    /// 复核算子返回 `None`（无镜像内容）或重算哈希与期望不一致时返回
    /// [`VerifyError::StagedChecksumError`]，调用方（`activate`）不切换指针。
    fn recheck_checksum(&self, slot: SlotId, expected: &str) -> Result<(), VerifyError> {
        let recomputed = self.checksum.checksum(slot);
        if recomputed.as_deref().is_some_and(|actual| verify_hash(expected, actual).is_ok()) {
            Ok(())
        } else {
            Err(VerifyError::StagedChecksumError)
        }
    }
}

/// 校验更新清单（纯函数，不依赖引擎状态）。
///
/// - 签名长度 >= [`MIN_SIGNATURE_LEN`]（占位校验）。
/// - `sha256` 与 `actual_sha256` 相等。
/// - `to_slot` 不可为 Active（这里指不可与 `from_slot` 相同或语义上为当前 Active）。
/// - `from_slot`/`to_slot` 不可相同。
pub fn verify_manifest(manifest: &UpdateManifest, actual_sha256: &str) -> Result<(), VerifyError> {
    verify_signature(&manifest.signature)?;
    verify_hash(&manifest.sha256, actual_sha256)?;
    verify_slots(manifest)?;
    Ok(())
}

/// 签名占位校验：非空且长度 >= [`MIN_SIGNATURE_LEN`]。
pub fn verify_signature(signature: &str) -> Result<(), VerifyError> {
    // 占位：真实实现走 ed25519/ECDSA 公钥验签；此处按约定只做长度门槛。
    if signature.len() < MIN_SIGNATURE_LEN {
        return Err(VerifyError::InvalidSignature);
    }
    Ok(())
}

/// 哈希匹配：清单 sha256 必须与实际镜像计算结果一致（十六进制）。
///
/// SHA-256 十六进制字符串按小写严格比较；两侧都非空。空串视为无效。
pub fn verify_hash(expected: &str, actual: &str) -> Result<(), VerifyError> {
    if expected == actual && !expected.is_empty() {
        Ok(())
    } else {
        Err(VerifyError::HashMismatch)
    }
}

/// 槽位约束（纯函数）：目标槽不可与源槽相同，源/目标必须是两枚不同的物理槽。
///
/// 物理 A/B 槽里“Active/Standby”是运行角色而非槽位本身，因此这里只约束
/// “源 != 目标”与“两枚物理槽互异”；是否为目标槽是 Active 由引擎结合现场快照判断。
pub fn verify_slots(manifest: &UpdateManifest) -> Result<(), VerifyError> {
    if manifest.from_slot == manifest.to_slot {
        return Err(VerifyError::SlotsIdentical);
    }
    Ok(())
}

/// 便捷构造：跑完 verify → stage → activate 的完整成功升级，返回引擎终态。
///
/// 任一步失败即提前返回 `Err`（此时已执行到的阶段保留在引擎内）。
pub fn run_upgrade<S: SlotStore>(
    otad: &mut Otad<S>,
    manifest: &UpdateManifest,
    actual_sha256: &str,
) -> Result<(), VerifyError> {
    otad.verify(manifest, actual_sha256)?;
    otad.stage(manifest)?;
    otad.activate(manifest)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 内存实现的可注入 SlotStore，测试用；可选注入“写中途失败”以验证原子性。
    #[derive(Debug, Clone)]
    struct MemoryStore {
        states: SlotStates,
        /// 若为 true，`write` 返回 `Err(StoreError)`、旧值保留，模拟持久化失败。
        fail_write: bool,
    }

    impl MemoryStore {
        fn new(active: SlotId, standby: SlotId) -> Self {
            MemoryStore { states: SlotStates::initial(active).with_standby(standby), fail_write: false }
        }

        fn failing_write() -> Self {
            MemoryStore { states: SlotStates::initial(SlotId::A), fail_write: true }
        }
    }

    impl SlotStates {
        /// 测试辅助：设定 standby 槽。
        fn with_standby(mut self, standby: SlotId) -> Self {
            self.standby = standby;
            self
        }
    }

    impl SlotStore for MemoryStore {
        fn read(&self) -> SlotStates {
            self.states
        }
        fn write(&mut self, states: SlotStates) -> Result<(), StoreError> {
            if self.fail_write {
                // 模拟写失败：不更新，旧值保留（原子性）。
                return Err(StoreError);
            }
            self.states = states;
            Ok(())
        }
    }

    /// 内存校验和算子：按“槽 → 当前镜像内容哈希”映射重算，模拟读取分区镜像。
    ///
    /// 通过 `set` 写入（模拟镜像落盘后的真实内容哈希），`activate` 切槽前用其复核，
    /// 可注入被篡改后的不一致值以验证“复核失败即拒绝切换”。
    #[derive(Debug, Clone, Default)]
    struct MapChecksum {
        slot_hash: std::collections::BTreeMap<SlotId, String>,
    }

    impl MapChecksum {
        fn set(mut self, slot: SlotId, hash: &str) -> Self {
            self.slot_hash.insert(slot, hash.to_string());
            self
        }
        fn value(slot: SlotId, hash: &str) -> Self {
            Self::default().set(slot, hash)
        }
    }

    impl Checksum for MapChecksum {
        fn checksum(&self, slot: SlotId) -> Option<String> {
            self.slot_hash.get(&slot).cloned()
        }
    }

    /// 构造一个合法清单（源 A、目标 B、签名 64 字节）。
    fn ok_manifest(from: Slot, to: Slot) -> UpdateManifest {
        UpdateManifest {
            version: "1.2.3".to_string(),
            sha256: "abc123".to_string(),
            signature: "s".repeat(64),
            from_slot: from,
            to_slot: to,
        }
    }

    /// 构造默认 A=Active、B=Standby 引擎；校验和算子把 B 槽内容映射为默认清单哈希
    /// `abc123`，使 `stage`→`activate` 的复核在默认用例下通过。
    fn otad() -> Otad<MemoryStore> {
        Otad::new(MemoryStore::new(SlotId::A, SlotId::B))
            .with_checksum(MapChecksum::value(SlotId::B, "abc123"))
    }

    #[test]
    fn verify_ok_target_is_standby() {
        let m = ok_manifest(SlotId::A, SlotId::B);
        assert_eq!(verify_manifest(&m, "abc123"), Ok(()));
    }

    #[test]
    fn signature_too_short_rejected() {
        let mut m = ok_manifest(SlotId::A, SlotId::B);
        m.signature = "short".to_string(); // 长度 5 < 16
        assert_eq!(verify_manifest(&m, "abc123"), Err(VerifyError::InvalidSignature));
    }

    #[test]
    fn empty_signature_rejected() {
        let mut m = ok_manifest(SlotId::A, SlotId::B);
        m.signature = String::new();
        assert_eq!(verify_manifest(&m, "abc123"), Err(VerifyError::InvalidSignature));
    }

    #[test]
    fn hash_mismatch_rejected() {
        let m = ok_manifest(SlotId::A, SlotId::B);
        assert_eq!(verify_manifest(&m, "deadbeef"), Err(VerifyError::HashMismatch));
    }

    #[test]
    fn empty_hash_rejected() {
        let mut m = ok_manifest(SlotId::A, SlotId::B);
        m.sha256 = String::new();
        assert_eq!(verify_manifest(&m, ""), Err(VerifyError::HashMismatch));
    }

    #[test]
    fn hash_case_sensitive() {
        // SHA-256 十六进制严格小写比较：大写形式应视为不匹配。
        let m = ok_manifest(SlotId::A, SlotId::B);
        assert_eq!(verify_hash(&m.sha256, "ABC123"), Err(VerifyError::HashMismatch));
    }

    #[test]
    fn identical_slots_rejected() {
        let m = ok_manifest(SlotId::A, SlotId::A);
        assert_eq!(verify_manifest(&m, "abc123"), Err(VerifyError::SlotsIdentical));
    }

    #[test]
    fn source_not_active_rejected() {
        // 清单源槽 A，但现场 active 是 A、standby B；构造“源槽 B”的清单应被拒。
        let mut otad = otad();
        let bad = ok_manifest(SlotId::B, SlotId::A); // source B 不是当前 Active A
        assert_eq!(otad.verify(&bad, "abc123"), Err(VerifyError::SourceNotActive));
        assert_eq!(otad.state(), &UpgradeState::Idle);
    }

    #[test]
    fn verify_signature_boundary() {
        let sig = "x".repeat(MIN_SIGNATURE_LEN);
        assert_eq!(verify_signature(&sig), Ok(()));
        let short = "x".repeat(MIN_SIGNATURE_LEN - 1);
        assert_eq!(verify_signature(&short), Err(VerifyError::InvalidSignature));
    }

    #[test]
    fn ab_switch_and_confirm_boot() {
        let mut otad = otad();
        let m = ok_manifest(SlotId::A, SlotId::B);

        assert_eq!(run_upgrade(&mut otad, &m, "abc123"), Ok(()));
        let states = otad.snapshot();
        assert_eq!(states.active, SlotId::B); // 目标槽 B 升 Active
        assert_eq!(states.standby, SlotId::A); // 原 Active A 降 Standby
        assert_eq!(states.tried_boot, false); // 尚未引导确认
        assert_eq!(states.boot_attempts, 1); // 引导尝试计数 +1
        assert_eq!(otad.state(), &UpgradeState::Activated);

        // 引导成功确认：落定，且非易失标记置真。
        assert_eq!(otad.confirm_boot(), Ok(()));
        assert_eq!(otad.snapshot().tried_boot, true);
        assert_eq!(otad.state(), &UpgradeState::Booted);
    }

    #[test]
    fn rollback_boot_failure_restores_old_active() {
        let mut otad = otad();
        let m = ok_manifest(SlotId::A, SlotId::B);

        assert_eq!(run_upgrade(&mut otad, &m, "abc123"), Ok(()));
        assert_eq!(otad.rollback_boot_failure(&m), Ok(()));
        let states = otad.snapshot();
        assert_eq!(states.active, SlotId::A); // 原 Active 回归
        assert_eq!(states.failed, Some(SlotId::B)); // 目标槽 B 标 Failed
        assert_eq!(states.role_of(SlotId::B), SlotRole::Failed); // B 虽为 standby 指针位，失败标记优先
        assert_eq!(otad.state(), &UpgradeState::RolledBack);
    }

    #[test]
    fn rollback_boot_failure_after_boot_rejected() {
        let mut otad = otad();
        let m = ok_manifest(SlotId::A, SlotId::B);
        assert_eq!(run_upgrade(&mut otad, &m, "abc123"), Ok(()));
        assert_eq!(otad.confirm_boot(), Ok(()));
        // 已成功引导，不应走“引导失败”回滚。
        assert_eq!(otad.rollback_boot_failure(&m), Err(VerifyError::IllegalState));
    }

    #[test]
    fn rollback_boot_failure_without_activation_rejected() {
        let mut otad = otad();
        let m = ok_manifest(SlotId::A, SlotId::B);
        assert_eq!(otad.rollback_boot_failure(&m), Err(VerifyError::IllegalState));
        assert_eq!(otad.state(), &UpgradeState::Idle);
    }

    #[test]
    fn cannot_write_active_slot() {
        // 试图往“当前 Active”槽写入：verify 阶段源槽约束即拒绝。
        let mut otad = otad();
        let bad = ok_manifest(SlotId::B, SlotId::A);
        // B 不是 Active，先触发 SourceNotActive
        assert_eq!(otad.verify(&bad, "abc123"), Err(VerifyError::SourceNotActive));
        assert_eq!(otad.state(), &UpgradeState::Idle);
    }

    #[test]
    fn activate_without_stage_rejected() {
        let mut otad = otad();
        let m = ok_manifest(SlotId::A, SlotId::B);
        assert_eq!(otad.activate(&m), Err(VerifyError::IllegalState));
    }

    #[test]
    fn stage_requires_verified() {
        let mut otad = otad();
        let m = ok_manifest(SlotId::A, SlotId::B);
        assert_eq!(otad.stage(&m), Err(VerifyError::IllegalState));
    }

    #[test]
    fn rolledback_slot_preserved_never_overwrites_active() {
        // 关键原子性保证：stage 写 Standby 时，旧 Active 的镜像内容未被覆盖。
        let mut otad = otad();
        let m = ok_manifest(SlotId::A, SlotId::B);
        assert_eq!(otad.verify(&m, "abc123"), Ok(()));
        assert_eq!(otad.stage(&m), Ok(()));
        let states = otad.snapshot();
        assert_eq!(states.active, SlotId::A); // 旧 Active 未动
        assert_eq!(states.standby, SlotId::B); // 待写槽是目标
    }

    #[test]
    fn stage_binds_expected_hash() {
        // stage 后绑定期望哈希，供 activate 切槽前复核。
        let mut otad = otad();
        let m = ok_manifest(SlotId::A, SlotId::B);
        assert_eq!(otad.verify(&m, "abc123"), Ok(()));
        assert_eq!(otad.stage(&m), Ok(()));
        assert_eq!(otad.stage.staged_sha256.as_deref(), Some("abc123"));
        assert_eq!(otad.stage.staged_slot, Some(SlotId::B));
    }

    #[test]
    fn rollback_staged_discards_standby() {
        let mut otad = otad();
        let m = ok_manifest(SlotId::A, SlotId::B);
        assert_eq!(otad.verify(&m, "abc123"), Ok(()));
        assert_eq!(otad.stage(&m), Ok(()));
        assert_eq!(otad.rollback(), Ok(()));
        assert_eq!(otad.state(), &UpgradeState::Verified);
        assert_eq!(otad.stage.staged_slot, None);
        assert_eq!(otad.stage.staged_sha256, None);
        let states = otad.snapshot();
        assert_eq!(states.active, SlotId::A); // 旧 Active 未受影响
    }

    #[test]
    fn rollback_when_idle_rejected() {
        let mut otad = otad();
        assert_eq!(otad.rollback(), Err(VerifyError::IllegalState));
    }

    #[test]
    fn confirm_boot_prohibits_rollback() {
        let mut otad = otad();
        let m = ok_manifest(SlotId::A, SlotId::B);
        assert_eq!(run_upgrade(&mut otad, &m, "abc123"), Ok(()));
        assert_eq!(otad.confirm_boot(), Ok(()));
        assert_eq!(otad.state(), &UpgradeState::Booted);
        assert_eq!(otad.rollback_boot_failure(&m), Err(VerifyError::IllegalState));
        assert_eq!(otad.rollback(), Err(VerifyError::IllegalState));
    }

    #[test]
    fn standby_of_maps_opposite() {
        assert_eq!(Otad::<MemoryStore>::standby_of(SlotId::A), SlotId::B);
        assert_eq!(Otad::<MemoryStore>::standby_of(SlotId::B), SlotId::A);
    }

    #[test]
    fn slot_states_initial_is_consistent() {
        let s = SlotStates::initial(SlotId::A);
        assert!(s.is_consistent());
        assert_eq!(s.active, SlotId::A);
        assert_eq!(s.standby, SlotId::B);
        assert_eq!(s.role_of(SlotId::A), SlotRole::Active);
        assert_eq!(s.role_of(SlotId::B), SlotRole::Standby);
        assert_eq!(s.tried_boot, false);
        assert_eq!(s.boot_attempts, 0);
    }

    #[test]
    fn b_side_upgrade_round_trip() {
        // 反向场景：从 B 为 Active 出发，升级到 A，验证双向正确。
        let mut otad = Otad::new(MemoryStore::new(SlotId::B, SlotId::A))
            .with_checksum(MapChecksum::value(SlotId::A, "abc123"));
        let m = ok_manifest(SlotId::B, SlotId::A);
        assert_eq!(run_upgrade(&mut otad, &m, "abc123"), Ok(()));
        let states = otad.snapshot();
        assert_eq!(states.active, SlotId::A);
        assert_eq!(states.standby, SlotId::B);
        assert_eq!(otad.rollback_boot_failure(&m), Ok(()));
        assert_eq!(otad.snapshot().active, SlotId::B); // 恢复原 Active B
    }

    #[test]
    fn boot_attempts_increment_per_activation() {
        let mut otad = otad();
        let m = ok_manifest(SlotId::A, SlotId::B);
        assert_eq!(otad.verify(&m, "abc123"), Ok(()));
        assert_eq!(otad.stage(&m), Ok(()));
        assert_eq!(otad.activate(&m), Ok(()));
        assert_eq!(otad.snapshot().boot_attempts, 1);

        // 回滚后引导失败，目标槽 B 标 Failed，不能立即复用。
        assert_eq!(otad.rollback_boot_failure(&m), Ok(()));
        assert_eq!(otad.snapshot().failed, Some(SlotId::B));

        // 人工重镜像清除 B 的失败标记（模拟恢复到“未失败”状态），再升级。
        let mut states = otad.store.read();
        states.failed = None;
        otad.store.write(states).unwrap();

        let m2 = ok_manifest(SlotId::A, SlotId::B);
        assert_eq!(otad.verify(&m2, "abc123"), Ok(()));
        assert_eq!(otad.stage(&m2), Ok(()));
        assert_eq!(otad.activate(&m2), Ok(()));
        assert_eq!(otad.snapshot().boot_attempts, 2);
    }

    #[test]
    fn failed_slot_cannot_be_staged() {
        // 引导失败后目标槽标 Failed，禁止再作为待写槽。
        let mut otad = otad();
        let m = ok_manifest(SlotId::A, SlotId::B);
        assert_eq!(run_upgrade(&mut otad, &m, "abc123"), Ok(()));
        assert_eq!(otad.rollback_boot_failure(&m), Ok(()));
        assert_eq!(otad.snapshot().failed, Some(SlotId::B));

        let m2 = ok_manifest(SlotId::A, SlotId::B);
        assert_eq!(otad.verify(&m2, "abc123"), Ok(()));
        assert_eq!(otad.stage(&m2), Err(VerifyError::TargetSlotIsActive));
    }

    #[test]
    fn atomic_write_failure_preserves_old_state() {
        // 关键原子性：store.write 中途失败时，旧快照必须保持不变（切换未发生）。
        // 用 failing store + 合法校验和：activate 的原子写返回 Err，active 指针不变、
        // 状态机不推进、staged 绑定保留（可重试）。
        let mut otad = Otad::new(MemoryStore::failing_write())
            .with_checksum(MapChecksum::value(SlotId::B, "abc123"));
        let m = ok_manifest(SlotId::A, SlotId::B);
        assert_eq!(otad.verify(&m, "abc123"), Ok(()));
        assert_eq!(otad.stage(&m), Ok(()));

        let before = otad.snapshot();
        assert_eq!(before.active, SlotId::A);
        // 原子写失败：activate 返回 Err，且不留下“半切换”。
        assert_eq!(otad.activate(&m), Err(VerifyError::IllegalState));
        let after = otad.snapshot();
        assert_eq!(after.active, before.active); // 指针未变
        assert_eq!(after.standby, before.standby);
        assert_eq!(otad.state(), &UpgradeState::Staged); // 状态机停在 Staged，未推进
        assert_eq!(otad.stage.staged_slot, Some(SlotId::B)); // staged 绑定保留，可重试
    }

    #[test]
    fn activate_rechecksum_mismatch_rejects_switch() {
        // 关键原子性：切槽前校验和复核失败（写入后内容被篡改）必须拒绝切换指针。
        // 注入算子返回与清单不一致的重算哈希，activate 应返回 StagedChecksumError。
        let mut otad = Otad::new(MemoryStore::new(SlotId::A, SlotId::B))
            .with_checksum(MapChecksum::value(SlotId::B, "deadbeef")); // 篡改后的内容哈希
        let m = ok_manifest(SlotId::A, SlotId::B);
        assert_eq!(otad.verify(&m, "abc123"), Ok(()));
        assert_eq!(otad.stage(&m), Ok(()));
        let before = otad.snapshot();
        assert_eq!(before.active, SlotId::A);
        // 复核发现内容被篡改，拒绝切换。
        assert_eq!(otad.activate(&m), Err(VerifyError::StagedChecksumError));
        let after = otad.snapshot();
        assert_eq!(after.active, SlotId::A); // 旧 Active 未动，指针未切换
        assert_eq!(otad.state(), &UpgradeState::Staged);
    }

    #[test]
    fn activate_empty_slot_content_rejected() {
        // 待写槽无内容（校验和算子返回 None）时，不允许切换到空槽。
        let mut otad = Otad::new(MemoryStore::new(SlotId::A, SlotId::B)); // 默认 EmptyChecksum，无内容
        let m = ok_manifest(SlotId::A, SlotId::B);
        assert_eq!(otad.verify(&m, "abc123"), Ok(()));
        assert_eq!(otad.stage(&m), Ok(()));
        let before = otad.snapshot();
        assert_eq!(before.active, SlotId::A);
        assert_eq!(otad.activate(&m), Err(VerifyError::StagedChecksumError));
        assert_eq!(otad.snapshot().active, SlotId::A); // 未切换到空槽
    }

    #[test]
    fn confirm_boot_write_failure_keeps_activated() {
        // confirm_boot 落盘失败时，不应提前进入 Booted（避免“假判成功”导致不再回滚）。
        let mut otad = otad();
        let m = ok_manifest(SlotId::A, SlotId::B);
        assert_eq!(run_upgrade(&mut otad, &m, "abc123"), Ok(()));
        assert_eq!(otad.state(), &UpgradeState::Activated);

        // 打开失败开关后再确认：写失败 → 仍处于 Activated，可再回滚。
        otad.store.fail_write = true;
        assert_eq!(otad.confirm_boot(), Err(VerifyError::IllegalState));
        assert_eq!(otad.state(), &UpgradeState::Activated);
        // 现场 tried_boot 仍为 false，回滚仍有效。
        assert_eq!(otad.snapshot().tried_boot, false);
    }
}
