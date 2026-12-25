# ADR-0010 · 服务间通信选 JSON over Unix Socket

- 状态：**接受** · 日期：2026-12-24

## 背景

六个 `ais-*` 服务（agentd / policyd / served / consoled / snapd / otad）均已具备完整纯逻辑
实现与单元测试，但服务间尚无通信机制——`main.rs` 各自独立，服务之间无法互相调用。

规划方案第 323 行对通信仅有一句未定论的二选一：「服务以 gRPC/JSON over 本地 socket 暴露」。
本 ADR 需要在这两者之间做出决定，确定服务间通信的技术路线与协议形状，作为后续 5 个服务
RPC 契约与实现的统一基准。

## 决策

**采用 JSON over Unix Socket（自研轻量协议），不采用 gRPC。**

理由（对照发行版的「本地优先、零重依赖、可审计」定位）：

| 维度 | JSON over Unix socket | gRPC（tonic + prost） |
|---|---|---|
| 依赖 | `serde_json`（已在手）+ 标准库 `UnixListener` | tonic/prost/tower 等重依赖链 |
| 打包体积 | 轻，契合「内置智能体电脑系统发行版」 | 显著增大，protobuf 工具链 |
| 可审计 | JSON 明文可读，契合事件审计（evidence.schema 已是 JSON） | 二进制，审计需额外反序列化 |
| 流式/类型 | 弱（需自建分帧与类型校验） | 强（原生流式 + 强类型） |
| 本地场景契合 | 高（单机进程间，无跨机需求） | 过度设计（跨机/多语言场景才有收益） |

发行版的六个服务是**单机进程间通信**，无跨机、无多语言、无高吞吐流式需求；JSON 明文
与既有 `contracts/*.schema.json`（event/evidence/approval/plan 均为 JSON）天然对齐，
审计友好。gRPC 的跨机与类型系统优势在本场景是负资产。

## 协议形状（最小实现基准）

每个服务一个 Unix socket（路径见 `config.schema.json`，默认 `/run/ais/<svc>.sock`），
基于**换行分隔的 JSON 请求/响应**（NDJSON，一行一帧，简单可靠）：

```
→ 请求：{"id": "req-uuid", "method": "submitTask", "params": {...}}
← 响应：{"id": "req-uuid", "ok": true, "result": {...}}
     或  {"id": "req-uuid", "ok": false, "error": {"code": "...", "message": "..."}}
```

- **分帧**：每行一个完整 JSON（NDJSON），读满一行即一帧，无需长度前缀。
- **请求/响应关联**：`id` 关联请求与响应；支持多路复用（一个连接可并发多请求）。
- **错误语义**：`ok: false` + `error.code`（对齐各服务既有错误枚举的 `Debug` 名）。
- **无流式**：MVP 只用请求-响应对，不做 server-push / streaming（审计事件按需拉到，
  见 `listEvents` 返回 `[AuditEvent]`）。

## 方法契约

以 agentd 为基准（`contracts/agentd.yaml` 已定义 6 个 rpc），其余 5 服务各补一份契约
（`contracts/<svc>.yaml`），方法名与参数对齐各自 lib 的 pub 接口。协议层（`rpc` crate）
与各服务 handler 只做「方法名 → 函数」的分发，不承载业务逻辑。

## 后果

**正面**：轻量、零重依赖、可审计、单机高契合；6 服务统一协议，后续扩服务有模板。
**负面**：无强类型（需靠契约 YAML + schema 约束）；无流式/批处理优化；并发多请求需自己
保证 `id` 关联与超时（MVP 先做单连接串行，多路复用留待需要时）。
**未决**：是否引入 `tokio` 异步运行时（socket 并发）。MVP 决策：**先用标准库线程 + 每连接
一读线程**，避免引入异步运行时；若后续需要高并发再评估 tokio。
