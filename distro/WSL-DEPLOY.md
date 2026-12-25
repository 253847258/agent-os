# Agent OS · WSL 发行版部署指南

> 状态：**产物就绪，待 Windows 端实测** · 日期：2026-12-25
> 产物：`distro/build-out/x86-rootfs/rootfs.tar`（223MB，x86_64，已含 6 服务 + systemd + wsl.conf）

## 一、这是什么

一个可直接导入 Windows WSL2 的 Agent OS 发行版。导入后 `wsl -d agent-os` 即进入，
6 个 `ais-*` 服务经 systemd 自动常驻（已配 `wsl.conf` 的 `systemd=true`）。

## 二、前置（Windows 侧）

- Windows 11 或 Windows 10 build 1903+（WSL2 需要）
- 新版 WSL（Microsoft Store 版，支持 systemd）
- 已执行一次 `wsl --install`（首次安装 WSL 内核）

## 三、导入步骤（PowerShell 管理员）

```powershell
# 1. 确认 WSL 版本支持 systemd
wsl --version

# 2. 导入 Agent OS（rootfs.tar 需先拷贝到 Windows 可达路径）
wsl --import agent-os C:\WSL\agent-os .\rootfs.tar --version 2

# 3. 进入
wsl -d agent-os

# 4. 验证 6 服务经 systemd 常驻
systemctl list-units --type=service | grep ais-
# 期望看到 ais-agentd/policyd/served/consoled/snapd/otad 六项 active

# 5. 验证 CLI（以 agent 用户）
wsl -d agent-os --user agent
ais --help          # 或 /usr/lib/agent-os/ais-agentd 自检输出
```

## 四、技术要点（已据微软官方文档校准）

| 项 | 说明 |
|---|---|
| 导入命令 | `wsl --import <Name> <Location> <rootfs.tar> --version 2` |
| systemd | `/etc/wsl.conf` 的 `[boot] systemd=true`（WSL2 + 新版 WSL） |
| 默认用户 | import 的发行版不能用 `--default-user`，用 `/etc/wsl.conf` 的 `[user] default=agent` |
| 登录用户 | `agent`（uid=1000，`/bin/bash`，含 sudo）；服务用低权限 `ais`（nologin） |
| 变更生效 | 改 wsl.conf 后需 `wsl --shutdown` 或 `wsl --terminate <Name>` 重启 |

## 五、重要边界（诚实声明）

1. **本机无法实测**：当前开发机是 macOS，`wsl --import` 只能在 Windows 上跑，
   本文按微软官方文档 + 产物结构校验，未做 Windows 端端到端实测。
2. **本地模型未内置**：rootfs 是 minbase，未含 Pi 内核、llama.cpp 与模型
   （体积考虑）。首次进入后需 `apt install` + 下载 Pi + 模型，或在后续 M5 版本内置。
3. **systemd 依赖新版 WSL**：旧 inbox 版 WSL 不支持 systemd，需从 Store 升级。

## 六、验证清单（Windows 上执行后回填）

- [ ] `wsl --import` 成功、`wsl -d agent-os` 可进入
- [ ] `systemctl` 可列出 6 个 `ais-*` 服务且 active
- [ ] `wsl -d agent-os --user agent` 默认用户为 agent
- [ ] 服务间 RPC：`/run/ais/agentd.sock` 存在、可调用
