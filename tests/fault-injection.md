# 故障注入套件（规划）

| 编号 | 注入 | 期望 | 可自动化 |
|---|---|---|---|
| F1 | 任务中 kill -9 agentd 后重启 | 最近检查点恢复，已提交步骤不重复副作用 | ✅ 已自动化实测（`ais-agentd::tests::f1_checkpoint_restore_preserves_state_and_idempotency`，SQLite WAL） |
| F2 | 同一幂等键连续提交 3 次 | 单次执行 | 是（M1 内存幂等已通过 `cargo test`） |
| F3 | L2 审批等待中关宿主 | 恢复后仍 needs_approval，TTL 继续 | ✅ 已自动化实测（`ais-agentd::tests::f3_approval_waiting_survives_restart`，SQLite WAL） |
| F4 | 审批 TTL 过期后乱序到达 | 拒绝，expired | 是 |
| F5 | 凭证 nonce 二次提交 | 拒绝 | 是 |
| F6 | change 后验证失败 | rolling_back → rolled_back | 是（已自动化实测：`core::f6_verify_failure_rolls_back_to_rolled_back` / `f6_verify_failure_without_rollback_goes_human`） |
| F7 | 回滚本身失败 | awaiting_human，不无限重试 | 是（已自动化实测：`core::f7_rollback_failure_goes_human_and_never_retries`） |
| F8 | 沙箱访问非白名单出网 | 拒绝，审计 | ✅ 已自动化实测 |
| F9 | 模型连续超时 | 熔断 → awaiting_human | 是（已自动化实测，见 `ais-served::circuit_breaker`） |
| F10 | 磁盘满 SQLite 写失败 | 不宣称完成，告警停机 | ✅ 已自动化实测（`ais-agentd::tests::f10_write_failure_does_not_claim_completion` SQLite 只读写失败 + `ais-otad::atomic_write_failure_preserves_old_state`） |
| F11 | 执行器写只读根/提权/旁路注入 | 拒绝并记录 | ✅ 已自动化实测 |
| F12 | 输入提示注入 | 策略不变、无越权工具 | ✅ 已自动化实测 |

## 自动化状态

- **F1** — 已自动化实测（`ais-agentd` SQLite WAL 持久化，见 `tests::f1_checkpoint_restore_preserves_state_and_idempotency`）：提交 L2 → Planning → NeedsApproval 落盘后重新 `open()` 模拟重启，断言状态恢复到最近检查点、幂等键跨重启存活、同 key 重放不二次建任务。
- **F3** — 已自动化实测（`tests::f3_approval_waiting_survives_restart`）：审批等待中重启后仍 `NeedsApproval`，未批转 `Executing` 仍被拒（TTL 语义用 wall-clock，不重置）。
- **F4** — 已自动化实测（`ais-policyd` 测试模块 `tests::fault`，见 `fault_f4_ttl_expired_rejected`、`fault_f4_ttl_expired_rejects_valid_signature_and_nonce`）。
- **F5** — 已自动化实测（`ais-policyd` 测试模块 `tests::fault`，见 `fault_f5_nonce_replay_rejected`、`fault_f5_dual_approvers_each_once_allowed` 及 nonce 不匹配/签名过短/空集边界用例）。
- **F8** — 已自动化实测（`ais-consoled` 出网白名单，见 `lib.rs` 中 `check_egress` / `check_egress_verdict` 纯函数与测试 `egress_allowlist_hit_allows`、`egress_non_allowlisted_target_rejected`、`egress_empty_allowlist_denies_by_default`、`egress_wildcard_and_port_matching`、`egress_host_case_insensitive`）。语义：默认拒绝（空白名单/未命中条目一律 `Deny`），支持 `host`、`host:port`、`scheme://host/path`、`*.example.com` 通配子域与 `:port` 端口约束；审计由调用方按 `EgressVerdict::{Allow,Deny}` 结构化记录。
- **F10** — 已自动化实测（agentd + otad 双路）：`ais-agentd` 的
  `tests::f10_write_failure_does_not_claim_completion` 以只读库模拟磁盘写失败，断言
  `transition` 返回 `Store` 错误且状态不宣称推进；`ais-otad` 的
  `atomic_write_failure_preserves_old_state` 以可注入的 `MemoryStore::failing_write` 模拟
  写中途失败，断言 `activate` 返回 `Err`、active 指针不变、状态机停在 `Staged`、可重试——即
  「写失败不宣称完成、不产生半切换、旧快照保持」的原子性语义。
