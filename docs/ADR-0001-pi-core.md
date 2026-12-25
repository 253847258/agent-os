# ADR-0001 · 以 Pi 为唯一智能体内核与模型接入层

- 状态：**提议** · 日期：2026-12-24

## 背景
需要一个模型无关、可扩展、能做成系统服务的 Agent 运行时。候选：Pi、Open Interpreter、Upsonic、自研循环。

## 决策
Agent OS 的智能决策与模型访问只通过 Pi 生态：`earendil-works/pi`（MIT）的 agent loop、会话、扩展，以及 `pi-ai` 的统一模型接口；不重造 agent loop，不重造插件协议。

## 理由
最小内核、可塑、模型无关（本地 Ollama/vLLM/llama.cpp 与云端 DeepSeek 等皆经 pi-ai）；CLI/print/JSON/RPC/SDK 五种接入覆盖「进程隔离→系统集成」；MIT、活跃。

## 后果
正面：不重写循环；多模型多界面；PEK 扩展随 Pi 升级复用。
负面：Pi 快速演进 → 锁版本 + 契约测试 + 定期升级演练；Pi「不逐工具确认」默认行为不可直接用于生产 → 见 ADR-0003。

## 备选与否决
Open Interpreter（Apache-2.0，Codex fork）终端体验好但非发行版级、缺扩展体系；Upsonic（MIT）偏 Python 框架、桌面操控为传统能力、系统集成弱；自研循环成本高且无外部维护。
