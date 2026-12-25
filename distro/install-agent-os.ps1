# Agent OS WSL 一键安装脚本（Windows PowerShell，管理员运行）
# 用法：把 rootfs.tar 和本脚本放同一目录，然后：
#   powershell -ExecutionPolicy Bypass -File install-agent-os.ps1
param(
    [string]$DistroName = "agent-os",
    [string]$InstallPath = "C:\WSL\agent-os",
    [string]$RootfsTar = ".\rootfs.tar"
)

$ErrorActionPreference = "Stop"

Write-Host "=== Agent OS WSL 安装 ===" -ForegroundColor Cyan

# 1. 检查 WSL
if (-not (Get-Command wsl -ErrorAction SilentlyContinue)) {
    Write-Host "未检测到 WSL，请先运行: wsl --install" -ForegroundColor Yellow
    exit 1
}
Write-Host "[1/4] WSL 已检测" -ForegroundColor Green

# 2. 检查 rootfs.tar
if (-not (Test-Path $RootfsTar)) {
    Write-Host "找不到 rootfs.tar: $RootfsTar" -ForegroundColor Red
    exit 1
}
Write-Host "[2/4] rootfs.tar 存在: $(Get-Item $RootfsTar).Length 字节" -ForegroundColor Green

# 3. 若已存在同名发行版，先卸载（幂等重装）
$existing = wsl --list --quiet 2>$null
if ($existing -match "^\s*$DistroName\s*$") {
    Write-Host "[3/4] 检测到同名发行版，先卸载旧版..." -ForegroundColor Yellow
    wsl --unregister $DistroName
}
New-Item -ItemType Directory -Force -Path $InstallPath | Out-Null
Write-Host "[3/4] 导入发行版..." -ForegroundColor Green
wsl --import $DistroName $InstallPath $RootfsTar --version 2

# 4. 验证
Write-Host "[4/4] 验证..." -ForegroundColor Green
wsl --list --verbose | Select-String $DistroName
Write-Host ""
Write-Host "安装完成！进入方式:" -ForegroundColor Cyan
Write-Host "  wsl -d $DistroName --user agent" -ForegroundColor White
Write-Host "验证 6 服务: systemctl list-units --type=service | grep ais-" -ForegroundColor White
