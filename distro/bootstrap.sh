#!/usr/bin/env bash
# Agent OS 底座 bootstrap（分层第一步）：容器内 debootstrap arm64 Ubuntu 最小 rootfs。
# 关键：debootstrap 在容器内 overlayfs(/tmp) 上跑，完成后打包导出到挂载卷，
#       直接挂载宿主目录会因 colima/VirtioFS 导致 tar 解压失败。
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
out="${AIS_ROOTFS:-$here/build-out/rootfs}"
code=noble; arch=arm64
mirror="http://mirrors.aliyun.com/ubuntu-ports/"
rm -rf "$out"; mkdir -p "$out"
docker run --rm --privileged --entrypoint "" \
  -v "$out:/export" agent-os/live-build:24.04 bash -c "
    set -euo pipefail
    rm -rf /tmp/rootfs /tmp/rootfs.tar
    debootstrap --arch=$arch --variant=minbase --include=init,locales,cron $code /tmp/rootfs $mirror
    tar -C /tmp/rootfs -cf /export/rootfs.tar .
  "
echo "[ais-bootstrap] arm64 Ubuntu $code rootfs 已导出为 $out/rootfs.tar"
ls -lh "$out"/rootfs.tar
