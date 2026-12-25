# ADR-0007 · 自研代码 Apache-2.0（含 NOTICE 与第三方清单）

- 状态：**提议 · M1 法务复核** · 日期：2026-12-24

## 决策
自研部分 Apache-2.0；外部依赖准入前登记（名称/版本/SPDX/用途/义务）。注意：Pi/MIT、Open Interpreter/Apache-2.0、Upsonic/MIT、llama.cpp·Ollama/MIT、vLLM/Apache-2.0、COSMIC/GPL-3.0（若引入组件需遵循 GPL 传染性评估）、Ubuntu 各组组件/以发行版为准、FydeOS 构建脚本/BSD-2-Clause。Ubuntu 商标需遵循 Canonical；语音/输入法组件按各自许可。

## 义务
模型侧本地推理不涉及云端密钥；若远端推理按提供商归因；不冒充 Pi。
