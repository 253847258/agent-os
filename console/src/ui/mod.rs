//! UI 图层：对话 / 时间线 / 审批三视图（仅在 `--features gtk4` 下编译）。
//!
//! 本模块把「三视图页签」落地为真实组件（此前 gui.rs 只有占位 Label）。
//! 每个视图接收 `&ConsoleState` 快照并渲染；本次为**静态渲染 + 演示数据**，
//! 后端（backend.rs 的 ais-rpc 轮询）接线留待 x86 真机环境。
//!
//! 结构对应 CONSOLE-GTK4.md §6。

pub mod approvals;
pub mod chat;
pub mod timeline;

use ais_console::ConsoleState;

/// 组装「三视图页签 + 页签标题」的完整列表。
///
/// 返回 `(标题, 页签内容 Widget)` 三元组，由 `gui.rs` 的 `TabView::append` 挂载。
/// 三个视图共享同一个 `ConsoleState` 快照（只读），保证三页数据一致。
pub fn build_tabs(state: &ConsoleState) -> [(&'static str, gtk4::Widget); 3] {
    [
        ("对话", chat::build(state)),
        ("时间线", timeline::build(state)),
        ("审批", approvals::build(state)),
    ]
}

/// 构造演示数据：让三视图在「未接后端」时也有可见内容。
///
/// - 3 条时间线事件（覆盖 created / plan / verify 三种态）；
/// - 2 张审批卡（1 未过期 + 1 已过期，验证 pending 过滤）；
/// - 2 条通知（error + info，验证级别排序）。
///
/// 真实数据替换为 backend 的 `getStatus`/`listEvents` 轮询结果。
pub fn sample_state() -> ConsoleState {
    let mut st = ConsoleState::new();

    st.append_timeline(
        1_700_000_000_000,
        ais_console::TimelineKind::TaskCreated,
        "创建任务：部署 nginx 到生产",
    );
    st.append_timeline(
        1_700_000_000_520,
        ais_console::TimelineKind::PlanProposed,
        "提出计划：3 条变更命令",
    );
    st.append_timeline(
        1_700_000_001_000,
        ais_console::TimelineKind::VerifyPassed,
        "验证通过：镜像构建 green",
    );

    st.add_approval(
        "req-001",
        "部署 nginx 到生产",
        "新增 3 条命令：docker pull / systemd restart / health check",
        1_700_000_002_000, // 未过期
        2,
    );
    st.add_approval(
        "req-000",
        "删除过期缓存目录",
        "rm -rf /var/cache/ais",
        1_700_000_000_500, // 已过期（now=1_700_000_001_000 之下）
        1,
    );

    st.add_notification("n-1", ais_console::NotificationLevel::Error, "预算超限：超出 ¥5.00");
    st.add_notification("n-2", ais_console::NotificationLevel::Info, "OTA 检查完成，已是最新");

    st
}