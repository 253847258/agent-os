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

#[cfg(feature = "gtk4")]
fn main() -> glib::ExitCode {
    // `ApplicationExtManual::run(arguments)` 提供 run()（返回 gio::Application 的退出码）：
    // gtk4 0.9 里 run 不是内置方法，需 import 该 trait（E0599 根因）。
    use gtk4::gio::prelude::ApplicationExtManual;

    // AdwApplication：应用 id 反写域名；单实例（默认），配合 --activate 实现全局唤起聚焦。
    let app = gui::create_app();
    app.run()
}

// gtk4 关闭时给出明确占位提示（本机形态）。
#[cfg(not(feature = "gtk4"))]
fn main() {
    eprintln!(
        "[ais-console] GUI not compiled: gtk4 feature disabled on this host.\n\
         Build on an x86 Linux/GNOME host with: cargo build -p ais-console --features gtk4"
    );
}