//! 时间线视图（Timeline）：审计事件列表。
//!
//! 按 CONSOLE-GTK4.md §4：`TimelineEvent` 全文按 `seq` 升序渲染（只追加），
//! 顶部最新。真实数据源为 `Backend::list_events` 增量（本次静态渲染演示数据）。
//!
//! 仅在 `--features gtk4` 下编译。

use gtk4::prelude::*;
use ais_console::ConsoleState;
// `state` 是 crate 级模块（main.rs 声明）；本文件在 `ui::timeline`，
// `super::super::state` 即 `crate::state`。
use super::super::state;

/// 构建时间线视图：可滚动的审计事件列表。
pub fn build(state: &ConsoleState) -> gtk4::Widget {
    let list = gtk4::ListBox::new();
    list.set_selection_mode(gtk4::SelectionMode::None);
    list.add_css_class("boxed-list");

    // 时间线按追加顺序；「顶部最新」→ 反转渲染（最新在上）。
    let events: Vec<&ais_console::TimelineEvent> = state.timeline().iter().rev().collect();
    for ev in events {
        list.append(&state::timeline_row(ev));
    }

    let scroll = gtk4::ScrolledWindow::new();
    scroll.set_child(Some(&list));
    scroll.set_vexpand(true);
    scroll.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);

    scroll.upcast()
}