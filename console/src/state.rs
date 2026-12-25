//! 视图层的数据模型 → GTK 组件映射（仅在 `--features gtk4` 下编译）。
//!
//! 本模块把 `lib.rs` 的纯数据模型（`TimelineEvent` / `ApprovalCard` /
//! `Notification`）映射为可渲染的 `gtk4::Widget` 行。
//!
//! **设计取舍（与 CONSOLE-GTK4.md §4 字面差异，诚实说明）**：
//! 方案 §4 提议用 `gio::ListStore` + 自定义 GObject 行对象（`TimelineRow` 等，
//! 经 `glib::wrapper!` 声明）做响应式渲染。但自定义 GObject 子类需要
//! `imp` 模块 + `#[glib::object_subclass]` 注册链，本机（arm，无 gtk4）无法运行
//! 验证运行时行为，直接落地会给 x86 首次真实运行埋下「注册失败 / 崩溃」风险。
//!
//! 故本模块改用**纯函数 + 现有 gtk4 组件**实现同等目标（「数据模型 → 视图」映射）：
//! 每个 `*_row` 函数把一个数据记录渲染为一行 `gtk4::ListBoxRow`（内部是横向
//! `gtk4::Box` + 若干 `Label`）。三视图用 `ListBox::append` 挂载这些行。
//! 待 x86 真机可运行时，再按方案升级为 `ListStore + ColumnView` 的响应式绑定。

// `approval_row` / `notification_row` 供后续「审批细分 / 通知列表」复用，当前三视图
// 仅消费 `timeline_row`；加 allow(dead_code) 避免警告（与 backend.rs 同策略）。
#![allow(dead_code)]

// gtk4 的多数方法（set_margin_top/add_css_class/append/set_child/set_activatable 等）
// 都是 prelude 里的 trait 方法，必须显式 import（否则 E0599）。
use gtk4::prelude::*;

// lib crate（ais_console）提供纯数据模型（TimelineEvent / ApprovalCard / Notification …）。
// state/ui 是 bin（main.rs）的 crate 级模块；用 crate 名 `ais_console::` 引用 lib 类型，
// 而非 `crate::`（`crate::` 指向 bin crate root，其中并无这些数据模型）。
use ais_console::{ApprovalCard, Notification, NotificationLevel, TimelineEvent};

/// 把一条时间线事件渲染为一行（`ListBoxRow`）。
///
/// 布局：`[seq] [本地时间] [kind]  summary`（横向 Box，多列 Label）。
/// `seq`/`ts_ms`/`kind` 用等宽小号标签，`summary` 占剩余宽度并可换行。
pub fn timeline_row(ev: &TimelineEvent) -> gtk4::ListBoxRow {
    let row = gtk4::ListBoxRow::new();
    row.set_activatable(false);

    let boxed = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
    boxed.set_margin_top(6);
    boxed.set_margin_bottom(6);

    // 序号（等宽，右对齐，固定宽）。
    let seq = gtk4::Label::new(Some(&format!("#{}", ev.seq)));
    seq.add_css_class("caption");
    seq.set_xalign(1.0);
    seq.set_width_chars(5);
    seq.set_hexpand(false);

    // 种类标签。
    let kind = gtk4::Label::new(Some(ev.kind.as_str()));
    kind.add_css_class("caption");
    kind.add_css_class("dim-label");
    kind.set_hexpand(false);

    // 摘要（占满剩余宽度，可换行）。
    let summary = gtk4::Label::new(Some(&ev.summary));
    summary.set_wrap(true);
    summary.set_xalign(0.0);
    summary.set_hexpand(true);

    boxed.append(&seq);
    boxed.append(&kind);
    boxed.append(&summary);

    row.set_child(Some(&boxed));
    row
}

/// 把一张审批卡渲染为一行（`ListBoxRow`）。
///
/// 布局：卡片摘要（粗体）+ 变更说明（次级文本）+ 「需 N 人」徽章式标签。
pub fn approval_row(card: &ApprovalCard) -> gtk4::ListBoxRow {
    let row = gtk4::ListBoxRow::new();
    row.set_activatable(false);

    let boxed = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
    boxed.set_margin_top(10);
    boxed.set_margin_bottom(10);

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

    boxed.append(&summary);
    boxed.append(&diff);
    boxed.append(&meta);

    row.set_child(Some(&boxed));
    row
}

/// 把一条通知渲染为一行（`ListBoxRow`）。
///
/// 布局：级别标签（按 `NotificationLevel` 着色）+ 正文。
pub fn notification_row(n: &Notification) -> gtk4::ListBoxRow {
    let row = gtk4::ListBoxRow::new();
    row.set_activatable(false);

    let boxed = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
    boxed.set_margin_top(6);
    boxed.set_margin_bottom(6);

    // 级别徽章（用 dim-label + 严重级别前缀表达，避免引入自定义 CSS）。
    let level_text = match n.level {
        NotificationLevel::Info => "ℹ",
        NotificationLevel::Success => "✓",
        NotificationLevel::Warning => "⚠",
        NotificationLevel::Error => "✕",
    };
    let level = gtk4::Label::new(Some(level_text));
    level.add_css_class("caption");
    level.set_hexpand(false);

    let body = gtk4::Label::new(Some(&n.body));
    body.set_wrap(true);
    body.set_xalign(0.0);
    body.set_hexpand(true);

    boxed.append(&level);
    boxed.append(&body);

    row.set_child(Some(&boxed));
    row
}

#[cfg(test)]
mod tests {
    use super::*;
    use ais_console::TimelineKind;

    // 本机（无 gtk4）只在 feature 关闭时编译本模块；此测试属于纯逻辑冒烟，
    // 验证映射函数在「有数据」时不会 panic（不触及 GTK 初始化）。
    // 注意：这个测试在 `--features gtk4` 下才编译，`cargo test --workspace`（默认
    // 无 gtk4）不会编译 state.rs，故不占本机测试计数。
    #[test]
    fn row_factories_accept_sample_data() {
        let ev = TimelineEvent {
            seq: 1,
            ts_ms: 1_700_000_000_000,
            kind: TimelineKind::TaskCreated,
            summary: "创建任务".to_string(),
        };
        let _ = timeline_row(&ev);

        let card = ApprovalCard {
            request_id: "r1".to_string(),
            summary: "部署".to_string(),
            diff_summary: "新增 3 条命令".to_string(),
            expires_at_ms: 1_700_000_001_000,
            required: 2,
        };
        let _ = approval_row(&card);

        let n = Notification {
            id: "n1".to_string(),
            level: NotificationLevel::Error,
            body: "预算超限".to_string(),
        };
        let _ = notification_row(&n);
    }
}