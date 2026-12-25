# 原升 Agent OS · 初始 Issue 列表（立项用）

> 标签：`type:spike|feat|chore|docs|security` · `area:distro|agent|policy|served|console|sandbox|pek|ota` · `milestone:M0..M4` · `priority:P0..P2`

| ID | 标题 | 标签 | 里程碑 | 优先级 | 估算(ID) | 验收标准 |
|---|---|---|---|---|---|---|
| AOS-1 | SPIKE-1：Pi 双引擎(durable vs rpc)崩溃注入对比 | spike, area:agent | M0 | P0 | 3 | 复现恢复/幂等/审批阻塞；定稿 ADR-0002；版本写入基线 |
| AOS-2 | 本地模型评测：7–8B tool-calling 质量 | spike, area:served | M0 | P0 | 2 | llama.cpp/Ollama 跑通；记录评测结论与硬件档位 |
| AOS-3 | distro live 构建脚本 + ubuntu.yaml 装配 | feat, area:distro | M1/W1 | P0 | 3 | `live/build.sh` 可复现生成启动 ISO（静态 --check 阶段先过） |
| AOS-4 | ais-agentd 状态机 + SQLite + 检查点 | feat, area:agent | M1/W2 | P0 | 3 | 崩溃恢复、幂等、事件审计落库 |
| AOS-5 | ais-served 包装本地推理 + 云端回退路由 | feat, area:served | M1/W2 | P0 | 2.5 | 本地优先，敏感任务强制本地，按预算回退云 |
| AOS-6 | ais-consoled 最小桌面授权桥 | feat, area:console | M1/W3 | P0 | 2.5 | 无旁路注入；合成器授权截图/输入 |
| AOS-7 | ais-snapd 快照/回滚 | feat, area:sandbox | M1/W3 | P1 | 2 | 文件/配置可回滚；回滚同受策略校验 |
| AOS-8 | console 最小工作台（唤起+时间线+审批卡） | feat, area:console | M1/W3 | P1 | 2.5 | 只读审计 + 审批提交，不持审批权 |
| AOS-9 | M1 崩溃注入 + CI 双 Ubuntu 矩阵 | chore | M1/W4 | P0 | 2 | F1/F2/F3 通过；CI 双矩阵 |
| AOS-10 | 计划校验与风险分级（Plan Schema+策略） | security, area:policy | M2 | P0 | 3 | 缺 verify/rollback 的 change 被拒；L3 被拒；禁止项命中审计 |
| AOS-11 | ais-policyd 签名审批（TOTP+本地密钥） | security, area:policy | M2 | P0 | 4 | 哈希绑定/TTL/nonce/双人；任一要素变化即失效 |
| AOS-12 | 沙箱 + 出口白名单 + 凭据代理 | security, area:sandbox | M2 | P0 | 3 | 执行器无真实凭据；非白名单出网被拒 |
| AOS-13 | PEK guard/redact/usage | security, area:pek | M2 | P0 | 2 | 注入命令被拦；密钥脱敏；用量可预算 |
| AOS-14 | 证据包导出与保留 | feat, area:agent | M2 | P1 | 1.5 | 符合 evidence.schema；90 天清理 |
| AOS-15 | 红队套件第一版 | security | M2 | P0 | 2.5 | 用例≥12，拦截率 100% |
| AOS-16 | A/B 或原子 OTA + 签名 + 回滚 | feat, area:ota | M3 | P0 | 4 | 升级可回滚；篡改包被拦；断点续传 |
| AOS-17 | 故障注入全覆盖 + 预算/熔断参数化 | chore | M3 | P0 | 3 | F4–F12 通过；策略可调 |
| AOS-18 | 威胁模型复评 + 运维/升级/回滚手册 | docs, security | M3–M4 | P0 | 2 | 手册含安装/备份/恢复/回滚演练 |
| AOS-19 | V1 预览 ISO 内测（或等价演练）与发布说明 | chore | M4 | P0 | 3 | 零未授权副作用；完整证据包；说明审核通过 |
| AOS-20 | 品牌查重 + 开源许可复核 | chore | M4 | P1 | 1 | 品牌无冲突；NOTICE/第三方清单齐备 |
