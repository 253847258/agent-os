# 端到端演示 · e2e-demo

> 版本 0.1 · 2026-12-24 · 本机 macOS arm64 · Pi 1.1.0 · llama.cpp 0.6.0 · Qwen2.5-7B-Instruct Q4_K_M

把纯逻辑层接到真实后端，跑通「本地模型 → 路由决策 → 任务状态机 → 工具调用 → 受控审批」的最小闭环。代码入口 `examples/e2e-demo/src/main.rs`。

闭环链路：

```
本地 llama-server（Qwen2.5-7B tool-calling）
  ← ais-served 路由决策（本地优先，敏感任务不回退云端）
  ← ais-agentd 状态机（含宿主侧幂等）
  ← 真实工具调用 move_file → 回填结果 → 模型收尾
  ← ais-policyd 审批门（L2 未批不执行、单人批不放行、双人批才放行）
```

## 三阶段各自验证的能力

| 阶段 | 接入方式 | 验证的能力 |
|---|---|---|
| 一：直连 served 后端 | 敏感任务经 `ais-served::decide` 判定 `Backend::Local`，并直连本地 OpenAI 兼容端点 `127.0.0.1:8080/v1` | 路由决策（本地优先、不回退云端）、任务状态机主链（queued → planning → needs_approval → executing → verifying → completed）、宿主侧幂等（同 idempotency_key 重提返回同一任务）、本地模型 tool-calling + 工具结果回填 + 模型收尾 |
| 二：经 Pi 内核 | `pi -p --provider ais-local-llama --model qwen2.5-7b -e examples/e2e-demo/ext/move_file.ts` | 本地 provider 路由（经 Pi 内核）、自定义工具扩展（PEK 前身验证，真实实现见 `pi-packages/pek`）、本地模型执行 |
| 三：受控审批闭环 | `ais-policyd` 的 `classify_risk` / `ApprovalGate` / `ApprovalGrant`，接到 `ais-agentd` 的 `submit_gated` / `approve` 守卫 | 风险分级（`pkg.install` → L2 系统变更、须双人审批）、未批不得迁移 executing、单人批不放行 L2、双人批（不同审批人）才放行、放行后才允许 entering executing |

## 前置依赖

1. **本地模型**（需先有 Qwen2.5-7B-Instruct GGUF，型号清单见 `models/README.md`；下载与 sha256 校验脚本 `models/fetch.sh` 于 M1 实装，本骨架暂未落地脚本文件）：

   ```bash
   llama-server -m models/qwen2.5-7b-instruct-q4_k_m-00001-of-00002.gguf \
       --port 8080 --host 127.0.0.1 --ctx-size 32768 -ngl 99
   ```

   注意：两片 GGUF（`*-00001-of-00002.gguf` / `*-00002-of-00002.gguf`）须放同一目录，`llama-server` 会按切片名自动拼接加载。

2. **Pi provider 配置**：在 Pi 的模型清单 `models.json`（约定位于 `~/.pi/agent/models.json`）配一个 `ais-local-llama` provider（openai-completions，`baseUrl = http://127.0.0.1:8080/v1`，dummy key，模型 `qwen2.5-7b`）。阶段二经 Pi 内核调用本地模型时依赖该配置。

3. **`pi` 子进程可执行**：阶段二用 `std::process::Command` 调 `pi`，需在 `PATH` 上（本机 `/opt/homebrew/bin/pi`，版本 1.1.0）。

## 运行

```bash
# 在 workspace 根目录（skeleton/）下，保证扩展路径匹配 Pi 子进程 cwd
cargo run -p e2e-demo
```

注意：阶段二通过 `-e examples/e2e-demo/ext/move_file.ts` 传扩展路径，须从 skeleton 根目录运行，否则相对路径不匹配。

## 预期输出（节选）

```
=== Agent OS 端到端演示 ===
[served] 敏感任务 → Local（本地优先，不回退云端）
[agentd] 提交任务 -> t-e2e，状态 Queued
[agentd] 幂等：同 key 重提返回同一任务 "t-e2e"
[agentd] 状态 -> planning / needs_approval / executing
[local] tool_call: move_file({"source":"/home/u/Downloads/a.pdf","dest_dir":"Documents"})
[local] 模型收尾: 文件已成功移动到 …
[agentd] 状态 -> verifying / completed
=== 阶段二：经 Pi 内核（本地 provider）===
[pi] 经 Pi 内核 + 本地 Qwen2.5-7B 完成：已移动：… -> …（模拟）
=== 阶段三：受控审批闭环（未批不执行）===
[policy] classify_risk(pkg.install) -> L2（系统安装 = L2，须双人审批）
[agentd] 未批时 migrating NeedsApproval→Executing 被拒：true
[policy] 单人批（alice）是否放行：Err(…)
[policy] 双人批（alice+bob）→ 放行 ✓
[agentd] 审批通过后 L2 任务 -> executing ✓
=== 安全红线验证完成 ===
```

演示内的断言全部命中（`assert_eq!` / `assert!` 不 panic）即视为跑通；任一 `panic` 会以非零退出码终止。

## 已知边界

- **本地 7B 需大上下文窗口**：Pi 走本地模型时 system prompt 含大量 skills（~10K tokens），会超 `--ctx-size 8192` 报 `exceed_context_size`，**必须 `--ctx-size 32768`**（见 `contracts/VERSION_BASELINE.md`）。
- **扩展路径匹配 cwd**：阶段二扩展路径 `examples/e2e-demo/ext/move_file.ts` 相对 skeleton 根，须从根目录运行。
- **工具调用为模拟执行**：`move_file`（含 Pi 扩展与阶段一直连）只回填「已移动」结果，不真实改动文件系统；真实文件移动与 ais-snapd 快照回滚在后续里程碑接线。
- **阶段一 needs_approval 为占位直达**：阶段一的状态机主链中 `needs_approval` 未接 ais-policyd 真验签，直接透传到 executing；真正受控审批只在阶段三（M2 安全红线）实证。
- **本地模型输出有不确定性**：Qwen2.5-7B 的 tool_call 参数顺序、收尾措辞可能随采样波动；断言不依赖模型措辞，仅依赖路由、幂等、审批门等确定性逻辑。
