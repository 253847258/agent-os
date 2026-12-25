# 原升 Agent OS · V1 预览发布说明

- **版本号**：V1.0-preview
- **发布日期**：待定（占位，待 ISO/镜像正式产出后回填）
- **性质**：**发行版工程骨架 + 纯逻辑实现**的预览发布。当前为 M1 纵向切片进行中，
  安全红线已在代码层闭合并可回归单测验证，但各服务的运行时接线（systemd 常驻、真实
  文件系统/沙箱后端、真实 ed25519 验签、SQLite 持久化）尚待 M2/M3 落地。
- **配套文档**：[规划方案 v0.1](../2026-12-24-AgentOS-规划方案.md) ·
  [README](../README.md) · [ROADMAP](ROADMAP.md) · [ADR-0009](ADR-0009-approval-gate-risk-wiring.md)

> 状态口径与 [tests/acceptance-checklist.md](../tests/acceptance-checklist.md) 一致：
> **[已验证]** = 纯逻辑已落地并通过 `cargo test --workspace`；
> **[待接入]** = 纯逻辑就绪，真实后端在后续里程碑接线。

## 1. 已交付能力

### M0 · 选型验证
- 本地模型实测通过：Qwen2.5-7B-Instruct Q4_K_M 在 Apple Silicon 产出正确 tool-call
  （见 [ADR-0004](ADR-0004-local-first.md)、`contracts/VERSION_BASELINE.md`）。
- 引擎幂等结论落地：SPIKE-1 证实 Pi RPC 无原生幂等，幂等责任上移宿主 `ais-agentd`
  的 `idempotency_key`（[engine-idempotency.md](../tests/contracts/engine-idempotency.md)）。
- 版本基线锁定（[VERSION_BASELINE.md](../contracts/VERSION_BASELINE.md)）：
  Ubuntu 26.04/24.04、Node v26.11.1、`pi-coding-agent` 1.1.0、llama.cpp 0.6.0。

### M1 · 骨架 / rootfs / qcow2 / 端到端 demo
- **Workspace 骨架**：`core`（`ais-core`）+ 六个系统服务（`ais-agentd`、`ais-policyd`、
  `ais-served`、`ais-consoled`、`ais-snapd`、`ais-otad`）+ `console` 工作台 + `contracts/`
  契约 Schema + `distro/` 发行脚本 + `tests/` 验收/故障注入/引擎契约。
- **rootfs / qcow2 发行制品**：`distro/build.sh` + `bootstrap.sh` 产出 `rootfs.tar`，
  `make-qcow2.sh` 装配出可启动 `agent-os.qcow2`（arm64，GRUB EFI 双分区）。
- **端到端 demo 链路**：`examples/e2e-demo/` 提供「本地 llama-server → ais-served 路由 →
  ais-agentd 状态机 → 本地 tool-calling → ais-policyd 受控审批」三阶段演示。
- **状态机与审计**：`TaskStatus` / `Risk` / `Budget` / `transition` 迁移表，未知故障一律
  `AwaitingHuman`，禁止无限重试。

### M2 · 审批闭环 + 变更闭环（纯逻辑 [已验证]）
- **风险分级**：`classify_risk` 识别 `pkg.install` / `service.restart` / `system.*` 命名空间
  为 L2，未知动词保守归 L2，防注入诱导高危调用绕过审批（[ADR-0009](ADR-0009-approval-gate-risk-wiring.md)）。
- **签名审批**：`ApprovalGate` 哈希绑定 / TTL / nonce 一次性 / 双人须不同审批人；
  nonce 以 `(nonce, approver)` 为键防跨人重放。
- **审批守卫接线**：`NeedsApproval → Executing` 由审批门拦截，未批迁移被拒且状态不变。
- **变更闭环**：`ExecutionContext` 快照前置（无快照拒绝）→ `ensure_snapshot` → `apply_change`
  → 失败自动回滚；可靠回滚 `rollback_verified` 重算校验和，不匹配返回 `ChecksumMismatch`
  且不登记、可重试；全程审计轨迹。计划哈希 `plan_hash` 对内容/顺序/版本敏感。

### M3 · 故障注入 + 原子 OTA + 快照回滚（纯逻辑 [已验证]）
- **故障注入**：F4（TTL 过期）、F5（nonce 重放）、F6（验证失败回滚）、F7（回滚失败转人工）
  已自动化实测；`ais-served` 纯逻辑熔断器覆盖 F9（连续超时熔断 → 半开冷却 → 恢复）。
- **原子 OTA（A/B 双槽）**：`ais-otad` 槽位状态机 + `verify → stage → activate → rollback`
  五步；签名/哈希/槽位约束校验；禁止写 Active 槽；`confirm_boot` 后不可回滚；引导失败自动
  回滚恢复原 Active；`boot_attempts` 单调递增供看门狗。
- **快照回滚**：`Snapshot::full` 携「时间戳 + 版本 + 校验和」，回滚幂等且可核对一致性。

## 2. 安全声明

本节为预览发布承诺，对应代码层的「未批不执行」红线（已由 ADR-0009 闭环并离线单测回归）：

- **未批不执行**：L2/L3 gated 任务未经 `approve()` 不得从 `NeedsApproval` 迁移到
  `Executing`；风险分级结论决定是否需要审批，审批结论决定是否放行执行。
- **双人审批**：双人审批须两个**不同**审批人各自独立消费同一请求 nonce，同一人重复签名
  只计一人；`(nonce, approver)` 防跨审批人重放。
- **默认拒绝**：`ais-consoled` 能力位掩码校验，`InputInject` 未授权绝不注入；未匹配
  工具命名空间保守归 L2；未知故障一律 `AwaitingHuman` 而非自动放行。
- **待接入项**：真实 ed25519 验签（当前签名仅长度占位）、真实合成器/沙箱/文件系统后端，
  在 M2/M3 运行时接线完成前，本预览**不承诺生产级安全边界**。

## 3. 已知限制

- **本地 7–8B 模型**：需 `llama-server --ctx-size ≥ 32768`（Pi system prompt 含 skills 约
  10K tokens）；x86 / 无 GPU 场景的 tool-calling 质量仍列为风险（RISK_REGISTER R-02）。
- **arm64 qcow2**：必须用 `qemu-system-aarch64`（AAVMF 固件）启动，普通 x86 QEMU 无法
  引导 aarch64 内核（见 `distro/make-qcow2.sh` 文末启动示例）。
- **qcow2 启动已验证**：`distro/build-out/images/agent-os.qcow2`（arm64，约 400MB，去除了虚拟机无用的 linux-firmware）已用 QEMU
  `-M virt` + `-kernel/-initrd` 直导**完整引导到 Ubuntu 24.04 LTS**（内核 → initramfs → 根分区挂载 → systemd 全链路实证通过，见
  [DEVMODEL](../distro/DEVMODEL.md)）。**注意**：纯 QEMU 下 GRUB **独立**直启（不直导内核）暂不可行——`grub-efi-arm64` 发行包
  缺 virtio/ahci 等底层磁盘控制器驱动（非脚本缺陷，已实测证伪 virtio-blk/virtio-scsi 两条路）；真机 U-Boot/EDK2 自带块设备驱动则无此问题。
  发布形态采用 `-kernel/-initrd` 直导（已实证），或待需要时自编译 grub 补驱动。
- **SQLite 持久化已落地**：`ais-agentd` 新增 `SqliteStore`（rusqlite `bundled`，SQLite WAL +
  检查点），`AgentDaemon::open(StoreConfig::Sqlite{..})` 启用；默认 `new()` 仍内存（M1 语义不变）。
  兑现 F1（崩溃后最近检查点恢复）、F3（审批等待恢复）、F10（写失败不宣称完成）三个故障注入用例，
  见 [CHECKPOINT-DESIGN](CHECKPOINT-DESIGN.md)。数据库路径 `/var/lib/ais/agentd/agentd.sqlite3`（发行版运行时），
  测试用 `AIS_AGENTD_DB` 或内存覆盖。
- **运行时接线（部分落地）**：`ais-agentd/main.rs` 已接线为常驻服务入口（读 `AIS_AGENTD_DB`
  → SQLite/内存 → 启动自检 → 常驻，实测通过）；6 个 systemd unit 模板（`distro/systemd/`）+
  `config.schema.json` + `config.toml.example` 已产出。其余 5 服务的 `main.rs` 仍占位，且
  服务间 JSON/socket RPC（`contracts/agentd.yaml` 的 6 个 rpc 方法）未实现，属下一里程碑。
- **桌面工作台**：`console` 仅纯逻辑核心（时间线/审批卡/通知）；`libcosmic/GTK4` GUI 未实现。
- **签名/验签**：`ApprovalGate`、`ais-otad` 签名为长度占位校验，真实 ed25519/本地密钥验签
  属 M2/M3。
- **未做**：品牌查重、法务许可结论、对外公开分发（见 README「不在本骨架内」、OPEN_QUESTIONS Q1/Q5）。

## 4. 升级 / 回滚

- **OTA**：A/B 双槽，升级须 `verify → stage → activate` 顺序；`activate` 切槽后失败可
  `rollback` 恢复原 Active；`confirm_boot` 落定 `Booted` 后升级不可逆收敛。
- **变更回滚**：所有 L1/L2 步骤须先快照后变更，失败自动回滚到最近快照（校验和一致才放行）。
- 运行时脚本（`distro/ota/upgrade.sh`、`distro/ota/rollback.sh`）当前为骨架占位，M3 实装。

## 5. 验证与测试现状

- `cargo test --workspace` 全绿（纯逻辑单测，无网络/系统调用）。
- 文本契约/验收/故障注入套件见 `tests/`：[acceptance-checklist.md](../tests/acceptance-checklist.md)、
  [fault-injection.md](../tests/fault-injection.md)、`contracts/{engine-contract,engine-idempotency,approval-matrix}.md`。
- `bash scripts/check.sh` 静态自检可用。

## 6. 后续（M5+ / 范围冻结）

见 [ROADMAP.md](ROADMAP.md) M4–M5 清单与 [OPEN_QUESTIONS.md](OPEN_QUESTIONS.md) 未决项
（品牌查重、桌面基点 COSMIC 评估、edge/mini 变体、语音入口、开源分发节奏）。
