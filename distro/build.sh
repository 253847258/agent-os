#!/usr/bin/env bash
# 骨架：在容器内用 live-build 装配 Agent OS 可启动 ISO。
#
# 依赖：docker + agent-os/live-build:24.04 镜像（见 Dockerfile.build）。
# 用法：bash build.sh [desktop|mini] [--minimal]
#   --minimal  只出最小 Ubuntu live ISO（不含 ais 覆盖层），用于验证工具链闭环。
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
profile="${AIS_PROFILE:-desktop}"
minimal=0
if [[ "${1:-}" == "--minimal" ]]; then minimal=1; profile="minimal"; fi
out="${AIS_OUT:-$here/build-out}"
mkdir -p "$out"

if [[ "$minimal" -eq 1 ]]; then
  # 最小验证：只 live-build 一个 ubuntu 底座，证明工具链闭环（M1 纵切前置门槛）
  docker run --rm --privileged -v "$out:/build" agent-os/live-build:24.04 \
    config --distribution noble --architectures arm64 \
           --binary-images iso-hybrid --bootstrap debootstrap \
           --mirror-bootstrap http://mirrors.aliyun.com/ubuntu-ports/ \
           --mirror-chroot http://mirrors.aliyun.com/ubuntu-ports/ \
           --debian-installer none
  docker run --rm --privileged -v "$out:/build" agent-os/live-build:24.04 build
  echo "[ais-live] minimal ISO built -> $out"
  exit 0
fi

# 完整：读 ubuntu.yaml 装配 ais 覆盖层（M1 后续实现，见 config/ubuntu.yaml）
echo "[ais-live] full profile build not yet implemented; use --minimal first"
exit 1
