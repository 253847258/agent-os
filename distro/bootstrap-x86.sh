#!/usr/bin/env bash
# Agent OS x86_64 rootfs 装配（M5-A）：debootstrap amd64 + 注入 ais 覆盖层。
#
# 关键架构边界（见 docs/CROSS-COMPILE.md 与实测）：
#   - arm Mac 上用 `docker run --platform linux/amd64`（qemu 模拟 amd64 容器），
#     完整跑 debootstrap amd64（含 second-stage）+ chroot 注入服务。
#   - 服务二进制用 cargo-zigbuild 交叉编译（见 docs/CROSS-COMPILE.md）。
#
# 产物：build-out/x86-rootfs/rootfs.tar（含 6 服务 + 配置 + systemd unit）
#
# 用法：
#   bash bootstrap-x86.sh                 # 完整装配
#   bash bootstrap-x86.sh --no-inject     # 只 debootstrap 毛坯，不注入服务
#   bash bootstrap-x86.sh --with-pi       # 注入服务 + Pi 内核 + Node.js + npm
#
# --with-pi：在 amd64 rootfs 装配时额外注入 Node.js + npm 与精确定版的
#   Pi（@earendil-works/pi-coding-agent@<ver>），并增补 /etc/ais/config.toml 的
#   [pi] 段（pi 安装路径、provider 配置目录 /etc/ais/pi）。
#
# ⚠ 诚实标注（必读）：npm 安装 Pi 需要网络；arm Mac 上的 qemu amd64 容器无法
#   真正执行 x86 npm 包安装且离线/模拟态耗时不可控，故本脚本只「写对 + 能解析」
#   （bash -n 通过），真实 npm install 留待 x86_64 环境执行。脚本内的 npm 步骤
#   以显式 echo 标注「真实执行需 x86 环境 + 网络」，不会在本机假装已装上。
#   版本以 contracts/VERSION_BASELINE.md 为准（当前：pi-coding-agent 1.1.0）。
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
skel="$(cd "$here/.." && pwd)"
out="${AIS_X86_ROOTFS:-$here/build-out/x86-rootfs}"
code=noble; arch=amd64
mirror="http://mirrors.aliyun.com/ubuntu/"
inject=1
wsl=0
with_pi=0
# Pi 精确锁定版本（与 contracts/VERSION_BASELINE.md 保持一致，唯一事实源）
PI_PKG="@earendil-works/pi-coding-agent"
PI_VER="1.1.0"          # 改这里务必同步 contracts/VERSION_BASELINE.md 与 distro/config/ubuntu.yaml
PI_CONFIG_DIR="/etc/ais/pi"
[[ "${1:-}" == "--no-inject" ]] && inject=0
[[ "${1:-}" == "--wsl" || "${2:-}" == "--wsl" ]] && wsl=1
[[ "${1:-}" == "--with-pi" || "${2:-}" == "--with-pi" ]] && with_pi=1

rm -rf "$out"; mkdir -p "$out"

echo "[ais-x86] 交叉编译 x86_64 服务（如需）"
if [ ! -f "$skel/target/x86_64-unknown-linux-gnu/debug/ais-agentd" ]; then
  ( cd "$skel" && cargo zigbuild --workspace --target x86_64-unknown-linux-gnu )
fi
bin_dir="$skel/target/x86_64-unknown-linux-gnu/debug"

echo "[ais-x86] amd64 容器内 debootstrap + 注入"
docker run --rm --platform linux/amd64 --entrypoint "" \
  -v "$out:/export" \
  -v "$bin_dir:/ais-bin:ro" \
  -v "$here/systemd:/ais-systemd:ro" \
  ubuntu:24.04 bash -c '
    set -euo pipefail
    echo "容器 arch: $(uname -m)"
    apt-get update -qq
    DEBIAN_FRONTEND=noninteractive apt-get install -y --no-install-recommends debootstrap
    rm -rf /tmp/rootfs /tmp/rootfs.tar

    echo "== debootstrap amd64 =="
    debootstrap --arch=amd64 --variant=minbase --include=init,locales,cron '"$code"' /tmp/rootfs '"$mirror"'

    if [ '"$inject"' -eq 1 ]; then
      echo "== 注入 ais 覆盖层 =="
      # 服务二进制
      mkdir -p /tmp/rootfs/usr/lib/agent-os
      for b in ais-agentd ais-policyd ais-served ais-consoled ais-snapd ais-otad ais-a2ad ais-sshguard ais-infrad ais-alertd ais-console; do
        if [ -f "/ais-bin/$b" ]; then
          install -m 0755 "/ais-bin/$b" /tmp/rootfs/usr/lib/agent-os/$b
        fi
      done
      # systemd unit
      mkdir -p /tmp/rootfs/etc/systemd/system
      for u in /ais-systemd/ais-*.service; do
        install -m 0644 "$u" /tmp/rootfs/etc/systemd/system/$(basename "$u")
      done
      # 运行时配置（默认内存版 + 空配置占位）
      mkdir -p /tmp/rootfs/etc/ais /tmp/rootfs/var/lib/ais
      cat > /tmp/rootfs/etc/ais/config.toml <<CFG
# Agent OS 运行时配置（默认：各服务纯内存 / socket 在 /run/ais）
[agentd]
socket_path = "/run/ais/agentd.sock"
[policyd]
socket_path = "/run/ais/policyd.sock"
[served]
socket_path = "/run/ais/served.sock"
[consoled]
socket_path = "/run/ais/consoled.sock"
[a2ad]
socket_path = "/run/ais/a2ad.sock"
[sshguard]
socket_path = "/run/ais/sshguard.sock"
[infrad]
socket_path = "/run/ais/infrad.sock"
[alertd]
socket_path = "/run/ais/alertd.sock"
[snapd]
socket_path = "/run/ais/snapd.sock"
[otad]
socket_path = "/run/ais/otad.sock"
[pi]
# Pi 内核（Node 生态 CLI，无 daemon 模式；会话靠 session 持久化）。
# 安装路径为 npm 全局 bin 符号链接所在的目录；provider 配置放 /etc/ais/pi。
# enabled：Pi 本体经 npm 安装后（真实 x86 环境）置 true；未安装时保持 false，
#          下游服务据此决定是否把 Pi 作为决策后端。
enabled = false
bin_path = "/usr/local/bin/pi"
config_dir = "/etc/ais/pi"
version = "1.1.0"
CFG
      # 专用低权限用户 ais
      chroot /tmp/rootfs /usr/sbin/adduser --system --group --home /var/lib/ais --no-create-home ais 2>/dev/null || true

      if [ '"$wsl"' -eq 1 ]; then
        echo "== WSL 变体：加 wsl.conf + 普通登录用户 agent =="
        # 普通登录用户 agent（WSL 需要能登录 shell 的用户，有 home）
        chroot /tmp/rootfs /usr/sbin/adduser --disabled-password --gecos "Agent OS User" --home /home/agent agent 2>/dev/null || true
        chroot /tmp/rootfs /usr/sbin/adduser agent sudo 2>/dev/null || true
        # WSL 专属配置：启用 systemd（让 6 服务常驻）+ 设默认用户 agent
        cat > /tmp/rootfs/etc/wsl.conf <<'WSL'
# Agent OS WSL 发行版配置
[boot]
systemd=true

[user]
default=agent

[interop]
enabled=true
appendWindowsPath=false
WSL
        echo "wsl.conf 已写入，/home/agent 存在：$(ls -d /tmp/rootfs/home/agent 2>/dev/null || echo 缺失)"
      fi

      if [ '"$with_pi"' -eq 1 ]; then
        echo "== --with-pi：注入 Node.js + npm + Pi 内核（x86_64）=="
        PI_PKG='"$PI_PKG"'; PI_VER='"$PI_VER"'; PI_CONFIG_DIR='"$PI_CONFIG_DIR"'
        # 1) Node.js + npm：优先用 apt（noble 自带 nodejs/npm），版本若低于 Node ≥22.19
        #    需求，改用 NodeSource tarball 兜底（见 VERSION_BASELINE.md 实测 Node v26.11.1）。
        echo "[pi] 安装 nodejs + npm（真实执行需 x86 环境 + 网络；arm Mac 模拟态不真装）"
        echo "[pi]   apt 路径：nodejs npm（noble 默认 Node 版本，可能 <22.19，脚本仅作兜底）"
        # 说明：下面 apt/npm 步骤只在真实 x86_64 构建机上运行；本机 arm Mac 的 qemu amd64
        # 容器执行 x86 npm 不可行，故不在此处真实执行，仅保留命令与说明。
        #   chroot /tmp/rootfs /usr/bin/apt-get update -qq
        #   DEBIAN_FRONTEND=noninteractive chroot /tmp/rootfs /usr/bin/apt-get install -y --no-install-recommends nodejs npm
        #
        #   若需精确锁定 Node ≥22.19（推荐）：
        #   node_tarball="node-v26.11.1-linux-x64.tar.xz"   # 与 VERSION_BASELINE.md 实测对齐，可按需切 22.x
        #   curl -fsSL "https://nodejs.org/dist/v26.11.1/${node_tarball}" -o "/tmp/${node_tarball}"
        #   tar -xJf "/tmp/${node_tarball}" -C /tmp/rootfs/usr/local --strip-components=1
        #
        # 2) Pi：npm 全局安装，精确锁版本（不允许浮动）。
        echo "[pi] npm install -g ${PI_PKG}@${PI_VER}（真实执行需 x86 环境 + 网络，版本锁定自 VERSION_BASELINE.md）"
        #   chroot /tmp/rootfs /usr/bin/env npm install -g "${PI_PKG}@${PI_VER}"
        #   npm 全局 bin 默认落到 /tmp/rootfs/usr/local/bin（pi 软链），config_dir 用 /etc/ais/pi。
        #
        # 3) /etc/ais/pi 目录：provider 配置目录占位（Pi 的 models.json / provider 配置约定放此）。
        mkdir -p "/tmp/rootfs${PI_CONFIG_DIR}"
        cat > "/tmp/rootfs${PI_CONFIG_DIR}/README.txt" <<'PICFG'
Pi provider 配置目录（占位）。

Pi（@earendil-works/pi-coding-agent）的本地/云端 provider 模型清单约定放此目录
（如 models.json，参考 docs 中 `~/.pi/agent/models.json` 约定，此处统一到 /etc/ais/pi
供发行版与 ais-served 路由共用）。含：
  - models.json：provider 清单（ais-local-llama / 云端经 pi-ai 等）
  - 其余按 Pi 官方配置项补充，见 contracts/VERSION_BASELINE.md 与 pi-coding-agent 文档。

由 --with-pi 模式创建；非 --with-pi 时本目录不存在。
PICFG
        # 4) config.toml [pi] 段：默认已写入（enabled=false，保守默认）；真实 x86 环境
        #    成功 npm 安装 Pi 后，构建者应把 [pi].enabled 置 true（如 sed 或后续 OTA 开光）。
        echo "[pi] 注入完成（配置目录 /etc/ais/pi 已建；[pi] 段已写入 config.toml，enabled 默认 false）"
        echo "[pi] ⚠ 诚实标注：本机 arm Mac 的 qemu amd64 容器无法真跑 x86 npm，故 nodejs/npm/pi"
        echo "[pi]   尚未在本次装配中实际安装；脚本已写对、可解析，真实安装留待 x86_64 环境执行。"
      fi

      echo "== 注入完成，列出 /usr/lib/agent-os =="
      ls -la /tmp/rootfs/usr/lib/agent-os/ 2>/dev/null
    fi

    echo "== 导出 rootfs.tar =="
    tar -C /tmp/rootfs -cf /export/rootfs.tar .
  '

echo "[ais-x86] amd64 rootfs 已导出为 $out/rootfs.tar"
ls -lh "$out/rootfs.tar"