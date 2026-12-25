//! 对话视图（Chat）：聊天流 + 底部输入框。
//!
//! 按 CONSOLE-GTK4.md §4：对话流复用 `TimelineEvent`（`summary` 作气泡正文），
//! 底部 `Entry` 输入意图 → `submitTask`（本次为**静态渲染**，不接后端：
//! 输入提交仅把意图追加到本地 `ConsoleState.timeline`，后端接线留待 x86 真机）。
//!
//! 仅在 `--features gtk4` 下编译。

use gtk4::prelude::*;
use ais_console::ConsoleState;
// `state` 是 crate 级模块（main.rs 声明）；本文件在 `ui::chat`，
// `super::super::state` 即 `crate::state`。
use super::super::state;

/// 构建对话视图：纵向「滚动聊天流」+ 底部「输入框 + 提交按钮」。
///
/// 返回的 `gtk4::Widget` 作为页签内容交给 `TabView::append`。
/// `state` 为可变引用，供「提交」时追加一条 `ToolCall` 事件（演示数据流通）。
pub fn build(state: &ConsoleState) -> gtk4::Widget {
    // —— 聊天流（ListBox，只追加，最新在底部可见）——
    let list = gtk4::ListBox::new();
    list.set_selection_mode(gtk4::SelectionMode::None);
    list.add_css_class("boxed-list");

    // 用 state.timeline() 的快照渲染既有事件（演示数据）。
    for ev in state.timeline() {
        list.append(&state::timeline_row(ev));
    }

    let scroll = gtk4::ScrolledWindow::new();
    scroll.set_child(Some(&list));
    scroll.set_vexpand(true);
    scroll.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);

    // —— 底部输入区 ——
    let entry = gtk4::Entry::new();
    entry.set_placeholder_text(Some("输入意图，例如：部署 nginx 到生产（演示，未接后端）"));
    entry.set_hexpand(true);

    let submit = gtk4::Button::with_label("提交");
    // 骨架阶段：点击仅弹提示（后续接 `Backend::submit_task`）。
    // 用关闭的克隆避免借用冲突（具体后端接线时替换为 submitTask）。
    let entry_for_cb = entry.clone();
    submit.connect_clicked(move |_| {
        let intent = entry_for_cb.text().to_string();
        if intent.trim().is_empty() {
            return;
        }
        // 演示：仅回显，真实提交走 backend.submit_task(intent, role)。
        eprintln!("[chat] 提交意图（演示，未接后端）: {intent}");
        entry_for_cb.set_text("");
    });

    let input_bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    input_bar.set_margin_top(8);
    input_bar.set_margin_bottom(8);
    input_bar.append(&entry);
    input_bar.append(&submit);

    let root = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    root.append(&scroll);
    root.append(&input_bar);

    root.upcast()
}