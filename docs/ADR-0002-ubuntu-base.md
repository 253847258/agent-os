# ADR-0002 · 发行底=Ubuntu，智能体作系统服务而非应用

- 状态：**已接受（Pi RPC 实测可行，Pi Durable 待真机）** · 日期：2026-12-24

## 决策
以开源 Ubuntu 26.04 LTS 为发行底座；智能体做成 `ais-*` 的 systemd 常驻系统服务（专用低权限用户），而非用户态 app。分发用可启动 ISO + 预装云镜像（qcow2/raw），升级走 Ubuntu 常规 + 覆盖层 OTA。

## 理由
获得 systemd、安全沙箱、apt/snap、installer、镜像、OTA 全套发行能力；「一键安装、一处升级、可回滚、可批量部署」。

## 后果
正面：系统级权限与恢复边界天然成立。
负面：发行工程量（live-build、分区、签名、OTA）；需镜像/ISO 工具链与硬件适配。

## 附：M0 SPIKE 实测（2026-12-24 增补）

见 `../m0-spike/SPIKE-1-pi-engine.md`。要点：
- Pi RPC（`pi --mode rpc`）可作为长驻子进程引擎，握手/事件流/`agent_settled` 语义实测通过。
- 会话 JSONL 逐条目原子刷写；SIGKILL 不损坏；`--continue` 可跨进程恢复上下文。
- RPC 层 **无** 原生 requestId 幂等 → 幂等由宿主侧（ais-agentd 的 idempotency_key 表）实现，与本文件 ADR-0003 的宿主治理一致。
- 引擎选型维持「双轨」：Pi RPC 已验证、Pi Durable 仍待真机直测。
