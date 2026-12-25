//! 审批视图（Approvals）：待审批卡 + 批准/驳回按钮。
//!
//! 按 CONSOLE-GTK4.md §4：`pending_approvals(now_ms)` 过滤过期卡；卡片含
//! 「批准/驳回」按钮 → `grantApproval`（本次静态渲染，按钮仅回显，未接后端）。
//! 审批判定权在宿主，工作台只录入展示。
//!
//! 仅在 `--features gtk4` 下编译。

use gtk4::prelude::*;
use ais_console::ConsoleState;

/// 构建审批视图：待审批卡列表（每卡附「批准/驳回」按钮）。
///
/// `state` 为可变引用；本次仅读 `pending_approvals`，不判定（判定权在宿主）。
pub fn build(state: &ConsoleState) -> gtk4::Widget {
    let root = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    root.set_margin_top(12);
    root.set_margin_start(12);
    root.set_margin_end(12);

    // 过期判定演示用固定时间戳，与 sample_data 对齐；真实用系统当前毫秒。
    let now_ms = 1_700_000_001_000u64;

    let list = gtk4::ListBox::new();
    list.set_selection_mode(gtk4::SelectionMode::None);
    list.add_css_class("boxed-list");

    for card in state.pending_approvals(now_ms) {
        list.append(&card_row(card));
    }

    let scroll = gtk4::ScrolledWindow::new();
    scroll.set_child(Some(&list));
    scroll.set_vexpand(true);
    scroll.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::Automatic);

    root.append(&scroll);
    root.upcast()
}

/// 渲染一张审批卡为一行：摘要 + 变更说明 + 元信息 + 「批准/驳回」按钮。
fn card_row(card: &ais_console::ApprovalCard) -> gtk4::ListBoxRow {
    let row = gtk4::ListBoxRow::new();
    row.set_activatable(false);

    let cell = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    cell.set_margin_top(10);
    cell.set_margin_bottom(10);

    // 摘要（主标题）。
    let summary = gtk4::Label::new(Some(&card.summary));
    summary.add_css_class("title-4");
    summary.set_xalign(0.0);
    summary.set_wrap(true);

    // 变更说明（次级文本）。
    let diff = gtk4::Label::new(Some(&card.diff_summary));
    diff.add_css_class("dim-label");
    diff.set_xalign(0.0);
    diff.set_wrap(true);

    // 「需 N 人」元信息。
    let meta = gtk4::Label::new(Some(&format!(
        "审批请求 {} · 需 {} 人",
        card.request_id, card.required
    )));
    meta.add_css_class("caption");
    meta.add_css_class("dim-label");
    meta.set_xalign(0.0);

    // 操作按钮（演示：仅回显，真实走 grantApproval + submit_approval）。
    let actions = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    actions.set_margin_top(4);
    let approve = gtk4::Button::with_label("批准");
    approve.add_css_class("suggested-action");
    let deny = gtk4::Button::with_label("驳回");
    deny.add_css_class("destructive-action");

    let req_id = card.request_id.clone();
    approve.connect_clicked(move |_| {
        eprintln!("[approvals] 批准（演示，未接后端）: {req_id}");
    });
    let req_id2 = card.request_id.clone();
    deny.connect_clicked(move |_| {
        eprintln!("[approvals] 驳回（演示，未接后端）: {req_id2}");
    });

    actions.append(&approve);
    actions.append(&deny);

    cell.append(&summary);
    cell.append(&diff);
    cell.append(&meta);
    cell.append(&actions);

    row.set_child(Some(&cell));
    row
}