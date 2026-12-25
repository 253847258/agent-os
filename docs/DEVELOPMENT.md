# 原升 Agent OS · 开发入门（立项后填实）

> 当前骨架不含可运行代码。

## 环境要求（计划）
| 项 | 要求 |
|---|---|
| 构建/测试 | Ubuntu 24.04 LTS / 26.04 LTS（x86_64 优先） |
| 运行时 | Node ≥ 22.19（Pi）+ Rust 工具链（services/console） |
| Pi | `pi --version` 与 VERSION_BASELINE 一致 |
| 本地推理 | llama.cpp server 或 Ollama |
| 发行 | live-build / casper；A/B 用 ostree 或 RAUC 风格 |

## 首次准备（M1 后可用）
```bash
# 计划中的命令，M1 前不保证
git init && cp -r skeleton/. ./
bash scripts/check.sh          # 静态自检（当前可用）
# services 用 cargo workspace；console 用 cargo + libcosmic/gtk4
```

## 本地开发回路
- 用 mock 模型网关（OpenAI 兼容假服务）测试 agentd；本地模型经 `ais-served` 提供兼容端点。
- 引擎契约测试同一用例跑 PiDurableEngine 与 PiRpcEngine。
- 故障注入在 CI nightly + 自托管 runner（systemd 用例受容器限制）。

## 分支与提交
- main 保护；短分支；涉及策略/审批/沙箱/OTA 的 PR 加 security 标签（CODEOWNERS 见 .github）。
- ADR 只增不改。

## 立即可做
1. 评审骨架与规划，关闭 OPEN_QUESTIONS。
2. M0：README「开始开发前的三件事」SPIKE-1 + 本地模型评测。
3. W1：cargo workspace + contracts 类型生成 + distro live 脚本。
