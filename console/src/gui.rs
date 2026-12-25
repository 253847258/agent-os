//! GTK4 + libadwaita 桌面骨架（仅在 `--features gtk4` 下编译）。
//!
//! 结构对应 docs/CONSOLE-GTK4.md §4/§6：
//!   AdwApplication → AdwApplicationWindow → HeaderBar + AdwTabView（三个页签占位）。
//! 本文件只表达「窗口 + 顶栏 + 三视图页签」的骨架；对话 / 时间线 / 审批页的真实
//! 实现（backend.rs 接 ais-rpc、state.rs 映射 lib 数据模型）留待 x86 环境照方案落地。
//!
//! 本机无 gtk4，未编译；仅作可读骨架。

use gtk4::prelude::*;
use gtk4::{gio, glib};

/// 应用 id（反写域名，与 .desktop / D-Bus 激活一致）。
const APP_ID: &str = "ai.agentos.console";

/// 构建并返回 `AdwApplication`。
///
/// - 注册 `activate`：首次激活建窗口，再次激活（如全局唤起 `--activate`）聚焦现有窗口。
/// - 注册 app action `activate`，供 GNOME 全局快捷键经 D-Bus 触发（见方案 §5）。
pub fn create_app() -> libadwaita::Application {
    let app = libadwaita::Application::builder()
        .application_id(APP_ID)
        .flags(gio::ApplicationFlags::empty())
        .build();

    app.connect_activate(|app| {
        // 已运行且有窗口 → 聚焦到前台；否则新建主窗口。
        if let Some(win) = app.active_window() {
            win.present();
        } else {
            build_main_window(app);
        }
    });

    // 全局唤起入口：`ais-console --activate` 或 GNOME 快捷键触发 activate 动作。
    let activate = gio::SimpleAction::new("activate", None);
    activate.connect_activate(glib::clone!(
        #[weak(rename_to = app_weak)]
        app,
        move |_, _| {
            if let Some(win) = app_weak.active_window() {
                win.present();
            } else {
                build_main_window(&app_weak);
            }
        }
    ));
    app.add_action(&activate);

    app
}

/// 组装主窗口：`AdwApplicationWindow` + 顶栏 + 三视图页签。
fn build_main_window(app: &libadwaita::Application) {
    let window = libadwaita::ApplicationWindow::builder()
        .application(app)
        .title("AIS Console")
        .default_width(960)
        .default_height(640)
        .build();

    // 顶栏（HeaderBar）：标题 + 关闭；后续可加「设置 / 帮助」按钮。
    let header = libadwaita::HeaderBar::builder()
        .title_widget(&gtk4::Label::new(Some("AIS Console")))
        .build();
    window.set_titlebar(Some(&header));

    // 三视图页签容器（AdwTabView + AdwTabBar）。
    let tabs = libadwaita::TabView::new();
    let tab_bar = libadwaita::TabBar::builder().view(&tabs).autohide(false).build();

    // 页签 1：对话。
    let chat = placeholder_page("对话", "对话工作台（chat）——输入命令 → submitTask");
    // 页签 2：时间线。
    let timeline = placeholder_page("时间线", "任务时间线（timeline）——listEvents 增量");
    // 页签 3：审批。
    let approvals = placeholder_page("审批", "审批卡（approvals）——grantApproval");

    for page in [chat, timeline, approvals] {
        tabs.append(&page);
    }

    // 垂直布局：TabBar（顶栏下方）+ 页签正文 + 提示 Overlay。
    let content = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    content.append(&tab_bar);
    content.append(&tabs);
    let toast_overlay = libadwaita::ToastOverlay::builder()
        .child(&content)
        .build();
    window.set_content(Some(&toast_overlay));

    window.present();
}

/// 一个占位页签：标题 + 说明文字。真实实现替换为对应视图（见方案 §4）。
fn placeholder_page(title: &str, hint: &str) -> libadwaita::TabPage {
    let label = gtk4::Label::new(Some(hint));
    label.set_wrap(true);
    label.set_margin_top(24);
    label.set_margin_bottom(24);

    let boxed = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
    boxed.append(&label);

    // TabPage 需要 title 元数据；TabView 内部容器承载 boxed。
    let child = boxed;
    let page = libadwaita::TabPage::new(
        &child,
        Some(title),
        Some(title),
    );
    page
}
