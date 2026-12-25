# 原升 Agent OS · 运维/升级/回滚手册（OPS-MANUAL）

> 里程碑：M4（运维/升级/回滚文档，对应 ISSUES.md AOS-18）· 状态：**草案**
> 面向受众：部署/运维/安全评审。本文描述**当前骨架（M1 纯逻辑层）**已落地的语义
> 与脚本，凡标注「骨架」或「尚未实现」者为规划接口，命令与之严格一致，接入真实
> 后端后**不改变命令形态与状态机语义**，仅补齐真实下载/验签/落盘。
> 事实源：`distro/ota/upgrade.sh`、`distro/ota/rollback.sh`、`services/ais-otad/src/lib.rs`、
> `distro/config/ubuntu.yaml`、`docs/ADR-0008-ota-atomic.md`、`docs/ARCHITECTURE-NOTES.md`。

---

## 0. 文档约定

- 发行镜像：`distro/build-out/images/agent-os.qcow2`（由 `distro/make-qcow2.sh` 产出，见 §1）。
- OTA 脚本：`distro/ota/upgrade.sh`（A/B 原子升级）、`distro/ota/rollback.sh`（回滚上一槽）。
- 工件路径（分区规划证据）见 `distro/config/ubuntu.yaml`，关键字段摘录如下：

  | 字段 | 值 | 含义 |
  |---|---|---|
  | `partitioning.ab_slots` | `2` | A/B 双分区，一次只运行其一 |
  | `partitioning.data` | `/var/lib/ais /home` | 仅数据分区（A/B 槽共享，升级不触碰） |
  | `signing.boot` / `signing.packages` | `signed` | 引导与升级包签名校验 |
  | `release_channels` | `stable, beta` | 发布通道 |
  | `systemd.enable` | 六个 `ais-*` 服务 | 常驻服务清单（含 `ais-otad`） |

- 六个系统服务与职责边界见 `docs/ARCHITECTURE-NOTES.md` §2。本手册引用其命名
  与职责，命令与脚本保持一致。

---

## 1. 安装（从 qcow2 镜像启动 + 首次引导）

### 1.1 镜像产出（复现链）

分层构建由三个脚本衔接（见各脚本头注释）：

```bash
# 第 1 步：臂上 arm64 Ubuntu noble 最小 rootfs（容器内 debootstrap）
bash distro/bootstrap.sh
#   产物：distro/build-out/rootfs/rootfs.tar

# 第 2 步：在容器内用 live-build 装配 ISO / 覆盖层（当前 ais 覆盖层尚未接入）
bash distro/build.sh --minimal        # 仅验证工具链闭环的最小 ISO

# 第 3 步：rootfs.tar -> 可启动 qcow2（容器内装内核/固件/GRUB，含 --dry-run）
bash distro/make-qcow2.sh             # 默认 8G，产物 distro/build-out/images/agent-os.qcow2
bash distro/make-qcow2.sh --rootfs distro/build-out/rootfs/rootfs.tar --size 16G
bash distro/make-qcow2.sh --dry-run   # 只打印命令，不真正构建
```

> 说明：`make-qcow2.sh` 当前产 arm64 qcow2，须用 `qemu-system-aarch64` 启动
> （x86 QEMU 无法引导 aarch64 内核）；脚本收尾会打印启动命令草稿，含 AAVMF 固件
> 与 `hostfwd=tcp::2222-:22` 转发，可直接照抄。

### 1.2 qcow2 启动验证（真机 / QEMU）

> **状态说明**：`agent-os.qcow2`（arm64，2.1GB）已产出，但截至本文档版本**尚未在
> 真机 / QEMU 完成启动验证**——本环境在 `ghcr.io` 下载 QEMU bottle 受阻，未能实际
> 拉起。以下命令与 `distro/make-qcow2.sh` 收尾提示**逐字一致**，留待有稳定网络或
> CI 环境执行；执行后请将结果回填到 §7 并移除本节「尚未验证」口径。

#### 前置依赖

- `qemu-system-aarch64`（arm64 镜像**必须**用 aarch64 版 QEMU 启动，x86 QEMU 无法
  引导 aarch64 内核）；
- AAVMF UEFI 固件两件套（随发行版路径而异，通常位于 `/usr/share/AAVMF/`）：
  - `AAVMF_CODE.fd`：只读代码固件；
  - `AAVMF_VARS.fd`：可变变量固件（QEMU 会在运行时写入，故**不要**直接挂载共享的
    系统副本，应先拷贝一份到工作目录再挂载，避免污染系统副本）。

#### 启动命令

```bash
# 1) 准备可变变量固件副本（只做一次，避免破坏系统共享副本）
cp /usr/share/AAVMF/AAVMF_VARS.fd ./AAVMF_VARS.fd

# 2) 启动（命令与 make-qcow2.sh 收尾打印一致）
qemu-system-aarch64 \
  -M virt -cpu cortex-a72 -m 4096 -smp 4 \
  -drive if=pflash,format=raw,readonly=on,file=/usr/share/AAVMF/AAVMF_CODE.fd \
  -drive if=pflash,format=raw,file=$(pwd)/AAVMF_VARS.fd \
  -drive if=virtio,format=qcow2,file=distro/build-out/images/agent-os.qcow2 \
  -device virtio-net-pci,netdev=n0 -netdev user,id=n0,hostfwd=tcp::2222-:22 \
  -nographic
```

参数要点：

| 参数 | 含义 |
|---|---|
| `-M virt -cpu cortex-a72` | arm64 通用虚拟板 + 稳定 cortex-a72 CPU 模型 |
| `-m 4096 -smp 4` | 4G 内存 + 4 vCPU |
| `-drive if=pflash ... AAVMF_CODE.fd` | 只读 UEFI 代码固件 |
| `-drive if=pflash ... AAVMF_VARS.fd` | 可写变量固件（用工作目录副本） |
| `-drive if=virtio,format=qcow2,file=...` | 挂载 `agent-os.qcow2` 为 virtio 盘 |
| `-netdev user,id=n0,hostfwd=tcp::2222-:22` | user 网络 + 22 端口转发到宿主 `localhost:2222` |
| `-nographic` | 串口输出到终端（`grub.cfg` 已含 `console=ttyAMA0`） |

#### 验证标准（逐项勾选，全部通过才算启动验证完成）

1. **能进 GRUB**：终端出现 `grub.cfg` 中的菜单
   `Agent OS (Ubuntu noble, arm64)`（默认 5 秒超时进入）与
   `Agent OS (recovery mode)`。
2. **能到登录提示**：内核与 initramfs 正常引导，串口出现登录提示
   （`console=ttyAMA0`）。
3. **SSH 可达**：在镜像内完成首次登录 / SSH 配置后，宿主侧可连通：
   ```bash
   ssh -p 2222 localhost    # 经 hostfwd 转发到镜像内 :22
   ```

> 注意：`-nographic` 下退出 QEMU 用 `Ctrl-A` 再按 `x`。若无法引导 aarch64，先核对
> 是否误用了 x86 `qemu-system-x86_64`，或 AAVMF 固件路径在本发行版不在此处。

### 1.3 首次引导

1. 用脚本收尾提示的 `qemu-system-aarch64` 命令启动 `agent-os.qcow2`。
2. GRUB 菜单出现 `Agent OS (Ubuntu noble, arm64)`，默认 5 秒超时进入正常条目；
   `Advanced options` 下另有 `recovery mode`（单用户、`ro`）。
3. 首次引导后确认六个 `ais-*` 服务已由 systemd 拉起（清单见 `ubuntu.yaml` 的
   `systemd.enable`），并确认 `ais-otad` 读出的槽位状态自洽（见 §5.3）。
4. **首次引导完成的前置动作**：A/B 双槽里，首次安装只填充了单一活动槽镜像；
   在发起任何 OTA 前，须先按 §3 完成一次「Standby 槽写入 + 引导确认」，使两槽
   各持一份可回退镜像（否则 Standby 槽为空，回滚无落点）。

### 1.4 引导目标与分区

`make-qcow2.sh` 生成 GPT 双分区（`p1` EFI 256M + `p2` 根分区），引导器为
`grub-efi-arm64`，`ubuntu.yaml` 声明的 A/B slots（`partitioning.ab_slots: 2`）在
**镜像级 OTA** 语境下映射到两枚物理槽（`Slot::Active/Standby`，见 §3），数据区
`/var/lib/ais` 与 `/home` 独立于 A/B 槽、升级时不触碰。

---

## 2. 备份（快照 / 配置 / 状态）

### 2.1 分层备份策略

| 对象 | 工具/路径 | 时机 | 说明 |
|---|---|---|---|
| 数据分区 | `/var/lib/ais` + `/home` | 定期 + 变更前 | A/B 槽共享的数据区，不随 OTA 轮转 |
| 配置 | `/etc/ais/`（按 `ARCHITECTURE-NOTES` §4 约定） | 变更前 | 配置文件另行纳入版本管理 |
| 槽位状态 | `ais-otad` 的 `SlotStates` 快照 | 每次 OTA 前后 | 非易失，落于分区标志（见 §3） |
| 变更前状态 | `ais-snapd` 的 `Snapshot` | 每次受控变更前 | 快照含 `ts/version/checksum`，回滚可校验 |

### 2.2 快照不变量（与 ais-snapd 一致）

`services/ais-snapd/src/lib.rs` 定义可靠快照须同时携带四要素：

- `before_hash`：变更前状态指纹；
- `ts`：单调时间戳（按 path 查最新，越大越新）；
- `version`：被改配置/资源的版本号；
- `checksum`：变更前内容完整性校验和，回滚后据此校验一致。

回滚需满足：**回滚幂等**（重复回滚短路）、**回滚失败原子可重试**（`rollback_verified`
先比校验和，不一致即返回且不留中间态）。备份脚本据此约束，校验和字段不得留空。

### 2.3 备份操作（规划建议，命令位与脚本一致）

```bash
# 1) 数据分区快照（生产后端落地 btrfs/overlayfs；当前 M1 为纯逻辑，无真实 FS 后端）
#    —— 见 ais-snapd 边界：二进制后端未接入，此处命令为规划占位
ais-snapd snapshot --path /var/lib/ais   # 变更前快照（携带 checksum）

# 2) 配置与状态导出（建议纳入 VCS + 定期落盘）
tar -czf /var/backups/agent-os-$(date +%Y%m%d).tar.gz /etc/ais /var/lib/ais
```

> 骨架边界（务必知悉）：`ais-snapd` 当前为纯逻辑、无真实文件系统后端，
> btrfs/overlayfs 尚待 M2 接入；本节的「快照」语义已具备，真实落盘由上层完成。

---

## 3. 升级流程（原子 OTA：签名校验 + dual-slot + 断点续传）

实现见 `services/ais-otad/src/lib.rs`。核心思想一句话：**旧槽始终完整可回退**。

### 3.1 关键模型

- `Slot`（物理槽）＝ `A`/`B` 两枚物理分区，纯标识；
- `SlotRole`（运行角色）＝ `Active`/`Standby`/`Booting`/`Failed`，与物理槽正交；
- `UpdateManifest`＝ `version/sha256/signature/from_slot/to_slot`（更新清单）；
- `UpgradeState`＝ `Idle → Verified → Staged → Activated → Booted`，或失败
  `RolledBack`。

### 3.2 状态机（verify → stage → activate → confirm_boot）

| 阶段 | 动作 | 失败行为 |
|---|---|---|
| `verify` | 校验清单：签名长度 ≥ 16 → SHA-256 匹配 → 槽位约束（目标非 Active、源==现场 Active） | 任一失败返回 `VerifyError`，状态回 `Idle` |
| `stage` | 把新镜像写入 **Standby** 槽（隔离暂存），绑定期望哈希 | 旧 Active 全程可运行，失败只影响待写槽 |
| `activate` | 切槽前**重算待写槽真实哈希**并比对，通过后**一次原子 `store.write` 切换 `active` 指针**，新槽置 `Booting` | 复核失败 → `StagedChecksumError` 且不切指针；落盘失败 → 旧快照保留、状态机不退 |
| `confirm_boot` | 新 Active 引导成功，持久化 `tried_boot = true`，锁定 `Booted` | 落盘失败仍停留 `Activated`，可再回滚 |
| `rollback_boot_failure` | 引导失败：逆向切回旧 Active，新槽标 `Failed` | 需 `Activated` 之后、且 `tried_boot == false` |

### 3.3 签名校验与断点续传

- **签名（占位）**：`verify_signature` 当前只做**长度门槛**（非空且 ≥ 16 字节）；
  真实实现走 ed25519/ECDSA 公钥验签（见 `lib.rs` 注释与 `docs/ARCHITECTURE-NOTES.md`
  §2.7 边界——真实验签由调用方/上层提供）。
- **哈希**：`sha256` 按十六进制小写严格比较，空串无效；`activate` 前用可注入的
  `Checksum` 算子**重算**待写槽内容哈希复核，防写入后篡改。
- **断点续传（规划）**：`upgrade.sh` 头注释声明「签名校验 + 断点续传 + 失败回滚」；
  续传对映到 `stage` 的**幂等重入**——`stage` 失败不推进状态机、`activate` 落盘失败
  保留 `staged` 绑定可重试，即「未完成部分可从上次进度续传」，不产生半切换。

### 3.4 升级命令

```bash
# 触发升级（骨架：当前仅打印提示并非 0 退出，语义/命令位已就绪）
sudo bash distro/ota/upgrade.sh --manifest /path/to/update.json
#   update.json 形如 UpdateManifest：
#   { "version":"1.2.3", "sha256":"<hex>", "signature":"<...>",
#     "from_slot":"A", "to_slot":"B" }
```

> `distro/ota/upgrade.sh` 当前内容为骨架桩：`echo "[ais-ota] skeleton only;
> not implemented yet"; exit 1`。命名与参数位与 `UpdateManifest` 字段一致，接入
> 真实下载/验签/落盘后不改变上述状态机语义。

### 3.5 一次成功升级的终态判据

`run_upgrade` 走 `verify → stage → activate` 后，`SlotStates` 应满足：
`active == to_slot`、`standby == from_slot`、`tried_boot == false`、
`boot_attempts + 1`；`confirm_boot` 成功后 `tried_boot == true`、状态 `Booted`。

---

## 4. 回滚流程与演练步骤

### 4.1 两条回滚路径（与实现一一对应）

| 场景 | 引擎方法 | 效果 | 前置 |
|---|---|---|---|
| 未切槽（`Staged`/`Verified`） | `rollback()` | 丢弃待写槽绑定，状态回 `Verified`，旧 Active 不受影响 | 未到 `Activated` |
| 已切槽、引导失败 | `rollback_boot_failure()` | 切回旧 Active，新槽标 `Failed`（禁止再选为待写槽，需人工重镜像） | `Activated` 且 `tried_boot == false` |

### 4.2 回滚命令

```bash
# 回滚到上一分区块（骨架：当前仅打印提示并非 0 退出，语义/命令位已就绪）
sudo bash distro/ota/rollback.sh
```

> `distro/ota/rollback.sh` 当前内容为骨架桩：`echo "[ais-ota rollback] skeleton
> only; not implemented yet"; exit 1`。其语义对应上述 `rollback` /
> `rollback_boot_failure` 的两条引擎路径。

### 4.3 回滚演练步骤（AOS-18 要求的「回滚演练」）

1. **前置**：确认当前 `active` 槽与 `standby` 槽各持可回退镜像（见 §1.3 首次填充）。
2. **注入升级**：用 §3.4 命令发起一次 `verify → stage → activate`，观察槽位切换到
   目标槽、`boot_attempts` 递增。
3. **触发回滚（引导失败）**：在 `confirm_boot` **之前**（`tried_boot == false`）调用
   `rollback_boot_failure`，验证 `active` 回归旧槽、目标槽被标 `Failed`。
4. **验证回滚成功**（逐项核对，与 `lib.rs` 测试断言一致）：
   - `active` 指向原活动槽；
   - 目标槽 `role_of == Failed`（失败标记优先于 standby 指针）；
   - 状态机终态 `RolledBack`；
   - `boot_attempts` 不再增长（回滚不增计数）。
5. **恢复失败槽**：失败槽须**人工重镜像**清除 `Failed` 标记（`SlotStates.failed = None`）
   后，才可再次作为待写槽参与下一次 OTA。
6. **负向演练（必须覆盖）**：
   - `confirm_boot` 成功后再 `rollback_boot_failure` → 必须 `IllegalState`（已落定不许回滚）；
   - 未 `activate` 直接回滚 → `IllegalState`；
   - 篡改待写槽内容 → `activate` 返回 `StagedChecksumError` 且不切指针；
   - 原子落盘中途失败 → 旧快照不变、状态机停在 `Staged` 可重试。

### 4.4 回滚成功与否的判据

回滚成功 = 五条全部成立：`active` 回归、目标槽 `Failed`、终态 `RolledBack`、
数据区（`/var/lib/ais`、`/home`）内容未被 OTA 触碰、服务可正常启动。

---

## 5. 日常巡检（日志 / 审批队列 / 预算熔断状态）

> 本节涉及运行时态，M1 骨架为纯逻辑、尚无真实日志/审批运行时，以下为**巡检位与
> 判据**，接入 systemd 常驻后逐项勾选。

### 5.1 日志

- 各服务审计落地由 `ais-agentd` 写入（`ARCHITECTURE-NOTES.md` §2.2：事件审计落库）；
- `ais-snapd` 每一步写 `ExecutionContext::audit_log`（见其 `lib.rs`），巡检时抽查
  「快照建立 / 执行 / 回滚」三段审计是否闭环。
- 建议巡检命令（接入后）：`journalctl -u ais-otad -u ais-snapd -u ais-agentd -n 200`。

### 5.2 审批队列

- 审批判定在 `ais-policyd` 的 `ApprovalGate`（哈希绑定 / TTL / nonce 一次性 / 双人须
  不同审批人 / 签名长度占位），放行后转调 `ais-agentd::approve()` 解锁（见
  `ARCHITECTURE-NOTES.md` §2.3 与 ADR-0009）；工作台 `ais-console` 只录入不判定。
- 巡检点：待审批卡数量、`NeedsApproval` 滞留任务、TTL 未过期的 nonce 是否单次消费、
  双人审批是否来自不同 approver。

### 5.3 OTA 槽位状态（每次巡检必查）

```bash
# 通过 ais-otad 读出非易失 SlotStates（生产落分区标志；M1 为内存/占位）
ais-otad status   # 或等价只读接口
```

核对：`active`/`standby` 互异、`failed` 不得与 `active` 冲突（`is_consistent` 调用）、
`tried_boot` 与 `boot_attempts` 是否单调、看门狗引导尝试是否接近上限。

### 5.4 预算 / 熔断状态

- 预算字段在 `ais-core`（`Budget`），按 `docs/ROADMAP.md` M3 清单「预算/熔断」须参数化
  （对应 ISSUES AOS-17）；
- `ais-served` 的 `decide` 按预算回退云（本地优先、敏感任务强制本地，见
  `ARCHITECTURE-NOTES.md` §2.4）；
- 巡检点：本地/云端回退切换是否触发、熔断是否开放、预算是否耗尽导致 `AwaitingHuman`
  （未知故障/预算耗尽非终态一律转人工，见 `ais-core`）。

---

## 6. 恢复矩阵速查

| 故障 | 恢复动作 | 目标状态 |
|---|---|---|
| OTA 未切槽失败 | `rollback()`（各 `rollback.sh`） | `Verified`，旧 Active 未动 |
| OTA 切槽后引导失败 | `rollback_boot_failure()` | 旧 Active 回归，目标槽 `Failed` |
| 失败槽需复用 | 人工重镜像清除 `Failed` | `failed: None`，可再 stage |
| 数据/配置误改 | `ais-snapd` 可靠回滚（校验和） | 恢复到最近可靠快照 |
| 预算耗尽 / 未知故障 | 转人工（`AwaitingHuman`） | 人工介入，不自动重试 |

---

## 7. 骨架状态与后续

- `upgrade.sh` / `rollback.sh` 为骨架桩（`skeleton only; not implemented yet`，退出码 1），
  命令位与命名与 `ais-otad` 状态机一致；真实下载、SHA-256、ed25519 验签为 M2 接入项。
- 本手册描述的**原子更新语义、回滚语义、校验不变量**均已由 `ais-otad` 单测固化为
  断言，接入后端时以这些断言为回归基线（见 `ARCHITECTURE-NOTES.md` §5）。
- 发布通道（`stable/beta`）与企业策略 / 离线升级排 M5+（ADR-0008 后果）。
