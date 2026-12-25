# Agent OS · Hyper-V 部署指南

> 状态：**产物就绪，待 Windows 端实测** · 日期：2026-12-25
> 产物：`distro/build-out/images-x86/agent-os-x86.vhdx`（3.07GB，dynamic，x86_64）

## 一、这是什么

一个可直接挂到 Hyper-V 的 Agent OS x86_64 虚拟机磁盘（VHDX 动态扩展格式）。
镜像已经是 UEFI + GPT + grub-efi-amd64，适配 Hyper-V **第 2 代（Gen2）**虚拟机。

## 二、导入步骤（PowerShell 管理员）

```powershell
# 1. 新建 Gen2 VM（不建磁盘）
New-VM -Name "agent-os" -Generation 2 -MemoryStartupBytes 4GB -NoVHD

# 2. 关键：Gen2 + 当前镜像需关闭 Secure Boot（见下「Secure Boot」说明）
Set-VMFirmware -VMName "agent-os" -EnableSecureBoot Off

# 3. 挂载 VHDX
Add-VMHardDiskDrive -VMName "agent-os" -Path "C:\path\to\agent-os-x86.vhdx"

# 4. 启动
Start-VM -Name "agent-os"

# 5. 连接控制台（看启动过程 / 登录）
vmconnect.exe localhost "agent-os"
```

或用 Hyper-V 管理器 GUI：新建 → 第 2 代 → 使用现有虚拟硬盘 → 选 vhdx。

## 三、Secure Boot 说明（诚实声明）

- 镜像是 UEFI + GPT，**架构上适配 Gen2**。
- 已装 `grub-efi-amd64-signed`（带签名的 grub）。
- **但 ESP 里未装 `shim`（shimx64.efi）**——Ubuntu 的完整 Secure Boot 信任链是
  `shim → grub → kernel`，当前 `grub-install --removable` 直接装了 grub，缺少 shim 环节。
- **因此首发需关闭 Secure Boot**（`Set-VMFirmware -EnableSecureBoot Off`）。
- 后续要开 Secure Boot，需在镜像里补装 `shim-signed` 并在 ESP 放 `shimx64.efi`（M5 后续项）。

## 四、重要边界

1. **本机无法实测**：当前开发机是 macOS，Hyper-V 是 Windows 专属，本指南按镜像结构
   + Hyper-V Gen2 标准做法编写，未做 Windows 端端到端启动实测。
2. **VHDX 由 qcow2 转换**：`qemu-img convert -f qcow2 -O vhdx -o subformat=dynamic`，
   dynamic 稀疏格式，实际 2.87GB / 虚拟 8GB。
3. **本地模型未内置**：与 WSL/服务器镜像一致，Pi 内核 + 模型需首次进入后安装。

## 五、验证清单（Windows 上执行后回填）

- [ ] `New-VM -Generation 2` 创建成功
- [ ] 关闭 Secure Boot 后 VM 能启动
- [ ] 能看到 grub 菜单 → 进入 Ubuntu 登录
- [ ] 6 个 `ais-*` 服务 systemd active
