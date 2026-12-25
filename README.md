# 原升 Agent OS · 发行版工程（Skeleton）

> 配套文档：[规划方案 v0.1](../2026-12-24-AgentOS-规划方案.md) · [发布说明](docs/RELEASE-NOTES.md) · 版本 V1.0-preview · 2026-12-24
> **性质**：以 Pi 为智能体内核、Ubuntu 为发行底座的**本地优先、可云回退**智能体电脑系统发行版。
> M0–M4 已全部完成：六个系统服务（`ais-*`）+ 控制台 + PEK 均**已实现并通过测试**，
> arm64 qcow2 镜像已产出并**实证启动到 Ubuntu 24.04**。详见 [发布说明](docs/RELEASE-NOTES.md) 与 [验收清单](tests/acceptance-checklist.md)。

## 当前状态（M0–M4 已完成）

- **代码**：`core`（ais-core 状态机/领域类型）+ 六个系统服务 + `console` + PEK 已实现，
  `cargo test --workspace` **161 用例全绿、0 warning**；PEK `node --test` 15 用例全绿。
- **发行制品**：`distro/build-out/images/agent-os.qcow2`（arm64，约 400MB）已产出，
  经 QEMU 实证**完整引导到 Ubuntu 24.04 LTS**（见 [DEVMODEL](distro/DEVMODEL.md)）。
- **安全红线**：未批不执行、双人审批、默认拒绝，已代码闭环并通过故障注入 F4–F12（见 [ADR-0009](docs/ADR-0009-approval-gate-risk-wiring.md)）。
- 详细能力清单与已知限制见 [RELEASE-NOTES](docs/RELEASE-NOTES.md)。

## 目录导航

| 位置 | 内容 |
|---|---|
| `docs/ROADMAP.md` | M0–M4 16 周路线、里程碑 DoD、负责人 |
| `docs/ADR-*.md` | 8 条架构决策（Pi 内核、Ubuntu 底座、系统级治理、本地优先、Rust 桌面、沙箱安全桥、许可、OTA） |
| `docs/RISK_REGISTER.md` | 风险登记表 |
| `docs/OPEN_QUESTIONS.md` | 评审需确认的 5 个问题 |
| `docs/THIRD_PARTY.md` | 第三方许可清单准入模板 |
| `docs/DEVELOPMENT.md` | 发行版构建/本地开发/CI |
| `docs/LOCAL_MAPPING.md` | 规划章节 ↔ 骨架文件对照 |
| `distro/config/ubuntu.yaml` | 发行底座 + ais 覆盖层清单（唯一事实源） |
| `distro/live/` | live-build / casper 生成可启动 ISO 的脚本骨架 |
| `distro/ota/` | A/B 或原子升级脚本骨架 |
| `distro/profiles/{desktop,mini}/` | 变体清单 |
| `services/*/` | 六个系统服务的接口契约与 main 占位 |
| `console/` | Rust 工作台骨架（libcosmic/GTK4 选型占位） |
| `pi-packages/pek/` | Pi Extension Kit：守卫/脱敏/用量 |
| `models/` | 本地模型清单、下载与校验脚本模板 |
| `config/{policies,skills,workflows,roles}/` | 系统策略 / 技能 / 工作流 / 角色 |
| `contracts/` | 事件/审批/证据/计划 JSON Schema + 版本基线 |
| `tests/` | 验收场景、故障注入、引擎契约 |
| `resources/shipment/` | ISO/镜像发布校验清单 |
| `ISSUES.md` | 立项初始 Issue 列表 |

## 一页架构速览

```
用户 → Rust 工作台 Console → ais-agentd (任务/步骤/预算/审计)
                              ├─ ais-policyd (策略/签名审批)
                              ├─ ais-served (本地推理 + 云端回退)
                              ├─ ais-consoled (桌面授权安全桥)
                              ├─ ais-snapd (快照/回滚)
                              └─ ais-otad (镜像级 OTA)
        └─ Pi 内核 (CLI/RPC/SDK, pi-ai 多模型)
             └─ 每个 Run 一个隔离沙箱 → 用户文件 / 系统（可审计可回滚）
                        发行底座：Ubuntu 26.04 LTS（ISO / 镜像 / A-B）
```

## 开始开发前的三件事（M0）

1. **跑通 Pi + 本地模型**：在 Ubuntu 24.04/26.04 上装 Node 22.19+ 与 Pi，跑通 RPC；装 llama.cpp 或 Ollama，实测一个 7–8B 模型的 tool-calling 质量，写进 `contracts/VERSION_BASELINE.md`。
2. **SPIKE-1 引擎选型**：Pi Durable（实验性）与 `pi --mode rpc` 各写一个最小示例做崩溃注入/幂等/审批阻塞对比，定稿 ADR-0002。
3. **跑骨架自检**：`bash scripts/check.sh`。

## 开发原则（红线）

- 智能体是**系统服务**，不是应用：以 systemd 常驻、非特权用户、签名校验。
- `services/*` 只依赖 Ubuntu 底座 + Pi；`console` 只经受控接口调用 agentd；本地推理只是 served 的一个后端；云端只是 pi-ai 的一个 provider。
- 模型/执行器永不参与审批判定；审批凭证由 policyd 验签、比对哈希、一次性消费。
- 每个 L1/L2 步骤必须有 `verify` 与 `rollback`；未知故障 → `awaiting_human`，禁止无限重试。
- 执行器默认拒绝出网，走代理白名单；本地优先，云端按预算回退并在工作台明确标识。

## 端到端演示

最小闭环可运行示例：本地 llama-server（Qwen2.5-7B）→ ais-served 路由 → ais-agentd 状态机 → 本地 tool-calling → ais-policyd 受控审批。三阶段（直连 served 后端 / 经 Pi 内核 / 受控审批闭环）的运行方法、前置依赖、预期输出与已知边界见 [examples/e2e-demo/README.md](examples/e2e-demo/README.md)。

## 尚未完成（V1 之后）

- **服务间 RPC 已落地**：`ais-rpc` JSON socket 协议层 + 6 服务 `rpc.rs` handler + 6 服务 `main.rs`
  全部接线（各自读 `AIS_<SVC>_SOCK` → `serve_rpc`，已实测 6 进程独立监听）。见
  [ADR-0010](docs/ADR-0010-rpc-json-socket.md) + `contracts/*.yaml` + `distro/systemd/`。
  剩余：`listEvents`（审计事件表，待证据包落地）。
- **真实后端**：ed25519 验签、真实沙箱/文件系统后端、真实 OTA 镜像下载待接线。
- **GRUB 独立直启**：纯 QEMU 下 arm64 需自编译 grub 补 virtio 驱动（`grub-efi-arm64` 发行包缺），
  当前发布用 `-kernel/-initrd` 直导（已实证）；真机 U-Boot 无此问题。
- **未做**：品牌查重、法务许可结论、对外公开分发。
