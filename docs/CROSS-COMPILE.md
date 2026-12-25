# x86_64 交叉编译指南（arm Mac → x86_64 Linux）

> 位置：`skeleton/` · 目标：在 ARM Apple Silicon 上编译出 x86_64 Linux 服务二进制（M5 交付形态前置）。
> 状态：**已实测通过（2026-12-24）**，6 服务全量交叉编译成功。

## 背景

Agent OS 的交付形态（PC / Hyper-V / WSL / 服务器）全是 x86_64，而当前开发机是 arm Mac。
纯 Rust 服务能交叉编译，但 `ais-agentd` 依赖 `rusqlite(bundled)`（编译 SQLite C 源码），
需要 x86_64 C 交叉编译器。本指南给出完整、离线友好的解法。

## 工具链（三件套）

| 工具 | 版本 | 用途 | 安装 |
|---|---|---|---|
| Rust x86_64 target | — | Rust 标准库 | `RUSTUP_DIST_SERVER=https://rsproxy.cn rustup target add x86_64-unknown-linux-gnu` |
| zig | 0.17.1 | C/链接交叉编译器 | `brew install zig` |
| cargo-zigbuild | 0.25.1 | 一键 zig 交叉编译 | `cargo install cargo-zigbuild`（需配 cargo 镜像） |

## 网络镜像（关键踩坑）

本网络环境 `ghcr.io`（brewh）、`static.rust-lang.org`（rustup）、`crates.io`（cargo）
均不稳定/被限速。**必须换国内镜像**：

```bash
# rustup 镜像
export RUSTUP_DIST_SERVER=https://rsproxy.cn
export RUSTUP_UPDATE_ROOT=https://rsproxy.cn/rustup

# cargo 镜像（写入 ~/.cargo/config.toml）
[source.crates-io]
replace-with = 'rsproxy-sparse'
[source.rsproxy-sparse]
registry = "sparse+https://rsproxy.cn/index/"
```

## 交叉编译命令

```bash
cd skeleton
cargo zigbuild --workspace --target x86_64-unknown-linux-gnu
# 产物在 target/x86_64-unknown-linux-gnu/{debug,release}/ais-*
```

## 踩坑记录

1. **`linker = "zig"` 不行**：rustc 把 zig 当 gcc 传 `-m64`，裸 zig 不认。
   必须用 `cargo-zigbuild`（它内部正确处理 zig 的 cc/ar target 转换）。
2. **cc-rs 找不到 gcc**：`rusqlite(bundled)` 用 cc-rs 编译 SQLite，
   默认找 `x86_64-linux-gnu-gcc`。cargo-zigbuild 自动用 zig 替代，无需手动配 `CC_*`。
3. **不要手动加 `CC_x86_64_unknown_linux_gnu` + `-target`**：会和 cc-rs 自动加的
   `--target=x86_64-unknown-linux-gnu`（下划线）冲突（zig 要连字符格式）。
   交给 cargo-zigbuild 全权处理。

## 产物验证

```bash
file target/x86_64-unknown-linux-gnu/debug/ais-agentd
# 期望：ELF 64-bit LSB ..., x86-64, ... for GNU/Linux
```
