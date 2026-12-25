# 原升 Agent OS · 风险登记表

| ID | 风险 | 概率 | 影响 | 缓解 | 触发信号 | 负责人 | 状态 |
|---|---|---|---|---|---|---|---|
| R-01 | Pi 实验性 API 破坏兼容 | 高 | 中 | 锁版本；接口隔离；M0 对比 Pi RPC；契约测试 | 升级即挂契约 | 架构 | 监控 |
| R-02 | 7–8B 小模型 tool-calling 质量不足 | 中 | 高 | 场景窄化；本地/云端混合路由；专项评测 | 本地任务误操作率上升 | 平台 | 监控 |
| R-03 | Wayland 桌面自动化限制 | 中 | 高 | 安全授权桥(consoled)；避免旁路注入；借 COSMIC 经验 | 合成器输入注入失败 | 桌面 | 监控 |
| R-04 | 发行工程(镜像/ISO/OTA)复杂 | 高 | 中 | 借 live-build/repomd；A/B 早规划 | 镜像构建失败 | 发行 | 监控 |
| R-05 | 提示注入经文件/网页进入模型 | 中 | 高 | 不可信内容隔离；沙箱；脱敏；红队 | 红队命中 | 安全 | 监控 |
| R-06 | 审批疲劳 | 中 | 高 | 风险分级；只读免批；摘要含差异；分级/审批/执行三环接线（见 ADR-0009） | 审批查看时长过短 | 负责人 | 已缓解 |
| R-07 | 云/提供方变动或涨价 | 中 | 中 | 本地优先；多提供方 | 提供方公告 | 平台 | 监控 |
| R-08 | 范围蔓延成「通用聊天 OS」 | 高 | 中 | 楔子场景+验收指标守 MVP | 需求现闲聊/人设 | 产品 | 监控 |
| R-09 | 沙箱逃逸/桌面注入提权 | 低 | 严重 | 非特权、无旁路、seccomp、consoled 安全桥 | 越权用例命中 | 安全 | 监控 |
| R-10 | 本地模型外泄剪贴板/密钥 | 低 | 高 | 本地优先；出口白名单；脱敏 | 出现明文密钥 | 安全 | 监控 |
| R-11 | 名称「原升 Agent OS / ais」被占用 | 中 | 低 | 立项当天查重 | 查重冲突 | 产品 | 待确认 |
| R-12 | 高危工具命名空间漏判绕过审批 | 中 | 严重 | `classify_risk` 识别 `pkg.install` / `service.restart` / `system.*`（ADR-0009） | 高危动作被归低风险档 | 安全 | 已实证缓解 |
| R-13 | 审批结果未接线，未批可执行 | 中 | 严重 | `NeedsApproval→Executing` 由 `ApprovalGate` gate（ADR-0009） | 无凭证迁移到 Executing | 安全 | 已实证缓解 |
| R-14 | nonce 防重放维度错误，双人审批可击穿 | 低 | 严重 | nonce 一次性以 `(nonce, approver)` 为键（ADR-0009） | 跨审批人重放凭据 | 安全 | 已实证缓解 |

## 「未批不执行」红线实证状态

R-12 / R-13 / R-14 由本轮三个安全 bug 修复闭合，且已由离线单测实证（`cargo test --workspace` 全绿）：

- **R-12（命名空间漏判）** → `ais-policyd/src/risk.rs` `agent_os_tool_namespace_is_l2`：`pkg.install` / `service.restart` / `system.*` 归 L2，未知动词亦保守归 L2。
- **R-13（审批未接线）** → `ais-agentd/src/lib.rs` `approval_gate_blocks_executing_until_approved`：L2/L3 gated 任务未经 `approve` 不得 `NeedsApproval → Executing`，迁移被拒且状态不变。
- **R-14（防重放维度）** → `ais-policyd/src/lib.rs` `nonce_single_use` / `dual_approvers_share_request_nonce`：nonce 一次性以 `(nonce, approver)` 为键，双人各自独立消费、同人重放被拒。

红线「分级结论影响是否需要审批、审批结论决定是否放行执行、执行器不参与审批判定」
由此可回归验证，详情见 ADR-0009 与 ARCHITECTURE-NOTES §2.2/§2.3。
