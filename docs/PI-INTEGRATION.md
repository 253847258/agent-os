# Pi 原生化设计（PI-INTEGRATION）

> 状态：**设计提案（未实现）** · 日期：2026-12-25
> 定位：agentd 如何**常驻调度 Pi**，把「无 daemon 的会话式 CLI」变成「可调度、可恢复、
> 幂等的系统级智能体引擎」。
> 代号来源：`pi`（`earendil-works/pi`，MIT）无 daemon 模式；`--mode rpc` 只是**输出格式**，
> 不是常驻服务。SPIKE-1 已证实 Pi RPC **无原生幂等**，幂等责任上移宿主 `ais-agentd`。
>
> 本文只写**设计**，不改代码；字段/命令/状态映射均落到可实施粒度。

---

## 1. 结论摘要（TL;DR）

| 问题 | 结论 |
|---|---|
| 谁来常驻 | 只有 `ais-agentd` 常驻；Pi 是**每次任务按需拉起的子进程**，短命/可回收 |
| Pi 进程形态 | `pi --print -p --mode rpc --session <task_id>`（或 Pi SDK），生命周期 = agentd 一次状态推进段 |
| 会话持久化 | 靠 Pi 自己的 session JSONL（`--continue` / `--resume` 跨进程恢复上下文） |
| provider/模型 | `ais-served.decide` 定 Local/Cloud，映射到 `pi --provider` 与 `~/.pi/agent/models.json` |
| 幂等 | Pi RPC 无 requestId 幂等 → 全部由 `ais-agentd` 的 `idempotency_key + SQLite` 兜底 |
| 崩溃恢复 | agentd 检查点（每步迁移后落盘）+ Pi session JSONL 双保险，`--continue` 续跑 |
| systemd | 并入/伴随 `ais-agentd.service`，新增 `ais-pi.socket`（引擎激活）可选 |

---

## 2. 背景与现状

### 2.1 Pi 的本质约束（SPIKE-1 已证）

- Pi **不是 daemon**：它是一个会话式 CLI。`--mode rpc` 只是把交互从 TTY 换成
  NDJSON/事件流，进程仍是「跑完即退」或「一个会话内循环」。
- **会话是持久化的**：决策上下文靠 session JSONL 落盘，**逐条目原子刷写，SIGKILL 不损坏**；
  `--continue`（恢复最近会话）与 `--resume <id>`（恢复指定会话）可**跨进程**恢复上下文。
- **RPC 层无原生幂等**：无 `requestId` 去重，重放同一请求会再次执行 → 副作用重复。
  结论（ADR-0002）：幂等由宿主 `ais-agentd` 的 `idempotency_key` 表实现，与 ADR-0003
  的「宿主治理」一致。

### 2.2 ais-agentd 现有能力（已实现）

`services/ais-agentd/src/lib.rs` 提供（详细见 `docs/CHECKPOINT-DESIGN.md`）：

- 任务状态机：`TaskStatus` 12 态，`Queued → Planning → NeedsApproval → Executing →
  Verifying → (Completed | RollingBack → RolledBack | Failed | …)`。
- 幂等去重：`submit_inner` 用 `idempotency_key`，同 key 重放返回既有 `task_id`，不重复建任务。
- 审批守卫：L2/L3（`submit_gated`/`submit_plan`）的 `NeedsApproval → Executing` 必须
  先 `approve()`，否则 `SubmitError::ApprovalRequired`。
- SQLite WAL 持久化：`AgentDaemon::open(StoreConfig::Sqlite{..})` 启用，每步迁移动
  单事务落盘，恢复读最近 COMMIT（F1/F3），写失败不宣称完成（F10）。
- JSON socket RPC：`rpc.rs` 已实现 `submitTask` / `getStatus` / `requestApproval` /
  `grantApproval` / `cancelTask`（`listEvents` 待审计表落地）。

### 2.3 缺口

agentd 目前是**纯状态机 + 纯路由**，没有「真正执行智能体」：`Executing` 阶段空挂，
没有拉起 Pi、没有把 Pi 结果回填到任务状态。本文补的就是这一段。

---

## 3. 总体架构

```
                 ┌─────────────────────────────────────────────┐
                 │              ais-agentd（常驻）               │
                 │                                             │
   submitTask ─► │  TaskStore(SQLite WAL)  ◄── 检查点/幂等/审批 │
                 │        │                                    │
                 │        ▼                                    │
                 │  Executor（本文新增，非新增服务）               │
                 │   spawn → poll ──► 回收 → 回填                │
                 └────────┼──────────────────┬──────────────────┘
                          │ spawn            │ decide(provider/model)
                          ▼                  ▼
                 ┌──────────────────┐   ┌─────────────┐
                 │ pi 子进程（短命）  │   │ ais-served  │
                 │ --session=task_id│   │ decide→Local │
                 │ --continue/…     │   │      /Cloud  │
                 └────────┬─────────┘   └──────┬──────┘
                          │ session JSONL 持久化│
                          ▼                    ▼
                 ~/.pi/agent/sessions/    本地 llama (OpenAI)
                       （崩溃可恢复）        / 云端 deepseek (pi-ai)
```

要点：

1. **只有 agentd 常驻**，不新增常驻引擎进程。Pi 子进程由 agentd 在 `Executing` 阶段
   按任务拉起，跑完（或超时）即回收。Pi 的「长驻」能力由 agentd 的进程管理器表达式，
   不依赖 Pi 自身 daemon 化。
2. **会话即任务**：`--session <task_id>` 让 Pi 的会话 ID = agentd 的 task_id，两边状态
   直接对齐，省一层 ID 映射。
3. **结果回填**：Pi 子进程退出码 + 事件流/终态摘要回写到 agentd，触发状态机推进
   （`Executing → Verifying → …`）。

---

## 4. 任务状态机 ↔ Pi 子进程生命周期映射

agentd `TaskStatus` 的推进与 Pi 子进程的「起/活/停」严格对齐。每段 Pi 进程 = agentd
一次**执行段**，而非整个任务。

| agentd 状态迁移 | Pi 子进程动作 | 会话状态 | 回填动作 |
|---|---|---|---|
| `Queued → Planning` | 不拉进程（或拉一次只读规划段，见 4.1） | 无 / 建立 | — |
| `Planning → NeedsApproval` | （计划生成完毕，进程退出） | 写入 session | 计划写回 |
| `NeedsApproval → Executing` | **spawn** 首次执行段 | `--continue`/`--session` | — |
| `Executing`（多轮） | 进程内循环推进多步；每步经 agentd 鉴权 | 逐条刷 JSONL | 步级结果 |
| `Executing → Verifying` | 进程结束（正常退出） | 封存 session | 裁决/验证结果 |
| `Verifying → Completed` | 不拉进程 | 只读 session | 终态 |
| `Verifying → RollingBack → RolledBack` | （snapd 回滚，非 Pi） | 只读 | 回滚证据 |
| 任意 → `Failed` / `AwaitingHuman` | kill 子进程（若活着） | 保留 session（可诊断） | 错误摘要 |

### 4.1 执行段粒度：一个「计划步骤」= 一次 Pi 子进程（推荐）

推荐把 Pi 进程粒度定在 **`PlanStep`** 级（`plan.rs::PlanStep { id, kind, tool, argv, risk, timeout_ms, rollback, verify }`）：

```
for step in plan.steps {
    spawn pi --print -p --mode rpc \
         --session {task_id}:{step.id} --provider {p} --model {m} \
         -- "<step.tool> <argv…>"
    // 等退出；按 timeout_ms 超时 kill
    // 回填 step 结果；kind=Change 且失败 → 触发 snapd rollback
}
```

理由：与 CHECKPOINT-DESIGN §2「检查点粒度 = 每步状态迁移后」对齐；一个 step 一次进程
使崩溃窗口最小（进程边界天然是检查点），`rollback`/`verify` 语义也落在步级。

> 备选：整任务一个长进程循环多步。优点少、崩溃窗口大（单进程内多步副作用难以逐段
> 落盘对齐 agentd 检查点），**不推荐**，仅作降级。

### 4.2 会话 ID 约定

- agentd `task_id`：`TaskSpec.id`（契约 `task.id`，建议 UUIDv7）。
- Pi 会话：`--session {task_id}`（单段任务）或 `--session {task_id}:{step.id}`（步级）。
- 崩溃恢复：Pi 侧 `--continue`（恢复最近）够用；若 agentd 需精确续跑，用
  `--resume {task_id}:{step.id}` 定点恢复该步会话。
- 会话目录：`~/.pi/agent/sessions/`（Pi 约定；发行版下 `ais` 用户的 HOME 指向
  `/var/lib/ais`，见 §8 systemd）。

---

## 5. provider / 模型选择（ais-served → Pi）

### 5.1 决策链路

```
agentd(Executing 前) ──► ais-served.decide / decide_with_breaker(cfg, sensitive, local_healthy, budget)
                               │
                 ┌─────────────┴──────────────┐
              Backend::Local              Backend::Cloud
                     │                          │
                 local_endpoint           cloud_provider
          http://127.0.0.1:8080/v1        "deepseek"（经 pi-ai）
                     │                          │
                     ▼                          ▼
        pi --provider ais-local-llama   pi --provider deepseek
                     └─────────────┬────────────┘
                                   ▼
                        ~/.pi/agent/models.json 命中对应 provider 条目
```

### 5.2 映射规则

| ais-served 产出 | Pi 参数 | 模型清单（`~/.pi/agent/models.json`） |
|---|---|---|
| `Backend::Local` | `--provider ais-local-llama --model <本地模型>` | 新增 `ais-local-llama` 条目：`type: openai-completions`，`baseUrl = http://127.0.0.1:8080/v1`，dummy key，模型如 `qwen2.5-7b` / `deepseek-7b`（4–6bit，见 `models/README.md`） |
| `Backend::Cloud` | `--provider deepseek --model <云端模型>` | 复用/新增 `deepseek` 条目：走 pi-ai 云 provider，模型如 `deepseek-chat` |

- `sensitive=true` 且本地不可用 → `decide` 直接报错（`sensitive task requires local...`），
  agentd **不拉起 Pi**，转 `AwaitingHuman`；不回退云端。
- 熔断（`decide_with_breaker` 返回 circuit open / half-open 未放行）→ 同样不拉 Pi，转
  `AwaitingHuman`，避免在熔断期继续打后端。
- `models.json` 由发行版引导（bootstrap）按 `ais-served` 的配置渲染落盘，**不手工维护**；
  本地模型清单见 `models/README.md`，下载/校验走 `models/fetch.sh`（M1 实装）与
  `contracts/VERSION_BASELINE.md`。

> 当前 `services/ais-served/src/main.rs` 与 `rpc.rs` 已把 `decide` 暴露成 JSON RPC；
> agentd 侧新增一个 `serve_rpc` 客户端调用 `decide`，拿 `Backend` 后组装 Pi 的
> `--provider/--model`。路由决策与执行分离（决策在 served，接线在 agentd），与
> ARCHITECTURE-NOTES §2.3/§2.4 的边界一致。

---

## 6. 幂等与崩溃恢复

### 6.1 幂等分层（Pi 无原生幂等，全由 agentd 兜底）

```
L1 提交去重：submitTask(idempotencyKey) → 命中即返回既有 task_id
L2 迁移幂等：transition(task_id, to) 乐观锁（WHERE task_status = :old）
L3 副作用去重：Pi 子进程「同一 step 不二次 spawn」——由 agentd 的「每步迁移后落盘」
             检查点保证：崩溃重启后，已落盘的 step 标记 completed，不会重放该 step 的 spawn
```

SPIKE-1 结论落在 L1/L2（`idempotency_key` 唯一索引 + 迁移乐观锁，见 CHECKPOINT-DESIGN
§4.2）。**本文新增 L3**：Pi 进程的 spawn 本身是「副作用」，必须受 agentd 检查点约束，
否则「agentd 已推进 `Executing`，但 Pi 还没跑/已跑一半」时崩溃，重启可能重发 spawn。

### 6.2 崩溃恢复时序（agentd 检查点 × Pi session JSONL 双保险）

以步级执行段为例：

```
t0  agentd: Executing，commit「step s 开始」检查点
t1  agentd: spawn pi --session {task_id}:{s.id} --
t2  pi:     单步执行，session JSONL 逐条原子刷写
t3  pi:     退出(0)
t4  agentd: 读 pi 退出码 + session 终态摘要 → commit「step s 完成」检查点
--- 崩溃点分析 ---
崩溃于 t0~t1 之间：检查点=Executing、step 未开始 → 重启后 re-spawn（幂等安全：未 commit 完成）
崩溃于 t2 期间：  pi 被连坐杀死；session JSONL 至少保有已刷条目 → 重启后
                 `--resume {task_id}:{s.id}` 续跑该步，而非从头重放
崩溃于 t3~t4 之间：pi 已成功但 agentd 未落盘「完成」。重启后重跑该 step —— 若无幂等保护
                 会重复副作用。→ 用 step 的 `verify` 命令（`test -f b` 等）作为
                 「已发生」判据：verify 通过则视为已完成、跳过重放。
```

关键设计：

1. **`verify` 是复活判据**：`PlanStep.verify`（Change/Verify 且 ≥L2 必填）在崩溃恢复时
   先执行；通过 → 判定该 step 已生效，直接推进，不重发 Pi spawn。这补上了 pi 侧无原生
   幂等的最后一环（L3 副作用的「至少一次 + verify 幂等」）。
2. **`--resume` 优先于 `--continue`**：agentd 精确知道 `task_id:step.id`，用 `--resume`
   定点续跑；`--continue`（恢复「最近」）仅作缺省兜底，避免误恢复到别的任务会话。
3. **超时强制回收**：`PlanStep.timeout_ms` 到时 `kill`（SIGTERM→宽限→SIGKILL）。Pi
   session JSONL 逐条原子刷写保证 SIGKILL 不损坏，可安全续跑。
4. **`AwaitingHuman` 保护**：未知故障（`on_unknown_fault`）一律转 `AwaitingHuman`，不
   自动重拉 Pi，符合 ARCHITECTURE-NOTES §3「禁止无限重试」。

### 6.3 与 CHECKPOINT-DESIGN 的关系

- agentd 持久层**不改**：仍是「每步状态迁移后单事务落盘」的三表（tasks/idempotency/gated
  + approvals + 可选 state_events）。
- 新增的是**执行器侧**「step 完成 / verify 幂等」两个检查点判定，落在 `Executor` 模块内，
  复用 `state_events`（`source` 加 `"pi_exec"` / `"pi_verify"`）审计 Pi 进程的起停。

---

## 7. systemd 引导

发行版下 `ais-agentd.service`（见 `distro/systemd/ais-agentd.service`）已是常驻、低权限
（`User=ais`）、只读根 + 仅写 `/var/lib/ais`、`Restart=on-failure`。Pi 作为**子进程**被
agentd 拉起，无需独立常驻 unit，但推荐两块增量：

### 7.1 并入 ais-agentd.service（主方案）

Pi 子进程继承 agentd 的沙箱，不需要单独 unit。增量仅一处：为 Pi 会话与模型清单提供
可写路径。

```ini
[Service]
# 追加：Pi 会话（~/.pi/agent/sessions）与模型清单（~/.pi/agent/models.json）落盘路径。
# 发行版下 ais 用户的 HOME=/var/lib/ais，Pi 约定路径即 /var/lib/ais/.pi/agent/。
ReadWritePaths=/var/lib/ais /var/lib/ais/.pi
Environment=PI_HOME=/var/lib/ais/.pi
Environment=PI_MODELS=/var/lib/ais/.pi/agent/models.json
Environment=PI_SESSIONS=/var/lib/ais/.pi/agent/sessions
# 追加：执行段依赖 af_unix（agentd↔served RPC）；无网络出站（Cloud 走 served，不直连）。
RestrictAddressFamilies=AF_UNIX
```

> 注意：本地推理（llama.cpp server）通常在**另一个** unit（或系统服务）跑 OpenAI 兼容
> 端点；agentd 进程本身保持 `AF_UNIX`，云端回退经 `ais-served` 中转，agentd 不持有
> 公网能力（保持 THREAT-MODEL 的最小权限）。

### 7.2 可选：ais-pi.socket（引擎激活）

若希望把「Pi 可执行文件就绪 / 首个会话拉起」做成显式生命周期，新增一个 socket 激活
unit，避免 agentd 在没有任务时也预拉起 Pi：

```ini
# distro/systemd/ais-pi.socket
[Unit]
Description=Agent OS Pi engine activation socket
PartOf=ais-agentd.service

[Socket]
ListenStream=/run/ais/pi.sock
SocketUser=ais
SocketGroup=ais

[Install]
WantedBy=ais-agentd.service
```

> 评估：MVP **不需要**，Pi 本身就是按需短命子进程；socket 激活仅在「Pi 冷启动成本
> 显著」时才有收益。先并入 7.1，7.2 作为后续优化保留。

---

## 8. 数据与路径约定

| 项 | 路径 / 字段 | 说明 |
|---|---|---|
| agentd 状态库 | `/var/lib/ais/agentd/agentd.sqlite3` | `AIS_AGENTD_DB` 覆盖（CHECKPOINT-DESIGN §3.2） |
| Pi 会话 | `/var/lib/ais/.pi/agent/sessions/` | session JSONL；`--session {task_id}[ :{step.id}]` |
| Pi 模型清单 | `/var/lib/ais/.pi/agent/models.json` | `ais-local-llama` / `deepseek` 两 provider |
| RPC socket | `/run/ais/agentd.sock`、`/run/ais/served.sock` | 服务间 JSON over unix socket（ADR-0010） |
| 本地推理端点 | `http://127.0.0.1:8080/v1` | `ServeConfig.local_endpoint` 默认值 |

---

## 9. 待决（Open Questions）

1. **Pi 进程粒度**：本文推荐**步级**（一个 `PlanStep` 一次进程）；是否要用「整任务长进程
   循环多步」需在执行侧 POC 后用「崩溃窗口 vs 冷启动成本」再定稿。
2. **SDK vs CLI**：任务文案允许「Pi SDK」替 `pi --print -p --mode rpc`。当前骨架无
   Pi SDK 依赖（Rust 侧无 pi-ai / pi sdk crate 声明），MVP 以**子进程 CLI**为准，
   SDK 作为后续可选（需评估 Rust binding 成熟度 + 交叉编译）。
3. **`--resume` 语法的实际参数名**：需在 SPIKE-1 真机/版本基线上核实（`--continue` 已证，
   `--resume <id>` 的精确 flag 名以锁定版本为准，写入 `contracts/VERSION_BASELINE.md`）。
4. **verify 幂等是否覆盖全部 step**：L1 的 `Change` step 可能无 `verify`（计划校验仅
   ≥L2 强制）。崩溃后 L1 无 verify 的 step 如何判「已发生」？建议：L1 无 verify 的
   step 在恢复时**一律重放**（L1 只读/低险，重放安全），需在 executor 测试固化。

---

## 10. 关联

- `docs/CHECKPOINT-DESIGN.md`：agentd 检查点/幂等/SQLite 的落地设计（本文复用其 L1/L2）。
- `docs/ARCHITECTURE-NOTES.md` §2.2/§2.4：agentd/served 边界与接线约定。
- `docs/ADR-0001`（Pi 唯一内核）、`ADR-0002`（Pi RPC 实测 + SPIKE-1 结论）、
  `ADR-0010`（JSON socket）、`ADR-0009`（审批守卫接线）。
- `contracts/agentd.yaml`（task/status/rpc）、`contracts/served.yaml`（decide 路由）。
- `models/README.md`（本地模型清单）、`examples/e2e-demo/README.md`（`pi --provider`
  与 `models.json` 的既有用法佐证）。
