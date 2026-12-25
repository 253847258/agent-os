#!/usr/bin/env bash
# Agent OS x86_64 qcow2 → Hyper-V VHDX 转换脚本（M5-D）。
# 用法：bash to-vhdx.sh（依赖已产出的 agent-os-x86.qcow2）
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
QCW2="$here/build-out/images-x86/agent-os-x86.qcow2"
VHDX="$here/build-out/images-x86/agent-os-x86.vhdx"

[[ -f "$QCW2" ]] || { echo "qcow2 不存在: $QCW2（先跑 make-qcow2-x86.sh）" >&2; exit 1; }

echo "[ais-vhdx] $QCW2 -> $VHDX"
docker run --rm --platform linux/amd64 --entrypoint "" \
  -v "$here/build-out/images-x86:/out" ubuntu:24.04 bash -c '
    apt-get update -qq >/dev/null 2>&1
    apt-get install -y --no-install-recommends qemu-utils >/dev/null 2>&1
    qemu-img convert -f qcow2 -O vhdx -o subformat=dynamic /out/agent-os-x86.qcow2 /out/agent-os-x86.vhdx
    qemu-img info /out/agent-os-x86.vhdx | grep -E "file format|virtual size|disk size"
  '

echo "[ais-vhdx] 完成: $VHDX"
ls -lh "$VHDX"
