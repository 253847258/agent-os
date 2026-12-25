# Agent OS Hyper-V 一键部署脚本（Windows PowerShell，管理员运行）
# 用法：把 agent-os-x86.vhdx 放同目录，然后：
#   powershell -ExecutionPolicy Bypass -File deploy-agent-os-hyperv.ps1
param(
    [string]$VmName = "agent-os",
    [string]$VhdxPath = ".\agent-os-x86.vhdx",
    [int]$MemoryGB = 4,
    [int]$CpuCount = 2
)

$ErrorActionPreference = "Stop"

Write-Host "=== Agent OS Hyper-V 部署 ===" -ForegroundColor Cyan

# 1. 检查 Hyper-V
if (-not (Get-Command Get-VM -ErrorAction SilentlyContinue)) {
    Write-Host "未检测到 Hyper-V。请先启用：Enable-WindowsOptionalFeature -Online -FeatureName Microsoft-Hyper-V-All" -ForegroundColor Red
    exit 1
}
Write-Host "[1/4] Hyper-V 已检测" -ForegroundColor Green

# 2. 检查 VHDX
$vhdx = (Resolve-Path $VhdxPath).Path
if (-not (Test-Path $vhdx)) {
    Write-Host "找不到 VHDX: $vhdx" -ForegroundColor Red
    exit 1
}
Write-Host "[2/4] VHDX: $vhdx ($([math]::Round((Get-Item $vhdx).Length/1GB,2)) GB)" -ForegroundColor Green

# 3. 若已有同名 VM，删除（幂等重装）
if (Get-VM -Name $VmName -ErrorAction SilentlyContinue) {
    Write-Host "[3/4] 删除已有 VM $VmName ..." -ForegroundColor Yellow
    Stop-VM -Name $VmName -Force -ErrorAction SilentlyContinue
    Remove-VM -Name $VmName -Force
}
Write-Host "[3/4] 新建 Gen2 VM + 挂载 VHDX..." -ForegroundColor Green
New-VM -Name $VmName -Generation 2 -MemoryStartupBytes ($MemoryGB * 1GB) -NoVHD
Set-VM -Name $VmName -ProcessorCount $CpuCount
Set-VMFirmware -VMName $VmName -EnableSecureBoot Off
Add-VMHardDiskDrive -VMName $VmName -Path $vhdx

# 4. 启动
Write-Host "[4/4] 启动 VM..." -ForegroundColor Green
Start-VM -Name $VmName

Write-Host ""
Write-Host "部署完成！连接控制台:" -ForegroundColor Cyan
Write-Host "  vmconnect.exe localhost `"$VmName`"" -ForegroundColor White
Write-Host "验证 6 服务: sudo systemctl list-units --type=service | grep ais-" -ForegroundColor White
