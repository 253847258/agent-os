#!/usr/bin/env bash
# Agent OS x86_64 服务器 qcow2 出盘（M5-B）：x86_64 rootfs -> 可启动 headless qcow2。
#
# 与 arm64 make-qcow2.sh 的差异（关键）：
#   - 用 amd64 容器（--platform linux/amd64，qemu 模拟）出 x86_64 盘。
#   - grub 用 grub-efi-amd64；x86 的 grub 有 ahci/ata/scsi 模块，无 arm64 的 virtio 死结。
#   - 内核用 linux-image-generic（amd64 元包，会自动带 firmware，但服务器可接受）。
#   - apt 源用普通 ubuntu（mirrors.aliyun.com/ubuntu），非 ubuntu-ports。
#
# 产物：build-out/images-x86/agent-os-x86.qcow2
#
# 用法：bash make-qcow2-x86.sh [--dry-run]
set -euo pipefail
here="$(cd "$(dirname "$0")" && pwd)"

ROOTFS="${AIS_X86_ROOTFS_TAR:-$here/build-out/x86-rootfs/rootfs.tar}"
OUT_DIR="$here/build-out/images-x86"
SIZE="${AIS_X86_SIZE:-8G}"
ARCH=amd64
GRUB_TARGET=x86_64-efi
GRUB_PKG=grub-efi-amd64
IMG_NAME="agent-os-x86"
IMAGE="ubuntu:24.04"     # amd64 base 镜像，qemu 模拟跑
DRY_RUN=0
[[ "${1:-}" == "--dry-run" ]] && DRY_RUN=1

[[ -f "$ROOTFS" ]] || { echo "[ais-x86-qcow2] rootfs.tar 不存在: $ROOTFS" >&2; exit 3; }
mkdir -p "$OUT_DIR"
RAW="$OUT_DIR/$IMG_NAME.raw"
QCW2="$OUT_DIR/$IMG_NAME.qcow2"

say() { echo "[ais-x86-qcow2] $*"; }
run() { say "RUN> $*"; [[ $DRY_RUN -eq 1 ]] || "$@"; }

say "rootfs=$ROOTFS out=$OUT_DIR size=$SIZE grub=$GRUB_TARGET dry-run=$DRY_RUN"

run docker run --rm --platform linux/amd64 --privileged --entrypoint "" \
  -v "$OUT_DIR:/out" \
  -v "$(cd "$(dirname "$ROOTFS")" && pwd):/rootfs-src:ro" \
  "$IMAGE" bash -c "
    set -euo pipefail
    export DEBIAN_FRONTEND=noninteractive
    echo \"容器 arch: \$(uname -m)\"
    # 换 aliyun 源（x86 普通 ubuntu 源）
    sed -i 's|archive.ubuntu.com|mirrors.aliyun.com|g' /etc/apt/sources.list.d/ubuntu.sources 2>/dev/null || true
    sed -i 's|archive.ubuntu.com|mirrors.aliyun.com|g' /etc/apt/sources.list 2>/dev/null || true
    apt-get update -qq
    apt-get install -y --no-install-recommends qemu-utils gdisk dosfstools grub-efi-amd64 efibootmgr
    echo '== 工具链就绪 =='

    raw=/out/$IMG_NAME.raw
    qcow2=/out/$IMG_NAME.qcow2
    qemu-img create -f raw \"\$raw\" '$SIZE'

    # GPT：EFI 分区 + 根分区（x86 用标准 GPT + EFI）
    sgdisk --zap-all \"\$raw\"
    sgdisk -n 1:0:+256M -t 1:ef00 -n 2:0:0 -t 2:8300 \"\$raw\"
    sgdisk -e \"\$raw\" || true
    sec1=\$(sgdisk -i 1 \"\$raw\" | awk '/First sector/{print \$3}' | tr -d '[:space:]')
    sec2=\$(sgdisk -i 2 \"\$raw\" | awk '/First sector/{print \$3}' | tr -d '[:space:]')
    last1=\$(sgdisk -i 1 \"\$raw\" | awk '/Last sector/{print \$3}' | tr -d '[:space:]')
    last2=\$(sgdisk -i 2 \"\$raw\" | awk '/Last sector/{print \$3}' | tr -d '[:space:]')
    l1=\$(losetup -f --show -o \$((sec1*512)) --sizelimit \$(((last1-sec1+1)*512)) \"\$raw\")
    l2=\$(losetup -f --show -o \$((sec2*512)) --sizelimit \$(((last2-sec2+1)*512)) \"\$raw\")
    mkfs.vfat -F32 \"\$l1\"
    mkfs.ext4 -F \"\$l2\"

    # 解包 rootfs
    mkdir -p /mnt
    mount \"\$l2\" /mnt
    tar -C /mnt -xf /rootfs-src/rootfs.tar
    mount --bind /proc /mnt/proc
    mount --bind /sys /mnt/sys
    mount --bind /dev /mnt/dev

    # 写 apt 源 + 装内核 + grub（chroot 进 amd64 rootfs）
    printf '%s\n' \
      'deb http://mirrors.aliyun.com/ubuntu/ noble main restricted universe multiverse' \
      'deb http://mirrors.aliyun.com/ubuntu/ noble-updates main restricted universe multiverse' \
      > /mnt/etc/apt/sources.list
    chroot /mnt /usr/bin/env bash -c '
      set -euo pipefail
      export DEBIAN_FRONTEND=noninteractive
      apt-get update -o Acquire::Retries=3
      apt-get install -y linux-image-generic grub-efi-amd64 efibootmgr
    '

    # 挂 EFI + 装 grub（x86_64-efi，无需 virtio workaround）
    mkdir -p /mnt/boot/efi
    mount \"\$l1\" /mnt/boot/efi
    chroot /mnt /usr/bin/env grub-install --target=x86_64-efi --boot-directory=/boot --efi-directory=/boot/efi --bootloader-id=agent-os --no-nvram --removable

    # 手写 grub.cfg（用 search.fs_uuid 定位，不硬编码设备名）
    root_uuid=\$(blkid -s UUID -o value \"\$l2\")
    kernel=\$(ls /mnt/boot/vmlinuz-* 2>/dev/null | head -1 | xargs basename)
    initrd=\$(ls /mnt/boot/initrd.img-* 2>/dev/null | head -1 | xargs basename)
    cat > /mnt/boot/grub/grub.cfg <<GRUBCFG
set default=0
set timeout=5
search --no-floppy --fs-uuid --set=root \$root_uuid
menuentry 'Agent OS (Ubuntu noble, amd64)' {
    linux /boot/\$kernel root=UUID=\$root_uuid rw console=ttyS0 console=tty0
    initrd /boot/\$initrd
}
GRUBCFG
    # ESP stub
    cat > /mnt/boot/efi/EFI/BOOT/grub.cfg <<STUB
search.fs_uuid \$root_uuid root
set prefix=(\\\$root)'/boot/grub'
configfile \\\$prefix/grub.cfg
STUB
    echo \"grub.cfg 已写入（kernel=\$kernel initrd=\$initrd uuid=\$root_uuid）\"

    # 卸载 + 转 qcow2
    umount /mnt/boot/efi || true
    umount /mnt/dev /mnt/proc /mnt/sys || true
    umount /mnt || true
    losetup -d \"\$l1\" \"\$l2\"
    qemu-img convert -f raw -O qcow2 \"\$raw\" \"\$qcow2\"
    rm -f \"\$raw\"
    echo '== 产物 =='
    qemu-img info \"\$qcow2\"
  "

say "已生成（或 dry-run）: $QCW2"
[[ $DRY_RUN -eq 1 ]] && say "（--dry-run 未真正构建）"
exit 0
