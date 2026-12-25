# 原升 Agent OS · 威胁模型复评（M3–M4）

> 状态：**复评通过（M3，随 ADR-0009 三漏洞修复闭环）** · 日期：2026-12-24
> 依据：ADR-0003（系统层治理）、ADR-0006（执行器隔离与安全桥）、ADR-0009（审批守卫接线）、
> RISK_REGISTER.md、THIRD_PARTY.md、ARCHITECTURE-NOTES §2/§3。
> 复评触发：ISSUES.md AOS-18「威胁模型复评 + 运维/升级/回滚手册」。

---

## 1. 信任边界（Trust Boundaries）

本系统遵循 ADR-0003 立下的最高原则：**「项目信任不是安全边界」**——模型输出、工具调用、
沙箱内进程一律视为不可信输入，只有系统层（policyd / agentd / consoled）的可信判定算子可信。
据此划分四条信任边界：

| 边界 | 可信侧 | 不可信侧 | 跨越规则 |
|---|---|---|---|
| T1 本地 agent ↔ 模型 | ais-served 路由、ais-agentd 状态机、ais-policyd 判定 | 本地小模型（llama.cpp/Ollama）与云端模型（DeepSeek 等经 pi-ai）的**输出与工具调用** | 模型输出经 `classify_risk`/`forbidden_command` 分级与拦截后方可进入执行路径；提示/网页/文件内容不得直接改变策略 |
| T2 本地 ↔ 云端回退 | 本机执行与决策层 | 云端模型 API 与上游数据 | 本地优先；敏感任务强制本地（本地不可用则报错不回退）；云端仅处理路由明确放行的任务并在工作台标识「云端处理中」 |
| T3 审批人 ↔ 系统 | 审批人（human approver）签发的凭证 | 状态机的执行迁移 | 只有经 `ApprovalGate` 校验（approver 有效 + 载荷绑定 + nonce 未消费 + TTL 未过期）且转调 `agentd.approve()` 后方可 `NeedsApproval → Executing` |
| T4 系统 ↔ 执行器 | 系统控制面（systemd 瞬时单元 / rootless 容器宿主） | 沙箱内 Run 进程、桌面自动化输入 | 非特权、只读根、默认拒绝出网、无旁路注入；执行器不可达审批通道与审计日志 |

> 附注：`ais-consoled` 是横跨 T4 的**安全授权桥**，桌面截图/输入/剪贴板读写能力须经
> `AuthorizationBroker` 签发的能力位令牌（默认拒绝）。

---

## 2. 主要威胁与缓解

每种威胁列出：威胁路径 → 缓解措施 → 关联证据/风险编号 → 状态。

### T-1 提示注入（Prompt Injection）
- **路径**：不可信文件/网页/工具输出携带指令，诱导模型产出高危工具调用。
- **缓解（策略不变）**：系统策略**不随模型输出改变**——模型无法改写分级策略、禁止清单、
  审批矩阵或预算熔断；注入即使诱导出 `pkg.install` / `system.*` / `sudo` 等调用，也会被
  `classify_risk`（命名空间 + 命令名）分级 + `forbidden_command` 命中拦截，再被强制审批。
- **证据**：ADR-0009 §2、ADR-0003 §6（四道关拦截留痕）；RISK_REGISTER R-05、R-12；
  `ais-policyd/src/risk.rs` 单测 `f12_injection_prompt_does_not_bypass_forbidden`。
- **状态**：逻辑层已闭环，运行时接线 M2 落地。

### T-2 提权 / 旁路注入（Privilege Escalation / Bypass）
- **路径**：通过 `sudo`、特权容器（`--privileged`）、挂载 `docker.sock`、写 `/etc/sudoers`、
  覆盖只读根、`dd` 写块设备、xdotool 旁路键鼠等获取越权能力。
- **缓解**：`forbidden_command` 禁止命令/参数组合清单（覆盖上述全部命中项）+ 执行器非特权、
  无旁路 + 桌面输入走 `ais-consoled` 安全桥（`InputInject` 未授权绝不注入）。
- **证据**：ADR-0006 §决策与§红队、§不变量；RISK_REGISTER R-09、R-03；
  `risk.rs` 单测 `f11_privilege_escalation_is_forbidden`、`f11_bypass_privileged_docker_sock_is_forbidden`、
  `f11_write_readonly_root_is_forbidden`。
- **状态**：纯逻辑层已实证，真实 seccomp/容器策略在 M2 接入。

### T-3 审批绕过（Approval Bypass）
- **路径**：(a) 高危动作被错判为低风险档而免批；(b) 审批门存在但状态迁移未消费其结论；
  (c) 同一审批凭据被跨审批人重放，使双人审批形同虚设。
- **缓解**：三者由 ADR-0009 三漏洞修复闭合——(a) 命名空间纳入 L2 分级（`agent_os_tool_namespace_is_l2`，
  未知动词保守归 L2）；(b) `NeedsApproval → Executing` 由 `ApprovalGate` gate 拦截（`approval_gate_blocks_executing_until_approved`）；
  (c) nonce 一次性以 `(nonce, approver)` 为键（`nonce_single_use` / `dual_approvers_share_request_nonce`）。
- **证据**：ADR-0009 全文；RISK_REGISTER R-12 / R-13 / R-14（状态：已实证缓解）；
  ARCHITECTURE-NOTES §2.2/§2.3；分层/审批/执行三环同源接线。
- **状态**：**已实证闭环**（`cargo test --workspace` 全绿，离线单测锚定）。

### T-4 凭据泄露（Credential Exposure）
- **路径**：本地模型或云端回退通道外泄剪贴板/密钥；执行器持有真实凭据。
- **缓解**：本地优先 + 出口白名单 + PEK guard/redact（密钥脱敏、明文密钥拦截）；
  凭据不进入执行器，经代理按白名单注入短期令牌（ADR-0003 §3、AOS-12/AOS-13）。
- **证据**：ADR-0003 §3、ADR-0004；RISK_REGISTER R-10、R-07；THIRD_PARTY.md 检查单。
- **状态**：设计已定，PEK redact 运行时实现属 M2（AOS-12/AOS-13），当前为纵深防御一层、非安全边界。

### T-5 供应链风险（Supply Chain）
- **路径**：依赖引入恶意/带许可义务组件，或 Pi/llama.cpp 上游升级破坏契约。
- **缓解**：第三方清单（THIRD_PARTY.md）登记用途/版本/许可/义务/状态；Pi 锁版本 + 契约测试 +
  升级演练；引入新依赖检查单（用途/SPDX/NOTICE/安全评审/锁版本）。
- **证据**：ADR-0001（锁版本 + 契约测试）、ADR-0007（许可）、THIRD_PARTY.md；RISK_REGISTER R-01。
- **状态**：监控中。

### T-6 沙箱逃逸 / 令牌语义弱化（Sandbox Escape / Token Weakness）
- **路径**：nonce 空/碰撞、令牌轮换后旧 nonce 复用、跨会话 nonce 复用以弱化一次性语义，
  使沙箱授权令牌被重放或越权。
- **缓解**：ADR-0006 §安全不变量十项（原子化 nonce 消费、非空不变量、单调时钟下界、能力枚举
  编译期断言、轮换失效旧 nonce、nonce 全局唯一绑定、TTL 硬上限、无 panic 能力映射、空会话默认拒绝、
  跨会话消费可诊断）。
- **证据**：ADR-0006 §「安全不变量」第 1–10 项；RISK_REGISTER R-09、R-14。
- **状态**：纯逻辑层已实现，真实合成器/系统调用接入在 M2。

---

## 3. 复评结论

### 3.1 红线闭环判定

本轮复评重点核查「**未批不执行**」红线是否闭环。三条构成该红线的安全 bug（ADR-0009）修复后：

| 红线子句 | 落地点 | 判定 |
|---|---|---|
| 分级结论影响是否需要审批 | `ais-policyd/src/risk.rs` `classify_risk` + `agent_os_tool_namespace_is_l2` | ✅ 闭环（R-12） |
| 审批结论决定是否放行执行 | `ais-agentd/src/lib.rs` `ApprovalGate` gate：未批准拒绝 `NeedsApproval → Executing` | ✅ 闭环（R-13） |
| 执行器不参与审批判定 | agentd 不直接依赖 policyd，判定在 policyd、接线解锁在 agentd | ✅ 闭环（设计 + 实证） |

**结论：红线已闭环。** 三项修复均落在纯逻辑层，可离线单测回归验证，`cargo test --workspace` 全绿。
「分级—审批—执行」三环同源接线成立，提示注入即使诱导出高危工具调用，也会被命名空间分级拦截并强制审批。

### 3.2 剩余残余风险（Residual Risk）

红线虽闭环，但在**运行时接线（M2）**未完成前，以下风险仍属残余、尚未被真实系统兜底：

1. **纯逻辑 ≠ 运行时**：`classify_risk` / `forbidden_command` / `ApprovalGate` / `AuthorizationBroker`
   当前均为内存内纯函数；真实 seccomp、容器策略、出口白名单、ed25519 验签、真实合成器授权
   尚未接入（ARCHITECTURE-NOTES §2 各服务「边界」）。逻辑正确的闸门若未在 M2 实际挂到执行路径，
   仍有绕过窗口。
2. **PEK redact 仅纵深防御**：凭据脱敏当前未落地运行时实现（AOS-13），不能作为安全边界依赖（ADR-0003 §后果）。
3. **consoled nonce 原子性**：`consume_nonce` 目前是 `&mut self` 内存临界区，多线程/跨进程下
   需替换为真正原子原语或单一控制面 socket 串行化（ADR-0006 §TODO）。
4. **R-02（7–8B 小模型 tool-calling 质量）**、**R-05（提示注入经文件/网页）** 仍为「监控」态，
   依赖红队套件（AOS-15）与专项评测持续验证，非一次性闭环。
5. **供应链监控**（R-01）与 **沙箱逃逸**（R-09）为低概率高影响，须靠 M2 红队（AOS-12）压测。

---

## 4. 与 RISK_REGISTER 关联

| 威胁 | 对应风险编号 | 状态 |
|---|---|---|
| T-1 提示注入 | R-05、R-12 | R-12 已实证缓解；R-05 监控 |
| T-2 提权/旁路 | R-03、R-09 | 监控 |
| T-3 审批绕过 | R-06、R-12、R-13、R-14 | 全部已缓解/已实证缓解 |
| T-4 凭据泄露 | R-07、R-10 | 监控 |
| T-5 供应链 | R-01 | 监控 |
| T-6 沙箱逃逸/令牌 | R-09、R-14 | R-14 已实证缓解；R-09 监控 |

> 说明：R-12/R-13/R-14 三行在 RISK_REGISTER.md 中状态已更新为「已实证缓解」，
> 与本复评结论一致，无需回改。其余风险编号维持「监控/待确认」原状。

---

## 5. 复评条目出处

- 规划触发：ISSUES.md AOS-18（威胁模型复评 + 运维/升级/回滚手册；本文件为其中威胁模型部分，
  运维手册见 OPS-MANUAL.md）。
- 证据文档：ADR-0003（R 治理四关）、ADR-0006（执行器隔离 + 安全桥不变量）、ADR-0009（审批守卫三修复）、
  ARCHITECTURE-NOTES §2.2/§2.3/§3、RISK_REGISTER.md、THIRD_PARTY.md。
