#!/usr/bin/env bash
# Agent OS 出 qcow2 云镜像脚本（分层第三步：rootfs.tar -> 可启动 qcow2）。
#
# 流程：解包 rootfs.tar -> 容器内 apt 装内核(linux-image-generic) + linux-firmware
#       -> 挂 RAW 盘写入根分区 -> 装配 GRUB EFI -> qemu-img 转为可启动 qcow2。
#
# 依赖：docker + agent-os/live-build:24.04 镜像（qemu-img/sgdisk/mkfs.vfat/grub-efi-arm64
#       等工具全在容器内，宿主无需额外安装 qemu-img）。
# 边界：arm64 qcow2 无法用普通 x86 QEMU 直接启动，必须用 qemu-system-aarch64（见文末草稿）。
#
# 用法：
#   bash make-qcow2.sh                       # 用默认 rootfs.tar 出 8G qcow2 到 build-out/images
#   bash make-qcow2.sh --rootfs /path/rootfs.tar --size 16G
#   bash make-qcow2.sh --dry-run             # 只打印将要执行的命令，不真正构建
#   bash make-qcow2.sh --help
#
# 环境变量：AIS_QCW2_* 可覆盖各参数（脚本内 --* 优先级更高）。
set -euo pipefail

here="$(cd "$(dirname "$0")" && pwd)"

# ---- 默认参数（可用环境变量覆盖） ----
ROOTFS="${AIS_QCW2_ROOTFS:-$here/build-out/rootfs/rootfs.tar}"
OUT_DIR="${AIS_QCW2_OUT:-$here/build-out/images}"
SIZE="${AIS_QCW2_SIZE:-8G}"
ARCH="${AIS_QCW2_ARCH:-arm64}"
IMG_NAME="${AIS_QCW2_NAME:-agent-os}"
GRUB_TARGET=arm64-efi    # grub-install --target 值（arm64->arm64-efi / amd64->x86_64-efi）
GRUB_PKG=grub-efi-arm64  # 对应 apt 包名（注意与 --target 不同：包是 grub-efi-<arch>）
IMAGE="agent-os/live-build:24.04"
DRY_RUN=0

usage() {
  sed -n '2,16p' "$0" | sed 's/^# \{0,1\}//'
}

# ---- 参数解析：--* 优先于环境变量 ----
while [[ $# -gt 0 ]]; do
  case "$1" in
    --rootfs) ROOTFS="${2:?缺少 --rootfs 值}"; shift 2 ;;
    --out)    OUT_DIR="${2:?缺少 --out 值}"; shift 2 ;;
    --size)   SIZE="${2:?缺少 --size 值}"; shift 2 ;;
    --arch)   ARCH="${2:?缺少 --arch 值}"; shift 2 ;;
    --name)   IMG_NAME="${2:?缺少 --name 值}"; shift 2 ;;
    --image)  IMAGE="${2:?缺少 --image 值}"; shift 2 ;;
    --dry-run) DRY_RUN=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) echo "未知参数: $1（用 --help 查看）" >&2; exit 2 ;;
  esac
done

# ---- 校验 ----
[[ -f "$ROOTFS" ]] || { echo "[ais-qcow2] rootfs.tar 不存在: $ROOTFS" >&2; exit 3; }
case "$ARCH" in
  arm64|aarch64) GRUB_TARGET=arm64-efi;  GRUB_PKG=grub-efi-arm64 ;;
  amd64|x86_64)  GRUB_TARGET=x86_64-efi; GRUB_PKG=grub-efi-amd64 ;;
  *) echo "[ais-qcow2] 不支持的架构: $ARCH" >&2; exit 3 ;;
esac

RAW="$OUT_DIR/$IMG_NAME.raw"
QCW2="$OUT_DIR/$IMG_NAME.qcow2"
# rootfs 所在目录（挂载进容器，供容器内 cp 到 overlayfs 目录再解包，规避 VirtioFS 直接 tar 失败）
ROOTFS_DIR="$(cd "$(dirname "$ROOTFS")" && pwd)"
ROOTFS_BASE="$(basename "$ROOTFS")"

say() { echo "[ais-qcow2] $*"; }
run() { say "RUN> $*"; [[ "$DRY_RUN" -eq 1 ]] || "$@"; }

say "rootfs=$ROOTFS  out=$OUT_DIR  size=$SIZE  arch=$ARCH  grub=$GRUB_TARGET  image=$IMAGE  dry-run=$DRY_RUN"
[[ "$DRY_RUN" -eq 1 ]] || mkdir -p "$OUT_DIR"

# ---- 全部在单个 --privileged 容器内完成（宿主侧无需 qemu-img 等工具） ----
#   流程：qemu-img create RAW -> losetup --offset 双分区挂载 -> 解包 rootfs
#        -> chroot apt 装内核/firmware/grub -> grub-install -> qemu-img convert。
#
#   关键边界（见 DEVMODEL.md「分区节点刷新边界」）：
#   colima VM 的 loop 内核模块 max_part=0，`losetup -P`/`partx -a` 都不会生成
#   ${loop}pN 分区节点（容器内 modprobe loop max_part=N 会因模块内置而失败）。
#   故改用 `losetup --offset <start_sector*512>` 分别挂 p1(EFI)/p2(root) 两个分区，
#   完全绕开分区节点，稳定可靠。sgdisk 读 offset 用 `sgdisk -i N`。
run docker run --rm --privileged \
  -v "$OUT_DIR:/out" \
  -v "$ROOTFS_DIR:/rootfs-src:ro" \
  --entrypoint "" \
  "$IMAGE" bash -c "
    set -euo pipefail
    raw=/out/$IMG_NAME.raw
    qcw2=/out/$IMG_NAME.qcow2
    l1=''; l2=''
    # 逆序卸载 + 分离 loop，失败也不挡退出码；正常路径的最后一步也会触发此 trap
    trap '
      umount /mnt/boot/efi 2>/dev/null || true
      umount /mnt/dev /mnt/proc /mnt/sys 2>/dev/null || true
      umount /mnt 2>/dev/null || true
      [ -z \"\$l1\" ] || losetup -d \"\$l1\" 2>/dev/null || true
      [ -z \"\$l2\" ] || losetup -d \"\$l2\" 2>/dev/null || true
    ' EXIT

    # 1) 生成空白 RAW 盘（8G，sparse）
    echo '== qemu-img create =='
    qemu-img create -f raw \"\$raw\" '$SIZE'

    # 2) rootfs.tar 拷进容器 overlayfs（规避 VirtioFS 直接解包失败）
    echo '== stage rootfs.tar =='
    cp /rootfs-src/$ROOTFS_BASE /tmp/rootfs.tar

    # 3) GPT 分区 + 读取各分区起始/结束扇区
    echo '== partition =='
    sgdisk --zap-all \"\$raw\"
    sgdisk -n 1:0:+256M -t 1:ef00 -n 2:0:0 -t 2:8300 \"\$raw\"
    # --zap-all 在部分场景会留坏的备份 GPT 头（backup header ERROR）；-e 把备份表移到盘尾重建
    sgdisk -e \"\$raw\" || true
    sec1=\$(sgdisk -i 1 \"\$raw\" | awk '/First sector/{print \$3}' | tr -d '[:space:]')
    sec2=\$(sgdisk -i 2 \"\$raw\" | awk '/First sector/{print \$3}' | tr -d '[:space:]')
    last1=\$(sgdisk -i 1 \"\$raw\" | awk '/Last sector/{print \$3}' | tr -d '[:space:]')
    last2=\$(sgdisk -i 2 \"\$raw\" | awk '/Last sector/{print \$3}' | tr -d '[:space:]')
    off1=\$((sec1*512)); off2=\$((sec2*512))
    sz1=\$(( (last1-sec1+1)*512 )); sz2=\$(( (last2-sec2+1)*512 ))
    echo \"p1 sectors=\$sec1..\$last1 (offset \$off1 size \$sz1)  p2 sectors=\$sec2..\$last2 (offset \$off2 size \$sz2)\"

    # 4) losetup --offset --sizelimit 挂两个分区（绕开 max_part=0 无分区节点问题）。
    #    关键：--sizelimit 必须精确等于分区大小（按 GPT 的 end-start+1 算），
    #    否则 loop 设备延伸到盘尾（含备份 GPT 表占用的尾部扇区），mkfs 会把 ext4
    #    文件系统建到超出分区边界，产生「block count exceeds size of device」、
    #    根分区无法挂载（v2/v6 出盘均已踩此坑）。
    l1=\$(losetup -f --show -o \$off1 --sizelimit \$sz1 \"\$raw\")
    l2=\$(losetup -f --show -o \$off2 --sizelimit \$sz2 \"\$raw\")
    mkfs.vfat -F32 \"\$l1\"
    mkfs.ext4 -F \"\$l2\"

    # 5) 根分区挂到 /mnt，解包 rootfs
    mkdir -p /mnt
    mount \"\$l2\" /mnt
    tar -C /mnt -xf /tmp/rootfs.tar

    # 挂载 proc/sys/dev 供 chroot 内的 apt/dpkg/grub 使用
    mount --bind /proc /mnt/proc
    mount --bind /sys  /mnt/sys
    mount --bind /dev  /mnt/dev

    # 写 Ubuntu 源（同 bootstrap，走 ubuntu-ports 以覆盖 arm64）
    printf '%s\n' \
      'deb http://mirrors.aliyun.com/ubuntu-ports/ noble main restricted universe multiverse' \
      'deb http://mirrors.aliyun.com/ubuntu-ports/ noble-updates main restricted universe multiverse' \
      > /mnt/etc/apt/sources.list

    # 6) apt 装内核 + 固件（会顺带生成 initramfs）。
    #    关键：`linux-image-generic` 元包 Depends `linux-firmware`（~900MB 无线/GPU 固件，
    #    对 arm64 QEMU virt 机器完全无用、拖慢出盘），故不装元包，改装具体内核包
    #    `linux-image-6.8.0-163-generic`（noble-updates 当前版本；其 Depends 仅
    #    kmod/linux-base/linux-modules-6.8.0-163-generic，不含 linux-firmware）
    #    + 显式 initramfs-tools（生成 initrd 必需）。
    #    真机部署需无线/GPU 固件时，再按需补装 linux-firmware。
    echo '== apt install kernel/grub =='
    chroot /mnt /usr/bin/env bash -c '
      set -euo pipefail
      export DEBIAN_FRONTEND=noninteractive
      apt-get update -o Acquire::Retries=3
      apt-get install -y --no-install-recommends linux-image-6.8.0-163-generic initramfs-tools $GRUB_PKG efibootmgr
    '

    # 7) 挂 EFI 分区并安装引导器。
    #    --boot-directory=/boot 关键：让 grub-efi core 的 \$prefix 指向根分区 /boot/grub，
    #    否则 core 用 chroot 安装态路径，启动时按错 prefix 找 /boot/grub/grub.cfg，
    #    找不到即 fallback 到 live 介质探测（/.disk/info），跌进 grub rescue。
    #    --modules 关键：grub-efi-arm64 发行包无 virtio 模块，且默认 core 不预载磁盘
    #    控制器驱动。QEMU -M virt 的 virtio-blk 磁盘 GRUB 读不到（无 virtio 模块），
    #    故发布形态改用 virtio-scsi 磁盘，并预载 scsi + 分区/文件系统/定位模块进 core，
    #    使 GRUB 能独立读盘、search.fs_uuid 定位根分区（不再依赖 -kernel 直导）。
    mkdir -p /mnt/boot/efi
    mount \"\$l1\" /mnt/boot/efi
    chroot /mnt /usr/bin/env grub-install --target=$GRUB_TARGET --boot-directory=/boot --efi-directory=/boot/efi --bootloader-id=agent-os --no-nvram --removable --modules="scsi part_gpt part_msdos ext2 fat search search_fs_uuid search_label normal configfile linux"

    # 手写 grub.cfg（不调用 update-grub）：update-grub 里的 grub-probe 会把
    # losetup 的 backing file 路径（/out/*.raw）当 root 设备，chroot 内无法 canonicalize
    # 而报「failed to get canonical path」，导致 grub.cfg 缺失。这里按 grub-install 生成
    # 到 ESP 的 stub（/EFI/BOOT/grub.cfg 里的 search.fs_uuid）直接写 root 侧 grub.cfg。
    root_uuid=\$(blkid -s UUID -o value \"\$l2\")
    kernel=\$(ls /mnt/boot/vmlinuz-* 2>/dev/null | head -1 | xargs basename)
    initrd=\$(ls /mnt/boot/initrd.img-* 2>/dev/null | head -1 | xargs basename)
    # 注意：不要硬编码 set root=(hd0,gpt2)——arm64 UEFI + virtio 下 GRUB 看到的设备名
    # 未必是 (hd0,gpt2)，硬编码会导致 root 指错、/boot 找不到、跌进 grub rescue。
    # 只依赖 search --fs-uuid（按根分区 UUID 唯一定位），UUID 是唯一可靠的定位依据。
    cat > /mnt/boot/grub/grub.cfg <<GRUBCFG
set default=0
set timeout=5
search --no-floppy --fs-uuid --set=root \$root_uuid
menuentry 'Agent OS (Ubuntu noble, $ARCH)' {
    linux /boot/\$kernel root=UUID=\$root_uuid rw console=ttyAMA0 console=tty1
    initrd /boot/\$initrd
}
submenu 'Advanced options for Agent OS' {
    menuentry 'Agent OS (recovery mode)' {
        linux /boot/\$kernel root=UUID=\$root_uuid ro single console=ttyAMA0
        initrd /boot/\$initrd
    }
}
GRUBCFG
    echo \"grub.cfg 已写入（kernel=\$kernel initrd=\$initrd root_uuid=\$root_uuid）\"

    # 手写 ESP stub grub.cfg（/EFI/BOOT/grub.cfg）：grub-install --removable 生成的
    # BOOTAA64.EFI（grub core）启动后首查此处；--boot-directory=/boot 会让 grub-install
    # 不把 stub 写到 ESP，故须手动补写。stub 只做两件事：按 UUID 定位 root、configfile
    # 指向根分区 /boot/grub/grub.cfg。缺失会导致 core 找不到入口 → rescue。
    # \$root_uuid 展开；\$root/\$prefix 是 GRUB 运行期变量须原样落盘（\\\\\$ 转义）。
    cat > /mnt/boot/efi/EFI/BOOT/grub.cfg <<GRUBSTUB
search.fs_uuid \$root_uuid root
set prefix=(\\\$root)'/boot/grub'
configfile \\\$prefix/grub.cfg
GRUBSTUB
    echo \"ESP stub grub.cfg 已写入\"

    # 卸载（逆序；trap 兜底）
    umount /mnt/boot/efi || true
    umount /mnt/dev /mnt/proc /mnt/sys || true
    umount /mnt
    losetup -d \"\$l1\"; l1=''
    losetup -d \"\$l2\"; l2=''

    # 8) 转 qcow2（稀疏 + 压缩，更适合云迁移）
    echo '== qemu-img convert =='
    qemu-img convert -f raw -O qcow2 -c \"\$raw\" \"\$qcw2\"
    rm -f \"\$raw\"
    echo '== 产物信息 =='
    qemu-img info \"\$qcw2\"
  "

# ---- 收尾提示 ----
cat <<EOF

[ais-qcow2] 已生成: $QCW2
[ais-qcow2] ⚠ arm64 qcow2 必须用 qemu-system-aarch64 启动（x86 QEMU 无法引导 aarch64 内核）：

    qemu-system-aarch64 \\
      -M virt -cpu cortex-a72 -m 4096 -smp 4 \\
      -drive if=pflash,format=raw,readonly=on,file=/usr/share/AAVMF/AAVMF_CODE.fd \\
      -drive if=pflash,format=raw,file=\$(pwd)/AAVMF_VARS.fd \\
      -drive if=virtio,format=qcow2,file=$QCW2 \\
      -device virtio-net-pci,netdev=n0 -netdev user,id=n0,hostfwd=tcp::2222-:22 \\
      -nographic

  （AAVMF 固件路径按发行版而异；amd64 可用 -M q35 -bios /usr/share/OVMF/OVMF_CODE.fd）
EOF

[[ "$DRY_RUN" -eq 1 ]] && say "（--dry-run：以上命令均未执行，仅打印）"
exit 0
