// ais-console 工作台入口。
//
// 数据模型（TimelineEvent / ApprovalCard / Notification / ConsoleState 等）位于
// src/lib.rs，保持纯逻辑、不依赖 GTK。本文件只负责「组装 GUI 外层」。
//
// 编译形态由 feature `gtk4` 门控：
// - 默认（本机 arm Mac，无 gtk4）：编译仅打印占位提示，`cargo test --workspace` 全绿。
// - `--features gtk4`（x86 Linux/GNOME）：编译 GTK4 + libadwaita 桌面骨架。
//
// 未在本机编译（本机无 gtk4）；x86 环境 `cargo build -p ais-console --features gtk4`
// 后即可验证 GUI 骨架。

// ais-rpc 客户端轻封装（不依赖 gtk4，默认构建即编译并使用，见 backend.rs）。
mod backend;

// CLI 模式（M9-P4 终端能力：print/JSON/查询/BOT，不依赖 gtk4，全平台可用）。
mod cli;

// 五源审批聚合（M9-P5 审批中心数据层，纯逻辑不依赖 gtk4）。
pub mod aggregator;

// gtk4 开启时编译真正的 GUI 入口。
// `state`（数据模型→行渲染）与 `ui`（三视图）作为 crate 级模块声明于此，
// 使 `state.rs` / `ui/*.rs` 与 main.rs 同处 console/src/ 下（Rust 模块路径规则：
// 若声明在 gui.rs 内部，则会去 gui/ 子目录找文件）。
#[cfg(feature = "gtk4")]
mod state;
#[cfg(feature = "gtk4")]
mod ui;
#[cfg(feature = "gtk4")]
mod gui;

/// 入口：有命令行参数走 CLI 模式（print/JSON/查询/BOT），否则走 GUI/占位。
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if !args.is_empty() {
        let code = run_cli(&args);
        std::process::exit(code);
    }
    run_default();
}

/// CLI 模式：解析 → 执行 → 输出。
fn run_cli(args: &[String]) -> i32 {
    match cli::parse_args(args) {
        Ok(cmd) => {
            let backend = backend::Backend::new();
            match cli::run_command(&cmd, &backend) {
                Ok(out) => {
                    println!("{out}");
                    0
                }
                Err(e) => {
                    eprintln!("[ais-console] 错误：{e}");
                    1
                }
            }
        }
        Err(msg) => {
            // --help 的用法说明按 stdout，其余错误按 stderr。
            if args.first().map(|a| a == "-h" || a == "--help").unwrap_or(false) {
                println!("{msg}");
                0
            } else {
                eprintln!("[ais-console] {msg}");
                2
            }
        }
    }
}

/// 默认（无参数）：GUI 或占位提示。
#[cfg(feature = "gtk4")]
fn run_default() {
    // `ApplicationExtManual::run(arguments)` 提供 run()（返回 gio::Application 的退出码）：
    // gtk4 0.9 里 run 不是内置方法，需 import 该 trait（E0599 根因）。
    use gtk4::gio::prelude::ApplicationExtManual;

    // AdwApplication：应用 id 反写域名；单实例（默认），配合 --activate 实现全局唤起聚焦。
    let app = gui::create_app();
    let code = app.run();
    std::process::exit(code.value() as i32);
}

/// 默认（无参数）：GUI 或占位提示。
#[cfg(not(feature = "gtk4"))]
fn run_default() {
    eprintln!(
        "[ais-console] GUI not compiled: gtk4 feature disabled on this host.\n\
         Build on an x86 Linux/GNOME host with: cargo build -p ais-console --features gtk4\n\
         或使用 CLI 模式：ais-console -p <意图> / bots / skills / tasks / bot new <name>"
    );
}