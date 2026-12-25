#!/usr/bin/env bash
# Agent OS x86_64 Live ISO 手搓脚本（M5-E：不用 live-build，直接 xorriso 打 casper + iso-hybrid）。
#
# 为什么手搓：live-build 偏 Debian 生态，出 Ubuntu ISO 连踩三坑（virtiofs tar / debian
# security 源 / debian-archive-keyring），成本高。改用手搓，复用已有 x86_64 rootfs + 内核。
#
# 产物：build-out/iso/agent-os-live-amd64.iso（iso-hybrid，可 dd 到 U 盘）
#
# 用法：bash make-live-iso.sh
# 前置：先有 build-out/x86-rootfs/rootfs.tar（M5-A 产物）
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"
ROOTFS_TAR="${AIS_LIVE_ROOTFS:-$here/build-out/x86-rootfs/rootfs.tar}"
OUT_DIR="$here/build-out/iso"
ISO_NAME="agent-os-live-amd64.iso"

[[ -f "$ROOTFS_TAR" ]] || { echo "rootfs.tar 不存在: $ROOTFS_TAR（先跑 bootstrap-x86.sh）" >&2; exit 1; }
mkdir -p "$OUT_DIR"

docker run --rm --platform linux/amd64 --privileged --entrypoint "" \
  -v "$(cd "$(dirname "$ROOTFS_TAR")" && pwd):/rootfs-src:ro" \
  -v "$OUT_DIR:/export" \
  ubuntu:24.04 bash -c '
    set -euo pipefail
    export DEBIAN_FRONTEND=noninteractive
    sed -i "s|archive.ubuntu.com|mirrors.aliyun.com|g" /etc/apt/sources.list.d/ubuntu.sources 2>/dev/null || true
    apt-get update -qq >/dev/null 2>&1
    apt-get install -y --no-install-recommends xorriso squashfs-tools isolinux genisoimage linux-image-generic >/dev/null 2>&1

    # 工作目录（容器内 /tmp，避免 virtiofs tar 失败）
    rm -rf /tmp/live; mkdir -p /tmp/live/rootfs /tmp/live/iso
    cd /tmp/live

    echo "== 1) 解包 rootfs =="
    tar -xf /rootfs-src/rootfs.tar -C /tmp/live/rootfs

    echo "== 2) 提取内核/initrd（从刚解包的 rootfs）=="
    mkdir -p /tmp/live/iso/casper /tmp/live/iso/boot
    KVER=$(ls /tmp/live/rootfs/boot/vmlinuz-* 2>/dev/null | head -1 | sed "s|.*vmlinuz-||")
    cp /tmp/live/rootfs/boot/vmlinuz-$KVER /tmp/live/iso/casper/vmlinuz
    cp /tmp/live/rootfs/boot/initrd.img-$KVER /tmp/live/iso/casper/initrd
    echo "kernel=$KVER"

    echo "== 3) 打 casper squashfs（filesystem.squashfs）=="
    mksquashfs /tmp/live/rootfs /tmp/live/iso/casper/filesystem.squashfs -comp xz -noappend 2>&1 | tail -2
    ls -lh /tmp/live/iso/casper/filesystem.squashfs

    echo "== 4) 引导器（BIOS isolinux + UEFI grub）=="
    # isolinux
    mkdir -p /tmp/live/iso/isolinux
    cp /usr/lib/ISOLINUX/isolinux.bin /tmp/live/iso/isolinux/
    cp /usr/lib/syslinux/modules/bios/*.c32 /tmp/live/iso/isolinux/ 2>/dev/null || true
    cat > /tmp/live/iso/isolinux/isolinux.cfg <<CFG
default live
label live
  kernel /casper/vmlinuz
  append initrd=/casper/initrd boot=casper quiet splash --
CFG
    # UEFI grub（最小：用系统 grub）
    mkdir -p /tmp/live/iso/boot/grub
    cat > /tmp/live/iso/boot/grub/grub.cfg <<GRUB
set default=0
set timeout=5
menuentry "Agent OS Live (amd64)" {
    linux /casper/vmlinuz boot=casper
    initrd /casper/initrd
}
GRUB

    echo "== 5) xorriso 打 iso-hybrid =="
    xorriso -as mkisofs -o /export/$ISO_NAME \
      -isohybrid-mbr /usr/lib/ISOLINUX/isohdpfx.bin \
      -c isolinux/boot.cat -b isolinux/isolinux.bin -no-emul-boot \
      -boot-load-size 4 -boot-info-table \
      -eltorito-alt-boot -e boot/grub/efi.img -no-emul-boot \
      -isohybrid-gpt-basdat \
      /tmp/live/iso 2>&1 | tail -3

    echo "== 产物 =="
    ls -lh /export/$ISO_NAME
    file /export/$ISO_NAME 2>/dev/null || true
  '

echo "[ais-live-x86] 完成: $OUT_DIR/$ISO_NAME"
ls -lh "$OUT_DIR/$ISO_NAME" 2>/dev/null || echo "ISO 未生成"
