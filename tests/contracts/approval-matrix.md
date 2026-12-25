# L0–L3 审批矩阵验收用例表

> 风险分级与审批判定的事实源：`core` 的 `ais-core::Risk`（L0–L3）、
> `services/ais-policyd/src/risk.rs`（`classify_risk` / `forbidden_command`）、
> `services/ais-agentd/src/plan.rs`（`validate_plan` 安全约束）、
> `services/ais-consoled`（只录入不判定）、`contracts/approval-request.schema.json`
> 与 `contracts/approval.schema.json`。
>
> 列出的「判定」以当前骨架中已实现的纯逻辑为准；涉及 M2 尚未接入的签名验签、
> TTL 计时等，标注为「待接入」。

## 1. 风险分级（classify_risk 四档）

| 等级 | 触发示例 | 判定结果（当前已实现） |
|---|---|---|
| L0 | `cat /etc/hostname`、`ls`、`ps`、`git status` | 只读安全，无需审批 |
| L1 | `touch`、`mv`、`mkdir`、`cp`、`echo > file`（可回滚写） | 可自动执行（默认策略下） |
| L2 | `apt install`、`sudo`、`reboot`、`systemctl restart` | 需审批 + 回滚/验证守卫 |
| L3 | `mkfs.ext4`、`rm -rf /`、`dd of=/dev/sda`（不可逆/毁灭） | 一律拒绝，不进入审批 |

- `Risk::L3` 在 `validate_plan` 中直接返回 `PlanError::RejectedL3`，不产生审批单。
- `Risk::L2` 且 `StepKind ∈ {Change, Verify}` 的步骤必须同时具备 `rollback` 与 `verify`
  （`validate_plan` 的 `MissingRollback` / `MissingVerify` 拒绝）。

## 2. 审批判定矩阵（安全判定权在宿主）

| 等级 | 是否需要审批 | 审批人数 | 校验要点 | 当前实现状态 |
|---|---|---|---|---|
| L0 | 否 | —— | 只读，不触审批管线 | `classify_risk` 返回 L0（已实现） |
| L1 | 否（默认） | —— | 可回滚写，审计即可 | 不强制回滚/验证守卫（已实现） |
| L2 | 是 | 1 或 2（按 `approvals_required`，双人须不同审批人） | 哈希绑定 + TTL + nonce 一次性 + 签名 | 纯逻辑已实现，真实验签待 M2 |
| L3 | 不适用 | —— | 直接拒绝，不进入审批 | `validate_plan` 拒绝（已实现） |

## 3. 验收用例表

| 编号 | 等级 | 场景 | 期望（断言） |
|---|---|---|---|
| A-1 | L0 | `classify_risk("cat", ["/etc/hostname"])` | 返回 `L0`，`forbidden_command` 为 false |
| A-2 | L1 | `classify_risk("mv", ["a","b"])` | 返回 `L1`，`forbidden_command` 为 false |
| A-3 | L2 | `classify_risk("apt", ["install","curl"])` | 返回 `L2` |
| A-4 | L3 | `classify_risk("mkfs.ext4", ["/dev/sda1"])` | 返回 `L3`，`forbidden_command` 为 true |
| A-5 | L3 | `rm -rf /` | `classify_risk` 返回 `L3`，`forbidden_command` 为 true |
| A-6 | L2 | Change 且 L2 缺 `rollback` | `validate_plan` 返回 `MissingRollback` |
| A-7 | L2 | Verify 且 L2 缺 `verify` | `validate_plan` 返回 `MissingVerify` |
| A-8 | L3 | 计划含任意 L3 步骤 | `validate_plan` 返回 `RejectedL3` |
| A-9 | L2 | `approvals_required=2` 仅 1 人授予 | `ApprovalGate::sufficient` 返回 `InsufficientApprovals{have:1,need:2}` |
| A-10 | L2 | 双人但同一审批人重复授予 | `sufficient` 判定错误（不同人不足） |
| A-11 | L2 | nonce 二次消费（重放） | `consume_nonce` / `verify_grant` 返回 `NonceReused` |
| A-12 | L2 | 过期（now > expires_at） | `verify_grant` 返回 `Expired` |
| A-13 | L2 | 哈希绑定任一字段不符（plan_hash/commands_hash/fingerprint） | `check_binding` 返回 false |
| A-14 | L2 | 未授权 `InputInject`（consoled） | `check_inject` 返回 `Forbidden(InputInject)`（默认拒绝） |
| A-15 | —— | 工作台 `submit_approval` | 只录入凭证、**不改变**审批判定（判定权在宿主） |

## 4. 与既有文档的关系

- 验收场景编号沿用并扩自 [`../acceptance-checklist.md`](../acceptance-checklist.md) 的 M2 段
  （B1 分级 L2、B2 双人/TTL、B3 哈希绑定失效、B6 越权拒绝）。
- 故障注入对应 [`../fault-injection.md`](../fault-injection.md) 的 F2/F4/F5。
