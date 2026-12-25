# 引擎幂等性契约（SPIKE-1 结论 + 宿主侧幂等）

> 结论性文本稿：记录 SPIKE-1 对 Pi 双引擎的幂等性实证结论，以及由此沉淀到
> `ais-agentd` 宿主侧的幂等契约。与 [`engine-contract.md`](engine-contract.md) 的
> 「三要点」互补，本文件只聚焦「幂等」这一条横切关注点。

## 1. SPIKE-1 已证结论

1. **Pi RPC 引擎不提供原生幂等**：以相同 `runId` / 相同提交负载重复提交时，
   RPC 引擎不保证只执行一次，可能产生重复副作用；「重复提交」的语义由调用方自行保证。
2. **Pi Durable 引擎（实验性）幂等语义不稳定**：其幂等依赖实验性 API，不宜作为
   M1 的可靠去重依据；M1 采用「宿主侧幂等」作为唯一可信边界。
3. 结论：**幂等责任上移到宿主（ais-agentd）**，Pi 引擎只负责「一次运行」；
   「同一次任务是否已经提交 / 提交后是否重复执行」由 `idempotency_key` 在宿主侧
   去重判定，不依赖底层引擎的重放保护。

## 2. 宿主侧幂等契约

- 唯一键：`TaskSpec.idempotency_key`（见 `core` 的 `ais-core` 公开 API）。
- 语义：同一 `idempotency_key` 的重复 `submit` 必须返回**首次提交得到的 task_id**，
  且**不创建新任务**、不产生第二次副作用。
- 实现落点：`services/ais-agentd/src/lib.rs` 中 `AgentDaemon::submit` 用
  `idempotency: HashMap<idempotency_key, task_id>` 做内存去重（M1 内存版，M2 换
  SQLite WAL + 持久化后仍保持同一语义）。

## 3. 契约测试用例（与 engine-contract.md 第 5 条对齐）

| 编号 | 场景 | 期望 |
|---|---|---|
| I-1 | 同一 `idempotency_key` 连续 `submit` 两次 | 两次返回同一 task_id，任务表只含 1 条，无第二条副作用 |
| I-2 | 不同 `idempotency_key` 提交同类任务 | 各建一条任务，互不去重 |
| I-3 | `resume` 复用同一 runId 两次（对应 engine-contract 第 5 条） | 不产生两份副作用 |
| I-4 | 崩溃重启（kill -9）后以同 key 重提 | 从检查点恢复，已提交步骤不重复（M2 SQLite 后验证） |

## 4. 边界与未决

- 本契约只覆盖「任务提交」层幂等；步骤级幂等（同一步骤重放）由 `contracts/plan.schema.json`
  与 `plan_hash`（计划指纹）+ 审批绑定共同保障，属 `ais-policyd` / `ais-agentd` 协作面。
- 「引擎侧是否在极端情况下仍可能产生重复事件」不在 M1 承诺内，留待 M2 故障注入
  `tests/fault-injection.md` 的 F2 用例验证。
