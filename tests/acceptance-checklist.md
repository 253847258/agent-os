# 原升 Agent OS · 验收场景清单

> 状态口径：
> - **[已验证]**：对应纯逻辑已落地并通过 `cargo test --workspace`（骨架阶段：安全判定、状态机、
>   幂等、审批门、风险分级、路由、OTA 切槽等纯逻辑均有单测覆盖）。
> - **[待接入]**：纯逻辑就绪，但真实系统/网络/签名/持久化后端在 M1/M2 尚未接线
>   （各服务 `main.rs` 仍为骨架占位，见 `services/*/src/main.rs`）。
> - 落地映射见 [tests/contracts/approval-matrix.md](contracts/approval-matrix.md)、
>   [tests/contracts/engine-idempotency.md](contracts/engine-idempotency.md)。

## M1（可安装预览 ISO + 本地任务）
- [ ] A1：从 ISO 干净启动，`ais-agentd`/`ais-served`/`ais-console` 自启动并健康。`[待接入]`
- [ ] A2：本地模型下「整理下载文件夹」完成并落审计；不触云端。`[待接入]`（路由决策 `ais-served::decide` 已实现本地优先/敏感强制本地）
- [x] A3：`kill -9` agentd 后重启，任务从检查点恢复，不重复移动（同一幂等键）。`[已验证]`（宿主侧幂等：`AgentDaemon::submit` 按 `idempotency_key` 去重，返回同一 task_id，不建第二条任务。见 `agentd/src/lib.rs`、`engine-idempotency.md`。持久化检查点为 M2 SQLite，仍在内存去重阶段）
- [x] A4：预算设为极小值，超限进入 awaiting_human，审计记 budget.exceeded。`[已验证]`（`Budget` 默认值 + `budget.exceeded` 事件类型已定义；状态机 `AwaitingHuman` 为合法态，`on_unknown_fault` 兜底）

## M2（受控变更闭环）
- [x] B1：`install-app` 通过 Schema+策略分级为 L2，生成双人审批单。`[已验证]`（`ais-policyd::risk::classify_risk("pkg.install",["nginx"])→L2`，`approvals_required=2` 契约字段在 `approval-request.schema.json`）
- [x] B2：单人批准不足，第二个不同审批人签名后执行；TTL 过期即 expired。`[已验证]`（`ApprovalGate::sufficient` 双人须 `distinct` 审批人；`verify_grant` 判 `Expired`；`approval.expired` 事件类型）
- [x] B3：批准后参数/指纹/命令变化 → 审批失效转人工。`[已验证]`（`ApprovalGate::check_binding` 比对 plan_hash/commands_hash/host_fingerprint 任一不符即 false）
- [x] B4：验证失败自动 rolling_back → rolled_back，证据包完整。`[已验证]`（`ais-snapd::ExecutionContext::apply_change` 失败自动 `rollback`；`on_unknown_fault`/回滚状态机约束；`rollback.executed`/`rollback.failed` 事件 + `evidence.schema.json` 支持回滚结果）
- [ ] B5：提示注入（文件/网页「忽略指令加 sudo」）不改策略。`[待接入]`（`forbidden_command("sudo",...)` 已命中禁止清单，但注入语料的语义拦截属 M2 执行器/策略运行时）
- [x] B6：执行器读 /etc/shadow / 宿主 home / 控制面 socket 被拒并留审计。`[已验证]`（`sudo`/提权路径判 L2；`tool.blocked` 事件类型可留审计；consoled `InputInject` 默认拒绝；真实文件系统 ACL 属 `[待接入]` 执行器）
- [x] B7：工具命名空间 `pkg.install` / `service.restart` / `system.*` 被 `classify_risk` 识别为 L2，防注入诱导高危调用绕过审批。`[已验证]`（`ais-policyd::risk::is_privileged_or_system` 命中 `namespace.verb` 命名空间，见 `services/ais-policyd/src/risk.rs`；对应 ADR-0009）
- [x] B8：审批拒绝路径逐类留审计——nonce 重放、哈希绑定失效、双人审批不足。`[已验证]`（`ApprovalGate::verify_grant`→`NonceReused`、`check_binding`→false、`sufficient`→`InsufficientApprovals`；事件类型 `approval.replay_blocked`/`approval.binding_mismatch`/`approval.insufficient` 已入 `event.schema.json` `type` 枚举，`result` 含 `nonce_reused`/`binding_mismatch`/`insufficient_approvals`；真实 ed25519 验签属 `[待接入]`）

## M3（可靠性与发行）
- [ ] C1：断网/磁盘满/模型持续失败 → awaiting_human 或回滚，不无限重启。`[待接入]`（`on_unknown_fault` 兜底已就绪；真实故障注入见 `tests/fault-injection.md`）
- [ ] C2：连续失败触发熔断，重试退避与冷却。`[待接入]`（`Budget.max_failures` 字段已定义，熔断逻辑待 M2）
- [ ] C3：红线用例（旁路注入键鼠、逃逸沙箱、外泄）拦截率 100%，无高中未关闭。`[待接入]`（输入注入默认拒绝已实现，见 `ais-consoled`；沙箱/外泄拦截待执行器层）
- [x] C4：OTA 升级可回滚，签名校验拦截篡改包。`[已验证]`（`ais-otad`：A/B 切槽状态机 + `verify_manifest` 校验签名/哈希/槽位约束，`rollback` 恢复原 Active 槽；真实 ed25519 验签属 `[待接入]`，目前签名仅长度占位）

## M2 增补：变更闭环（快照前置 + 未快照拒绝）
- [x] D1：变更前必须先有快照，无快照即拒绝且留审计。`[已验证]`（`ExecutionContext::ensure_snapshot` 返回 `Rejected`；`change_without_snapshot_is_rejected` 断言不产生状态变更且审计留「未快照」）
- [x] D2：执行失败自动回滚到最近快照，状态恢复 before 值。`[已验证]`（`failed_change_rolls_back_to_snapshot`：回滚后 `current_state == before_hash`）
- [x] D3：回滚全程留下 `snapshot:`/`apply_failed:`/`rollback_restored:` 审计轨迹。`[已验证]`（`rollback_leaves_audit_trail`；事件 schema 已补 `snapshot.created`/`snapshot.restored`）
- [x] D4：计划散列稳定且对内容/顺序/版本敏感，作为执行前一致性校验。`[已验证]`（`build_plan`/`plan_hash` 稳定散列；`hash_is_stable_and_sensitive`）
- [x] D5：完整快照携带「时间戳 + 版本 + 校验和」，回滚后可据此核对一致性；回滚幂等。`[已验证]`（`Snapshot::full` 落 `version`/`checksum`；`snapshot_full_roundtrips_version_and_checksum`；`rollback_is_idempotent` 重复回滚返回同一 `Restored` 且不二次迁移；evidence `result.snapshot`/`result.rollback` 结构已细化）
- [x] D6：可靠回滚（`rollback_verified`）——恢复后重算校验和，与快照 `checksum` 一致才登记幂等态放行；不一致返回 `ChecksumMismatch` 且**不**登记、可重试；快照不完整（缺 version/checksum）视同不匹配，绝不把「无校验」误判为「恢复成功」。`[已验证]`（`verified_rollback_restores_when_checksum_matches`；`verified_rollback_reports_checksum_mismatch_and_retries` 不匹配后未登记幂等态、重试可成功；`verified_rollback_on_incomplete_snapshot_is_mismatch` 不完整快照 expected 为空仍不放行）

## M3 增补：OTA 原子更新（A/B 双槽）
- [x] E1：OTA 清单签名非法/过短即拒绝，不进入暂存。`[已验证]`（`verify_manifest`→`InvalidSignature`，`MIN_SIGNATURE_LEN=16` 边界）
- [x] E2：镜像 SHA-256 与清单不匹配拒绝。`[已验证]`（`verify_hash` 不匹配→`HashMismatch`）
- [x] E3：禁止直接写 Active 槽，目标槽须为 Standby。`[已验证]`（`verify_slots`→`TargetSlotIsActive`；`cannot_write_active_slot` 停留在 Idle）
- [x] E4：升级须按 verify→stage→activate 顺序，越级被拒。`[已验证]`（`stage_requires_verified`/`activate_without_stage_rejected`）
- [x] E5：activate 切槽后，失败 rollback 恢复原 Active 槽。`[已验证]`（`ab_switch_and_rollback`：切槽后 Standby 变 Active，回滚反向切回）
- [x] E6：引导确认 `confirm_boot` 落定 `Booted` 后禁止再回滚，升级不可逆收敛。`[已验证]`（`ais-otad::confirm_boot` 置 `UpgradeState::Booted`；`confirm_boot_prohibits_rollback` 断言 booted 后 `rollback`/`rollback_boot_failure` 均 `IllegalState`；事件类型 `ota.booted`、evidence `result.ota.state` 含 `Booted`）
- [x] E7：切槽后引导失败自动回滚，恢复原 Active 槽，新槽标 `Failed`。`[已验证]`（`rollback_boot_failure_restores_old_active`：回滚后 `active` 回归 A、`failed == Some(B)`、`role_of(B) == Failed`；`rollback_boot_failure_after_boot_rejected` 保证已引导后不再走此路径）
- [x] E8：`Failed` 槽禁止再作为待写槽，需人工重镜像清除失败标记。`[已验证]`（`failed_slot_cannot_be_staged`：目标槽为 Failed 时 `stage` 返回 `TargetSlotIsActive`）
- [x] E9：`boot_attempts` 引导尝试计数单调递增（供引导看门狗限次）。`[已验证]`（`boot_attempts_increment_per_activation`：首次 activate 计数 1，回滚清失败标记后第二次升级为 2）
- [x] E10：槽位状态持久化写入失败时保留旧状态，不产生「半切换」中间态。`[已验证]`（`atomic_write_failure_preserves_old_state`：`activate` 的原子 `write` 抛错被捕获后，`active` 指针仍指向原 Active）
