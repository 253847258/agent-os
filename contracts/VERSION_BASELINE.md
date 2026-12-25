# 版本基线（待 M0 填实）

| 组件 | 实际锁定值（运行后填写） | 备注 |
|---|---|---|
| Ubuntu 底座 | 26.04 LTS；24.04 LTS 兼容 | CI 双版本 |
| Node.js | v26.11.1（实测，满足 ≥22.19） | 本机 macOS darwin arm64 |
| `@earendil-works/pi-coding-agent` | 1.1.0（实测 `pi --version`） | /opt/homebrew/bin/pi |
| `@earendil-works/pi-durable` | 待填（若选用） | 需同时锁定 pi-ai/chord；实验性 |
| llama.cpp | 0.6.0（实测 `llama-server --version`） | Apple Silicon，Metal（-ngl 99） |
| 默认本地模型 | Qwen2.5-7B-Instruct Q4_K_M（两片 4.4GB） | tool-calling 实测通过；Pi 内核链路通过；需 llama-server --ctx-size ≥32768（Pi system prompt 含 skills ~10K tokens） |
| contracts 版本 | 0.1.0（2026-12-24 草案） | 不兼容修改升版本并写变更 |
EOF
sed -n '1p' /dev/null