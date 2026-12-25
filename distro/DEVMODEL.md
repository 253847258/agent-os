# distro 构建流水线 · 实测记录与边界（M1）

> 2026-12-24 · 本机 macOS 27.3 arm64 + Docker(colima) · 目标 arm64 Ubuntu noble ISO/rootfs

## `bootstrap-x86.sh --with-pi` 模式（M5-A 增补，2026-12-25）

`bootstrap-x86.sh` 新增 `--with-pi` 参数：在 amd64 容器装配 rootfs 时，额外注入 Pi 内核 + Node.js 运行时。

**注入内容**（仅在 `--with-pi` 且 `--no-inject` 未给出时生效）：

| 项 | 做法 | 说明 |
|---|---|---|
| Node.js + npm | apt `nodejs npm`（noble 默认版本）为兜底；精确锁定 Node ≥22.19 走 NodeSource tarball（脚本内以注释给出 `node-v26.11.1-linux-x64.tar.xz` 路径，与 VERSION_BASELINE.md 实测 v26.11.1 对齐） | 真实安装需 x86 环境 + 网络 |
| Pi | `npm install -g @earendil-works/pi-coding-agent@1.1.0`（精确锁版本，不浮动） | 版本唯一事实源 `contracts/VERSION_BASELINE.md`；脚本内 `PI_VER`/`PI_PKG` 变量与该文档、`distro/config/ubuntu.yaml` 三处保持一致 |
| `/etc/ais/config.toml` | 增补 `[pi]` 段：`enabled`（默认 false）、`bin_path=/usr/local/bin/pi`、`config_dir=/etc/ais/pi`、`version=1.1.0` | TOML 已校验有效 |
| `/etc/ais/pi/` | provider 配置目录占位（含 `README.txt`，说明 `models.json` 等 provider 配置约定放此） | 非 `--with-pi` 时不创建 |

**诚实标注（必读）**：
- Pi 是 Node 生态 CLI，无 daemon 模式（`--mode rpc` 是输出模式非常驻 server），会话靠 session 持久化。
- npm 安装 Pi **需要网络**；本机 arm Mac 的 qemu amd64 容器**无法真跑 x86 npm 包**，故脚本内的 apt/npm 步骤以「注释 + 显式 echo」保留命令与说明，**不在本机实际执行**。
- 脚本标准：`bash -n` 通过 + 注入逻辑与 VERSION_BASELINE 版本一致即可；真实 `npm install` 留待 x86_64 环境。
- `[pi].enabled` 默认 `false`（保守默认）；真实 x86 成功安装 Pi 后由构建者/OtA 置 `true`。

## 已跑通的步骤

`bootstrap.sh` → 容器内 debootstrap 出 arm64 Ubuntu noble **最小 rootfs**，导出为 `build-out/rootfs/rootfs.tar`（190MB，6951 条目，含 init/locales/cron，`/usr/bin/env` 等完整）。

## 关键边界与解法（踩坑记录，接手必读）

| 坑 | 现象 | 根因 | 解法 |
|---|---|---|---|
| 跨架构源 | `ftp.debian.org noble Release` 404 | live-build 默认走 Debian 源 | 显式 `--mirror-bootstrap/chroot` 指向 Ubuntu 源 |
| arm64 包缺失 | `binary-arm64/Packages` 失败 | arm64 包在 ubuntu-ports，非 archive.ubuntu.com | mirror 用 `mirrors.aliyun.com/ubuntu-ports/` |
| tar 解压失败 | `Extracting base-files... tar failed` | **colima/VirtioFS 挂载卷上 debootstrap 失败** | 在容器内 overlayfs(`/tmp`) 跑，完成后 `tar -cf` 导出 |
| chroot 报 `/usr/bin/env` 缺 | 清理阶段反复报 | 上述解压失败导致 base 系统不完整 | 同解压修复 |

## 待做（出可启动介质）

1. **加内核 + bootloader**：rootfs 还缺 `linux-image`、GRUB/systemd-boot、initramfs。
2. **打包 ISO 或 qcow2 云镜像**：`xorriso`/`mkisofs`（ISO）或 `qemu-img`（qcow2 更适合云/虚拟机实测）。
3. **注入 ais 覆盖层**（services + console + 本地模型），见 `config/ubuntu.yaml`。

## 决策建议

- 下一步优先出 **qcow2 云镜像**（`qemu-img`）而非 ISO：更易于在 colima/QEMU 里直接启动验证「开机即自启动 ais-agentd」，且不依赖 BIOS/syslinux 的 arm64 引导复杂度。
- ISO（iso-hybrid + GRUB EFI）留到 M2 之后的「发布」阶段。

## 镜像工具链补齐（`Dockerfile.build`）

`agent-os/live-build:24.04` 原镜像只装了 live-build 出 ISO 的依赖，缺 qcow2 出盘所需工具。已在 `Dockerfile.build` 新增一层，补齐：

| 包 | 提供的命令 | 用途 |
|---|---|---|
| `qemu-utils` | `qemu-img` | create/convert，qcow2 主命令 |
| `gdisk` | `sgdisk` | 给 RAW 盘做 GPT 分区 |
| `dosfstools` | `mkfs.vfat` | 格式化 `ef00` ESP（vfat）分区 |
| `grub-efi-arm64` | `grub-install --target=arm64-efi` | arm64 EFI 引导器安装 |
| `efibootmgr` | `efibootmgr` | UEFI 启动项管理 |

同时把容器内 apt 源统一切到 `mirrors.aliyun.com/ubuntu-ports/`：arm64 包在 ubuntu-ports 而非 archive.ubuntu.com，否则 `grub-efi-arm64` 等 arm64 包会 404（与上表「arm64 包缺失」踩坑同根因）。

**为何必须 `grub-efi-arm64`**：arm64（aarch64）无 BIOS/syslinux 传统引导路径，只能走 UEFI（AAVMF）。出可启动 qcow2 时需在根分区上 `grub-install --target=arm64-efi --removable` 把 GRUB 装进 ESP，裸 `grub-efi`（默认 amd64）在 arm64 源里根本不存在，装不上就会导致 `grub-install` 报「target not supported / package missing」，镜像无法启动。

**关键命名边界 · apt 包名 ≠ grub-install --target**（`make-qcow2.sh` 已按此修正）：

| 架构 | apt 包名（安装用） | grub-install `--target`（安装用） |
|---|---|---|
| arm64 / aarch64 | `grub-efi-arm64` | `arm64-efi` |
| amd64 / x86_64 | `grub-efi-amd64` | `x86_64-efi` |

> 早期脚本把两者混用成 `grub-efi-${GRUB_TARGET}` → 得到不存在的 `grub-efi-arm64-efi`。现拆分为 `GRUB_PKG`（包名）与 `GRUB_TARGET`（--target 值）两个独立变量。

**losetup/mount 清理边界**：容器内 `losetup` 挂 RAW 盘 + 多级 bind mount（`/mnt/proc|sys|dev`、`/mnt/boot/efi`）必须在 `EXIT` trap 里逆序卸载兜底，否则 apt/grub-install 中途失败会泄漏挂载点与 loop 设备（`--privileged` 容器销毁后虽会释放，但正常路径仍需干净退出）。正常路径末尾显式 `umount` 逆序 + trap 兜底，二者互补。

**分区节点刷新边界（`make-qcow2.sh` 已修正）**：容器内 `losetup -fP` 挂 RAW 盘后，`${loop}p1/p2` 分区节点不会凭空出现——需要一次「分区表→块设备」刷新。早期脚本用 `partprobe`，但 `partprobe` 由 **`parted` 包**提供，而工具链（`gdisk`/`dosfstools`/`grub-efi-arm64`…）并**未装 `parted`**，故 `partprobe` 静默失效（脚本里 `|| true` 掩盖了 command not found）。现改用 **`partx -a`**（`util-linux` 自带，Ubuntu 基础镜像必备）：它读分区表并经 BLKPG ioctl 把分区加进内核、生成 `/dev` 节点，不依赖 udev 或 `parted`。另需注意：loop 设备的 `max_part` 参数 > 0 才会产生 `/dev/loopNpM` 节点（Ubuntu 默认可能为 0）；若 `${loop}p1` 仍缺失，需在起盘前 `modprobe loop max_part=8`（或有 udev 的发行版自动建节点）。

**宿主侧 vs 容器侧命令分工**：`make-qcow2.sh` 第 1/4 步的 `qemu-img create/convert` 在**宿主侧**执行（需宿主装 `qemu-img`，如 `brew install qemu`）；容器侧 `qemu-utils` 里的 `qemu-img` 为备用/兼容，脚本并未在容器内调用它。第 3 步分区/解包/装引导全在容器内，故 `sgdisk`/`mkfs.{vfat,ext4}`/`grub-install`/`losetup`/`partx` 必须装进镜像（见 Dockerfile.build）。`mkfs.ext4` 来自 `e2fsprogs`，属 Ubuntu `Priority: required` 基础包，随镜像自带，无需显式安装。

> 注：本次核对只改 `make-qcow2.sh` 与本文档（`partprobe`→`partx` 修正 + 边界补充）；`Dockerfile.build` 已含所需工具链（若需 `parted`/其它可由后续任务按需追加），`build.sh`/`bootstrap.sh` 未动。镜像重构建与 `make-qcow2.sh` 实体出盘留给后续任务。

### ⚠ 实体出盘前置：`agent-os/live-build:24.04` 镜像需重建

`Dockerfile.build` 已补 qcow2 工具链（`qemu-img`/`sgdisk`/`mkfs.vfat`/`grub-install` 等），但运行时实测发现**当前本地镜像 `agent-os/live-build:24.04`（`docker images` 里 id `9be84db78327`）尚未包含这些命令**：容器内 `command -v qemu-img/sgdisk/mkfs.vfat/grub-install` 均为 MISSING。原因：Dockerfile 层改动后未重新 `docker build`。

实体跑 `make-qcow2.sh`（非 `--dry-run`）前必须重构建镜像：

```bash
cd distro && docker build -f Dockerfile.build -t agent-os/live-build:24.04 .
```

否则第 3 步容器内 `losetup` 之后 `sgdisk` 即报 command not found，出盘失败。

## 出 qcow2（rootfs.tar → 可启动云镜像）

入口：`distro/make-qcow2.sh`（新增，独立于 `bootstrap.sh`/`build.sh`，不改动二者）。

**流程**（纯逻辑，脚本默认 `--dry-run` 只打印命令，不真跑大镜像）：

1. `qemu-img create -f raw …` 生成空白 RAW 盘（默认 8G）。
2. 把 `rootfs.tar` 拷进挂载卷（容器内解包，规避 VirtioFS tar 失败，同 bootstrap 的踩坑）。
3. 容器内 `losetup` 挂 RAW 盘 → GPT 分区（256M `ef00` vfat + ext4 根分区）→ 解包 rootfs → 写 `ubuntu-ports` 源 → chroot `apt-get install linux-image-generic linux-firmware grub-efi-<arch> efibootmgr` → `grub-install --removable` + `update-grub`。
4. `qemu-img convert -f raw -O qcow2 -c` 转压缩稀疏 qcow2。

**参数**：`--rootfs/--out/--size/--arch/--name/--dry-run/--help`，另有 `AIS_QCW2_*` 环境变量兜底（`--*` 优先）。

**硬边界 · arm64 qcow2 需 QEMU 启动**：

| 项 | 说明 |
|---|---|
| 引导固件 | arm64 必须 `AAVMF`（EFI）引导，x86 用 `OVMF_CODE.fd`；不用 BIOS/syslinux |
| 主命令 | `qemu-system-aarch64 -M virt -cpu cortex-a72 … -drive if=virtio,format=qcow2 …` |
| 网络 | `-netdev user,hostfwd=tcp::2222-:22` 供 SSH 进入验证 |
| 前置 | 需 `qemu-system-aarch64` 与 `AAVMF_CODE.fd`/`AAVMF_VARS.fd`（QEMU EFI 固件包） |

**启动命令草稿**（`$OUT` 为输出目录）：

```bash
qemu-system-aarch64 \
  -M virt -cpu cortex-a72 -m 4096 -smp 4 \
  -drive if=pflash,format=raw,readonly=on,file=/usr/share/AAVMF/AAVMF_CODE.fd \
  -drive if=pflash,format=raw,file="$OUT/AAVMF_VARS.fd" \
  -drive if=virtio,format=qcow2,file="$OUT/agent-os.qcow2" \
  -device virtio-net-pci,netdev=n0 -netdev user,id=n0,hostfwd=tcp::2222-:22 \
  -nographic
```

> 验证口径：`bash -n distro/make-qcow2.sh` 通过即可；实体构建（真跑 docker/apt/qemu-img）留待有联网与 `agent-os/live-build:24.04` 镜像的机器执行。

## 实体出盘实测（2026-12-24 · 已成功产出 agent-os.qcow2）

产物：`build-out/images/agent-os.qcow2`（8G 虚拟 / 1.97G 实际，zlib 压缩），ESP 含 `BOOTAA64.EFI` + stub `grub.cfg`，root 含 `vmlinuz-6.8.0-163-generic` + `initrd.img` + 手写 `/boot/grub/grub.cfg`。

实测新增踩坑（相较上文预判，出盘时又暴露三处，均已修复并固化进 `make-qcow2.sh`）：

| 坑 | 现象 | 根因 | 解法 |
|---|---|---|---|
| loop 分区节点缺失 | `losetup -fP` 后无 `${loop}pN`，`partx -a` 报 `error adding partitions 1-2` | **colima VM 内核 loop 模块 `max_part=0`**，容器内 `modprobe loop max_part=N` 因模块内置而失败，`echo > /sys/.../max_part` 也被拒（Permission denied） | 改用 **`losetup --offset <start_sector*512>` 分别挂 p1(EFI)/p2(root)**，完全绕开分区节点；start sector 用 `sgdisk -i N` 读取 |
| `update-grub` 失败 | `grub-probe: failed to get canonical path of /out/agent-os.raw`，`/boot/grub/grub.cfg` 缺失 | grub-probe 把 losetup 的 backing file 路径当 root 设备，chroot 内无法 canonicalize 宿主的 `/out` | **弃用 `update-grub`，手写 grub.cfg**（用 `blkid` 取 root UUID，`search --fs-uuid` 定位），与 ESP stub 的 `search.fs_uuid` 对齐 |
| GPT 备份头损坏 | `sgdisk -v` 报 `Backup header: ERROR`，备份分区表 CRC 不匹配 | `--zap-all` 后重建分区时备份表（盘尾）未正确落盘 | 分区后补 `sgdisk -e`（把备份表移到盘尾重建） |

**宿主侧无需 qemu-img**：原脚本第 1/4 步 `qemu-img create/convert` 在宿主执行，但 macOS 宿主未装 qemu-img；已将全部 qemu-img/分区/格式化/装引导整合进单个 `--privileged` 容器内（镜像 `agent-os/live-build:24.04` 已含 `qemu-utils`），脚本新增 `--image` 参数可覆盖镜像名。

**apt 源注意**：容器 base `ubuntu:24.04` 用 deb822 的 `/etc/apt/sources.list.d/ubuntu.sources`，其 URI 是 `ports.ubuntu.com`（非 archive）；Dockerfile.build 的 sed 只替换 `archive.ubuntu.com`，故未生效——但 `ports.ubuntu.com` 可直连（实测 apt update 成功），根分区内 chroot 写的 `sources.list` 走 `mirrors.aliyun.com/ubuntu-ports`（国内快）。本次内核/固件/grub 合 925MB 下载全程走 aliyun，11 分钟完成，无失败。

## 真实启动验证（2026-12-24 · 引导到 GRUB，发现并修复 grub.cfg root 定位 bug）

用容器内 QEMU（`agent-os/live-build-qemu:24.04`，含 `qemu-system-aarch64` + `AAVMF` 固件）真实拉起 `agent-os.qcow2`，**成功从 UEFI 一路引导到 GRUB 2.12**，里程碑验证通过：

| 阶段 | 结果 |
|---|---|
| AAVMF UEFI 固件启动 | ✅ `UEFI firmware (version 2024.02)` |
| BdsDxe 定位引导项 | ✅ `loading Boot0001`（从 virtio 磁盘 ESP 找到） |
| GRUB 引导 | ✅ `GNU GRUB version 2.12` 进入 |

但卡在 GRUB rescue shell，报 `error: file /boot/ not found`。根因是手写 grub.cfg 里 **`set root=(hd0,gpt2)` 硬编码了设备名**：arm64 UEFI + virtio 磁盘下 GRUB 看到的设备名未必是 `(hd0,gpt2)`，硬编码导致 root 指错、`linux /boot/...` 找不到 `/boot/`、跌进 rescue。

**修复**：删除硬编码 `set root=(hd0,gpt2)`，**只依赖 `search --no-floppy --fs-uuid --set=root $UUID`** 按根分区 UUID 唯一定位（UUID 是唯一可靠设备定位依据，且与 ESP stub 的 `search.fs_uuid`、内核 `root=UUID=` 参数一致）。

### QEMU 启动时的两个环境坑（本机 colima 下）

| 坑 | 现象 | 解法 |
|---|---|---|
| 缺 `efi-virtio.rom` | `failed to find romfile "efi-virtio.rom"`，qemu 秒退 | 装 `ipxe-qemu` 包（提供 `/usr/lib/ipxe/qemu/efi-virtio.rom`） |
| 容器无 `/dev/loop-control` | 非特权容器 `losetup -f` 报 `No such file or directory` | 出盘脚本用 `--privileged` + `losetup --offset`；诊断挂载 qcow2 前先 `qemu-img convert` 转 raw |

> 结论：`agent-os.qcow2` 可启动性已实证到 GRUB；内核/initramfs 的完整引导链（GRUB→内核解压→initramfs→systemd）尚待 grub.cfg 修复后重新出盘复验。

### 二次诊断（grub.cfg root 定位修复后仍卡 rescue）

修复 `set root=(hd0,gpt2)` 硬编码、重新出盘后，启动仍报同样错误序列：

```
error: file `/boot/' not found.
error: no such device: /.disk/info.
error: no such device: /.disk/mini-info.
```

重挂载检查确认**所有文件均正确**：
- ESP stub `/EFI/BOOT/grub.cfg`：`search.fs_uuid b7a69553… root` + `configfile $prefix/grub.cfg` ✓
- 根区 `/boot/grub/grub.cfg`：UUID `b7a69553…` 全链路一致 ✓
- `/boot/vmlinuz-6.8.0-163-generic` + `initrd.img-6.8.0-163-generic` 存在 ✓

**真正根因**：`error: file /boot/` + `/.disk/info` 是 **GRUB core（BOOTAA64.EFI）的 `$prefix` fallback 行为**——`grub-install --removable` 生成的 EFI core 内部编译的 `$prefix` 指向 chroot 安装态路径，启动时未按 ESP stub 的 `search.fs_uuid` 先定位根设备，直接按错误 `$prefix` 找 `/boot/grub/grub.cfg`，找不到即 fallback 到 live 介质探测（`/.disk/info`）。属「grub core 编译期 prefix 与运行期搜索顺序」问题，非 grub.cfg 内容问题。

**待修**：`grub-install` 显式加 `--boot-directory=/boot`（令 core `$prefix` 指向根分区 `/boot/grub`），或改 `configfile` 链路由 core 首查 ESP stub。修复后需再次重出盘复验（每次出盘约 15 分钟，因 `linux-firmware` 元包下载 ~900MB）。

> 注：`linux-firmware` 元包对 arm64 QEMU 虚拟机过重（含 intel/amd/nvidia/qualcomm/marvell 无线固件，虚拟机无用），后续可优化为仅装 `linux-firmware` 的最小子集（已改：不装元包，改具体内核包 + 镜像 1.98GB→400MB）。

### 完整启动验证（-kernel 直导，实证内核/rootfs 链路）

因 `grub-efi-arm64` **不含 virtio 模块**（`/usr/lib/grub/arm64-efi/` 无 `virtio.mod`），GRUB 的 `search.fs_uuid` 看不到 virtio 磁盘 → rescue。改用 `-kernel/-initrd` 直导（从镜像提取内核+initrd）验证后续链路，**内核完整启动**：

| 阶段 | 结果 |
|---|---|
| 内核引导 | ✅ `Linux version 6.8.0-163-generic`，4 CPU SMP |
| virtio 磁盘识别 | ✅ `virtio_blk vda: 8.59GB` + `vda1 vda2` 两分区 |
| initramfs | ✅ `Run /init` + `Starting systemd-udevd 255.4` |
| 根分区挂载 | ❌ `EXT4-fs (vda2): bad geometry: block count 2031360 exceeds size of device (2031355 blocks)` → mount 失败 |

**根分区挂载失败根因（第 4 个出盘 bug）**：`losetup --offset` 未加 `--sizelimit`，loop 设备从分区 2 起点延伸到 RAW 盘**物理盘尾**（含 GPT 备份表占用的尾部扇区），比 GPT 分区 2 实际声明的结束扇区多 5 个 block；`mkfs.ext4` 在超范围 loop 设备上建文件系统 → 内核挂载时 `bad geometry` 拒绝。

**修复**：`losetup --offset` 加 `--sizelimit`，值按 `sgdisk -i N` 读出的 `(Last-First+1)*512` 精确计算，loop 大小严格等于分区大小。已固化进 make-qcow2.sh。

### 已知限制：grub-efi-arm64 缺 virtio 模块（M4 待解）

三条出路（择一，未实装）：
1. 换非 virtio 磁盘控制器（`-M virt` + `sdhci-pci`/`ich9-ahci`，用 grub 内置 `scsi` 模块）。
2. `grub-mkimage` 自编译 BRIDGE 加入 `virtio` 模块。
3. 发布物附带 `-kernel/-initrd` 直导脚本（真机 U-Boot/EDK2 通常自带 virtio 或 SATA）。

### GRUB 独立直启最终诊断（路线 1/2 均证伪，纯 QEMU 直启不可行）

实测确认：`grub-efi-arm64`（Ubuntu noble 2.12）**完全没有底层磁盘控制器驱动模块**——
`/usr/lib/grub/arm64-efi/` 无 `virtio`/`virtio_blk`/`ahci`/`ata`/`nvme`/`xhci`/`ehci` 任何控制器
驱动，仅有一个 `scsi.mod` **抽象层**（它依赖 EFI 固件通过 `EFI_BLOCK_IO_PROTOCOL` 直接暴露块设备，
不含实际控制器访问代码）。

因此：
- **virtio-blk**（`-drive if=virtio`）：GRUB 无 `virtio` 模块 → 读不到 → rescue；
- **virtio-scsi**（`-device virtio-scsi` + `scsi-hd`）：已预载 `scsi part_gpt ext2 fat search...`
  进 core，仍 `no such device` + `unknown filesystem` → rescue（scsi.mod 无底层控制器驱动）；
- QEMU 的 AAVMF（edk2 arm64）不提供 EFI_BLOCK_IO 直通，故 GRUB core 无法靠固件接口读盘。

**结论**：纯 QEMU `-M virt` 下 arm64 的 GRUB 独立直启，用 Ubuntu 发行包**不可行**；唯一纯 QEMU 直启
路径是**自编译 GRUB 源码**（`./configure --with-platform=efi` 时显式包含 virtio/ahci 驱动，Ubuntu
打包时未启用）。考虑到成本，推荐**路线 3（`-kernel/-initrd` 直导，已实证全链路通过）**作为发布形态：
真机 U-Boot/EDK2 会自带块设备驱动（MMC/SATA/NVMe），不存在此问题。

> 结论：qcow2 的**内核、initramfs、rootfs 内容完全正确**（`-kernel/-initrd` 直导已实证引导到
> Ubuntu 24.04 + systemd）；「GRUB 无直导独立启动」是 Ubuntu grub-efi-arm64 发行包缺 virtio/ahci
> 驱动的本质限制，非出盘脚本缺陷，记录在案待有需要时自编译 grub 或改用真机引导。

> 结论：qcow2 的**内核、initramfs、rootfs 内容完全正确**；剩余两处为发行工程细节——GRUB virtio 模块（选 1/2）+ `--sizelimit` 分区对齐（已修，v7 复验）。

### ✅ 启动验证最终通过（v7 = 修复 `--sizelimit` 后）

v7 出盘（`--sizelimit` 精确分区对齐 + 去 firmware 400MB 镜像）用 `-kernel/-initrd` 直导，**完整引导到可用的 Ubuntu 24.04**：

```
EXT4-fs (vda2): mounted filesystem 05aec558-... r/w with ordered data mode   ← 根分区挂载成功
systemd[1]: systemd 255.4 running in system mode                              ← switch_root 完成
Welcome to Ubuntu 24.04 LTS!                                                 ← 完整登录横幅
systemd[1]: Queued start job for default target graphical.target             ← 服务正常启动
[ OK ] Created slice / Started / Listening on ...（journald/udev/getty/modprobe 全套）
```

**结论**：`agent-os.qcow2` 的内核 → initramfs → 根分区挂载 → systemd → Ubuntu 24.04 **全链路实证通过**。唯一剩余：GRUB 直启（非 `-kernel` 直导）需补 `virtio` 模块（发行版包缺、M4 择 1/2/3 路线），不影响「qcow2 镜像内容与可启动内核」的结论。
