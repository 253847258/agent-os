# 本地模型清单与下载/校验（M1 实装）

| 档位 | 模型建议 | 量化 | 用途 |
|---|---|---|---|
| desktop 默认 | Qwen/DeepSeek 7–8B 小模型 | 4–6bit | 日常/隐私任务 |
| edge/mini | 3B/8B 量化 | 4bit | 轻量（M5+） |
| developer | 14–32B | 按硬件 | 本地更大的推理 |

- 模型经 `ais-served` 提供 OpenAI 兼容端点；下载用 `models/fetch.sh`（M1 实装），校验 sha256 与签名。
- 规格与 tool-calling 评测结论写回 contracts/VERSION_BASELINE.md。
