# 原升 Agent OS · 第三方依赖与许可清单（准入模板）

> 所有外部组件引入前登记：用途/版本/许可/义务/状态。已确认事实见备注；最终以法务复核与打包许可证文本为准。

| 组件 | 用途 | 许可 | 注意 | 状态 |
|---|---|---|---|---|
| earendil-works/pi | 智能体内核 | MIT | 锁版本、升级演练 | 建议采用 |
| @earendil-works/pi-durable | 持久引擎(候选) | 以包声明为准 | 实验性 API | 待 M0 |
| llama.cpp (ggml-org) | 本地推理 | MIT | 按硬件档位内置 | 采用 |
| Ollama (ollama/ollama) | 本地推理(候选) | MIT | 服务化封装 | 采用(候选) |
| vLLM | 本地/服务推理(可) | Apache-2.0 | 开发档 | 可选 |
| Open Interpreter | 对标对象(不引入) | Apache-2.0 | — | 仅参考 |
| Upsonic(前 gpt-computer-assistant) | 对标对象(不引入) | MIT | — | 仅参考 |
| COSMIC(System76) | 桌面组件(评估) | GPL-3.0 | GPL 传染性评估 | 评估 |
| Ubuntu 26.04 LTS | 发行底座 | 各组件开源 | Canonical 商标政策 | 采用 |
| FydeOS | 参考(不引入) | BSD-2-Clause(构建脚本) | — | 仅参考 |
| whisper.cpp(如做语音) | 语音转写 | MIT | M5+ | 候选 |
| systemd / GNOME | 底座与服务 | LGPL-2.1+ / GPL 系列 | 随发行版 | 采用 |

## 引入新依赖检查单
- [ ] 用途、更小替代、SPDX 与例外已读、NOTICE 义务、安全评审、锁版本、登记本表。
- [ ] 若在执行器内加载：是扩展还是工具？是否需要沙箱内加载？能否被提示注入利用？
