# 架构备注（ARCHITECTURE-NOTES）

> 本文记录**当前（M1 纵切进行中）已落地**的服务实现、职责、边界与下一步。
> 与规划方案骨架一致：六个系统服务 + 一个 Rust 工作台 + 公共 crate `ais-core`。
> 所有服务 `src/lib.rs` 均为**纯逻辑、可离线单测**实现，`main.rs` 为 M1 最小占位
> （打印后退出，尚未接入 systemd / 真实后端 / 网络）。

## 1. 一览

```
用户 → Rust 工作台 (ais-console)
            │（只录入、不判定）
            ▼
       ais-agentd —— 任务/计划/状态机/审计（依赖 ais-core）
            ├─ ais-policyd —— 风险分级 + 签名审批（依赖 ais-core）
            ├─ ais-served  —— 本地优先/云端回退路由（依赖 ais-core）
            ├─ ais-consoled —— 桌面授权安全桥（默认拒绝）
            ├─ ais-snapd   —— 变更前快照 + 回滚（依赖 ais-core）
            └─ ais-otad    —— A/B 镜像级 OTA + 签名校验
       公共 crate：core（crate 名 ais-core）
```

## 2. 已实现服务与职责（M1 纯逻辑层）

### 2.1 core（`ais-core`）
- 共享领域类型与状态机：`Risk`、`TaskStatus`、`StepKind`、`Budget`、`TaskSpec`。
- 状态迁移：`TRANSITIONS` 迁移表、`TERMINAL` 终态、`transition` / `can_transition`、
  `on_unknown_fault`（未知故障非终态一律 `AwaitingHuman`）。
- 单测覆盖：主链路迁移、非法迁移拒绝、未知故障转人工、全状态有出边或为终态、预算缺省可用。

### 2.2 ais-agentd —— 系统级任务网关
- `lib.rs`：`AgentDaemon` 内存任务表 + `idempotency_key`（宿主侧幂等去重，因 SPIKE-1
  证实 Pi RPC 无原生幂等）；状态迁移经 `ais-core::transition` 校验，其中 gated 任务
  （L2/L3，经 `submit_gated`/`submit_plan` 启用）的 `NeedsApproval → Executing` 由
  agentd 内嵌的审批守卫（`approvals: HashMap<String, bool>`）拦截：未经 `approve()` 则
  返回 `SubmitError::ApprovalRequired` 且状态不变（见 §2.3、ADR-0009）。
- 接线约定：agentd **不直接依赖** ais-policyd；真正的审批判定在 policyd 的
  `ApprovalGate`，放行后由调用方转调 agentd `approve()` 写入布尔标记解锁执行——
  即「分级结论在 policyd，接线解锁在 agentd，判定与执行分离」。
- `plan.rs`：`Plan` / `PlanStep` 与 `validate_plan` 安全约束（空计划/版本/L3 一律拒绝、
  Change|Verify 且 ≥L2 需 rollback+verify）、自写 FNV-1a 稳定 `plan_hash` 指纹。
- 边界：M1 用内存表，M2 换 SQLite WAL + 检查点；计划校验为纯逻辑，真实执行器未接入。
- 崩溃恢复（F1/F3）的持久化接入设计见 `docs/CHECKPOINT-DESIGN.md`：检查点粒度（每步
  状态迁移后）、SQLite WAL 选型、最近检查点恢复、审批 TTL 用 wall-clock、默认内存的可选
  持久层 trait（`TaskStore`）与建表/方法签名。该设计未落地代码，F1/F3 在
  `tests/fault-injection.md` 标注为「已设计、待 SQLite 落地后自动化」。

### 2.3 ais-policyd —— 策略与签名审批
- `lib.rs`：`ApprovalGate` 审批状态机（哈希绑定、TTL、nonce 一次性、双人须不同审批人、
  签名长度占位校验）。nonce 一次性以 `(nonce, approver)` 二元组为键（同一 nonce 不同
  审批人互不串联，双人审批各自独立消费），见 ADR-0009。
- `risk.rs`：`classify_risk`（L0–L3）+ `forbidden_command`（禁止命令清单），纯函数离线可测。
  `classify_risk` 显式识别工具命名空间 `pkg.install` / `service.restart` / `system.*`，
  未匹配命名空间回退到命令名判定。
- **审批门与状态机关系（安全红线）**：
  - 状态机只表达「**能到哪**」——`TRANSITIONS` 表描述 `NeedsApproval → Executing` 为
    合法迁移候选；
  - 审批门表达「**满足什么条件才能跳**」——判定逻辑在 policyd 的 `ApprovalGate`：
    须同时满足 approver 有效 + 签名/哈希绑定 + 对应 `(nonce, approver)` 未消费 + TTL
    未过期；放行后由调用方转调 agentd `approve()` 解锁，agentd 侧布尔标记守卫据此放行
    `NeedsApproval → Executing`，否则拒绝迁移（停留 `NeedsApproval` 或转 `AwaitingHuman`）。
  - 二者同源接线：分级结论影响是否需要审批，审批结论决定是否放行执行，执行器不参与
    审批判定（见 ADR-0003、ADR-0009）。
- 边界：签名当前为长度占位；真实 ed25519/本地密钥验签在 M2 接入。

### 2.4 ais-served —— 本地推理 + 云端回退路由
- `decide` 路由决策：敏感任务强制本地（本地不可用则报错不回退）、本地优先、按预算回退云端。
- 边界：仅决策逻辑；llama.cpp / Ollama 与 pi-ai 后端未接入（main 占位）。

### 2.5 ais-consoled —— 桌面授权安全桥
- `AuthorizationBroker`：签发带 TTL 令牌、能力位掩码校验、nonce 一次性、默认拒绝
  （尤其 `InputInject` 未授权绝不注入）。`Capability::{ScreenCapture,InputInject,ClipboardRead}`。
- 边界：无真实合成器/系统调用；桌面合成器接入未做。

### 2.6 ais-snapd —— 快照与回滚
- `SnapshotStore`（按 path 查最新）+ `ExecutionContext`（ensure_snapshot → apply_change →
  失败自动 rollback，全程审计日志）；回滚受 `ais_core::transition` 约束。
- 边界：纯内存、无真实文件系统；btrfs/overlayfs 后端未接入。

### 2.7 ais-otad —— A/B 镜像级 OTA
- `Otad` 槽位状态机（`Slot::{Active,Standby,Booting,Failed}`）+ `verify → stage → activate
  → rollback` 流程；`verify_manifest` 做签名占位/哈希/槽位约束。
- 边界：仅逻辑；真实镜像下载、SHA-256 计算、ed25519 验签由调用方/上层提供。

### 2.8 ais-console —— 桌面工作台（纯逻辑核心）
- `ConsoleState`：只追加时间线（`seq` 单调、`ts_ms` 单调不减）、审批卡（过期过滤、required
  钳制 [1,2]）、通知（按级别稳定排序）、审批提交**只录入不判定**。
- 边界：判定权在宿主（agentd/policyd）；`main.rs` GUI 未实现（`libcosmic/GTK4` 选型待定）。

## 3. 依赖与边界

- 依赖方向：`services/*` 依赖 `ais-core`（`path = "../../core"`）。`console` 若要依赖
  公共 crate，约定位为 `path = "../core"`；当前 `console/Cargo.toml` **尚未**声明
  `ais-core` 依赖，其 `src/lib.rs` 仅在校注中提及 `ais-core / agentd`，未 `use ais_core`
  （审批录入自含字段、不持判定权），是否补依赖属待办而非缺陷。
- 硬边界：`services/*` 只依赖 Ubuntu 底座 + Pi；`console` 只经受控接口调用 agentd；
  本地推理只是 served 的一个后端；模型/执行器不参与审批判定。
- 安全红线（贯穿各 crate）：默认拒绝、L2 必须 rollback+verify、未知故障 → AwaitingHuman、
  禁止无限重试、非特权、无旁路注入。

## 4. 下一步（按路线图）

1. **M1 收尾**：`console` 补 `ais-core` 依赖或明确与工作台解耦；main.rs 从占位接入
   systemd 常驻读取 `/etc/ais/config`；checkpoint 持久化的设计与契约补充。
2. **M1 验收**：按 `tests/acceptance-checklist.md` A1–A4 勾选；`scripts/check.sh` 静态自检。
3. **M2 受控变更闭环**（policyd/snapd/served 的运行时接线 + 真实验签 + 沙箱/出口白名单）。
4. **SPIKE-1 实测结论**已落入 `tests/contracts/engine-idempotency.md`，M0 引擎选型后回填
   `docs/ADR-0001~0002`。
5. 开放问题见 `docs/OPEN_QUESTIONS.md`，风险见 `docs/RISK_REGISTER.md`。

## 5. 测试现状

- 各 crate 均含 `#[cfg(test)]` 单元测试，`cargo test` 应通过（纯逻辑、无网络/系统调用）。
- 文本契约/验收/故障注入套件见 `tests/`（`acceptance-checklist.md`、`fault-injection.md`、
  `contracts/engine-contract.md`、`contracts/engine-idempotency.md`、
  `contracts/approval-matrix.md`）。
