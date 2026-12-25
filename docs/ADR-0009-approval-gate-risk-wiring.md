# ADR-0009 · 审批守卫与风险分级接线至状态机

- 状态：**接受** · 日期：2026-12-24

## 背景

本轮安全修复前，三个缺陷共同指向同一条红线——「未批不执行」未能在代码上闭环：

1. **工具命名空间漏判**：`classify_risk` 只按裸命令名分级，未识别工具调用命名空间
   `pkg.install` / `service.restart` / `system.*`，此类高危动作被错误归入低风险档，
   从而绕过审批。
2. **审批守卫未接线**：`ApprovalGate` 逻辑存在，但状态机 `NeedsApproval → Executing`
   的迁移未经过任何 gate 校验字段，即「审批通过」这一前置条件从未被状态迁移消费。
3. **nonce 防重放维度错误**：`ApprovalGate` 的 nonce 一次性仅与单个 nonce 关联，
   未绑定审批人，导致同一审批凭据可被另一审批人重放（双人审批形同虚设）。

三者合并的后果：风险分级结论不影响执行、审批结果不影响执行、且审批凭据可跨人复用。
「项目信任不是安全边界」这条由 ADR-0003 立下的原则在执行路径上实际失效。

## 决策

1. **风险分级**：`classify_risk` 显式将 `pkg.install` / `service.restart` / `system.*`
   命名空间纳入高危分级，与既有 L0–L3 档位对齐；未匹配命名空间回退到既有命令名
   判定，保持向后兼容。
2. **审批接线**：`NeedsApproval → Executing` 迁移由 `ApprovalGate` 判定，满足
   「approver 有效 + 签名/哈希绑定 + nonce 未消费 + TTL 未过期」后方可跳转；
   未满足则拒绝迁移（停留 `NeedsApproval` 或转入 `AwaitingHuman`）。
3. **防重放维度**：nonce 一次性改以 `(nonce, approver)` 二元组为键，同一 nonce
   不同审批人互不串联，双人审批须各自独立消费。

## 理由

- 分级、审批、执行三环必须同源接线：只用状态机表达「能到哪」，用审批门表达
  「满足什么条件才能跳」，二者缺一不可。
- 命名空间是工具调用的事实边界，比裸命令名更能防止注入诱导的高危动作漏判。
- 防重放必须以「谁」为维度，否则双人审批可被单一凭据击穿。

## 后果

正面：「未批不执行」落在可单测的状态迁移层，红线可回归验证；分级/审批/执行三环
闭合，提示注入即使诱导出高危工具调用，也会被命名空间分级拦截并强制审批。

负面：状态迁移增加 gate 判定分支，需保证 gate 逻辑幂等且可离线单测；`(nonce, approver)`
维度使审批计数器逻辑更复杂，需配套单测覆盖跨审批人重放用例。

## 验证（可回归的单测证据）

三项修复各自落在纯逻辑层并由离线单测锚定（`cargo test --workspace` 全绿）：

1. **命名空间分级**：`ais-policyd/src/risk.rs` → `agent_os_tool_namespace_is_l2`，
   断言 `pkg.install` / `pkg.remove` / `pkg.upgrade` / `service.restart` /
   `system.reboot` / `system.shutdown` 均归 L2，未知动词 `system.something` 亦保守归 L2。
2. **审批守卫接线**：`ais-agentd/src/lib.rs` →
   `approval_gate_blocks_executing_until_approved`（未批迁移被拒且状态不变）、
   `approval_unlocks_executing`（approve 后放行）、`non_gated_task_bypasses_approval`、
   `l3_is_gated_l0_is_not`。
3. **防重放维度**：`ais-policyd/src/lib.rs` → `nonce_single_use`（同人重放被拒）、
   `dual_approvers_share_request_nonce`（alice/bob 各消费同一请求 nonce 不触发重放，
   alice 自证重放仍被拒）、`dual_requires_two_distinct`（same approver 两次只算一人）。

## 关联

- ADR-0003（审批在执行路径上、双人审批）
- ADR-0006（执行器隔离 / 安全授权桥）
- ARCHITECTURE-NOTES §3 安全红线、§4 M2 受控变更闭环
- RISK_REGISTER: R-05、R-06、R-09
