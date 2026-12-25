//! GTK4 + libadwaita 桌面（仅在 `--features gtk4` 下编译）。
//!
//! 结构对应 docs/CONSOLE-GTK4.md §4/§6：
//!   AdwApplication → AdwApplicationWindow → HeaderBar + AdwTabView（三视图页签）。
//! 三视图（对话 / 时间线 / 审批）由 `ui/*` 提供，数据模型映射在 `state.rs`；
//! 后端接线（backend.rs 的 ais-rpc 轮询）留待 x86 真机环境。
//!
//! 本机无 gtk4，未编译；正确性由 x86 CI（gtk4-build job）验证。

// `ui` 是 crate 级模块（在 main.rs 声明），此处引用（`state` 由 ui 内部使用）。
use crate::ui;

use gtk4::prelude::*;
use gtk4::{gio, glib};
// libadwaita 扩展方法（ApplicationWindow::set_content、TabPage::set_title 等）都是
// prelude 里的 trait 方法，必须显式 import（E0599 根因）。
use libadwaita::prelude::*;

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

    // 启动时探测 agentd：在线用真实数据，离线降级演示数据（见 ui::initial_state）。
    let (state, conn) = ui::initial_state();

    // 顶栏加后端连接状态标签（聊天流上方可见）。
    let status_label = gtk4::Label::new(Some(conn.label()));
    if conn == ui::ConnectionStatus::Demo {
        status_label.add_css_class("dim-label");
    }
    status_label.set_margin_top(6);
    status_label.set_xalign(0.0);

    // 三视图：对话 / 时间线 / 审批（真实组件，非占位）。
    // `TabView::append(&child)` 接收**子 Widget**并返回 `TabPage`（子→页签是反向的，
    // TabPage 不可直接 `new`）。返回的 TabPage 用于设置标题。
    for (title, child) in ui::build_tabs(&state) {
        let page = tabs.append(&child);
        page.set_title(title);
    }

    // 垂直布局：状态标签 + TabBar（顶栏下方）+ 页签正文 + 提示 Overlay。
    let content = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
    content.append(&status_label);
    content.append(&tab_bar);
    content.append(&tabs);
    // libadwaita 0.7 的 ToastOverlay 没有 `builder`，用 `new()` + `set_child`（E0599 根因）。
    let toast_overlay = libadwaita::ToastOverlay::new();
    toast_overlay.set_child(Some(&content));
    window.set_content(Some(&toast_overlay));

    window.present();
}