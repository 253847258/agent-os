# CONSOLE-GTK4 · 对话工作台 GTK4 技术方案与代码骨架

> 位置：`skeleton/` · 目标：把 `console` crate（`src/lib.rs` 已有 440 行纯数据模型）
> 从「4 行占位 main」做成 GNOME 底盘上的 GTK4 桌面应用（对话窗口 + 任务时间线 +
> 审批 + 全局唤起）。
>
> 状态：**方案 + 骨架（不真编译）** · 本机为 arm Mac，无 gtk4；代码骨架供 x86 Linux/
> GNOME 环境照做，`cargo test --workspace` 在本机保持全绿（gtk4 依赖被 feature 门隔离）。

---

## 1. 技术选型

| 项 | 选择 | 理由 |
|---|---|---|
| UI 工具包 | **gtk4-rs**（`gtk4` crate，绑定 GTK 4.x） | GNOME 现代底盘的原生绑定，Rust 语言与发行版其余服务一致 |
| 现代组件 | **libadwaita**（`libadwaita` crate） | GNOME 42+ 的标准组件库：`AdwApplication`/`AdwApplicationWindow`/`AdwToastOverlay`/`AdwTabView`，自带深色/浅色主题、圆角、自适应布局 |
| 窗口 | `AdwApplicationWindow`（承接 `AdwApplication`） | 统一窗口外观与主题 |
| 视图切换 | `AdwTabView` + `AdwTabBar`（三个页签占位） | 对话 / 时间线 / 审批三视图，后续可无缝换成 `AdwViewStack` 的侧栏导航 |
| 列表模型 | `gtk4::gio::ListStore` + `GtkColumnView`（或 `gtk4` 的 `ListBox`） | 时间线/审批卡为「只追加」数据，用 `gio::ListStore` 绑定 `GObject` 行对象做响应式渲染 |
| 全局唤起 | GNOME 全局快捷键 / `gio` 的 app action（见 §5） | 跨窗口唤起、免第三方守护 |

设计原则沿用 ADR-0005（Rust + Wayland 免 keylogger/输入欺骗）、ADR-0006（Wayland
合成器适配需安全授权桥）、ADR-0010（服务间通信走 JSON over Unix socket）。

---

## 2. 依赖清单

`console/Cargo.toml` 中 **feature 门控**（默认关闭，本机不编译 gtk4）：

```toml
[features]
default = []
# 在 x86 Linux/GNOME 环境用 `cargo build --features gtk4` 开启。
gtk4 = ["dep:gtk4", "dep:libadwaita"]

[dependencies]
# —— 纯逻辑核心（本 crate 自身）——
ais-rpc = { path = "../rpc" }              # JSON socket 客户端（call / Request / Response）
serde = { version = "1", features = ["derive"] }
serde_json = "1"

# —— GTK4（feature 门控，本机不编译）——
gtk4 = { version = "0.9", optional = true, default-features = false, features = ["v4_12"] }
libadwaita = { version = "0.7", optional = true }
```

> 说明：`gtk4`/`libadwaita` 标记 `optional = true` 并汇入 `gtk4` feature。
> **默认特性关闭**，因此 `cargo test --workspace`（以及 `cargo zigbuild --workspace`
> 除显式 `--features gtk4` 外）不会解析/编译它们，arm Mac 上 workspace 依旧全绿。
> x86 环境用 `cargo build -p ais-console --features gtk4` 开启 GUI 之路。

---

## 3. 与 ais-rpc 接线

`console` 通过 `rpc` crate 的 `call()` 连到 `ais-agentd` 的 Unix socket
（默认 `/run/ais/agentd.sock`，见 `config.schema.json` 与 ADR-0010）。协议为
NDJSON 一行一帧的 JSON 请求/响应：

```
→ {"id":"req-uuid","method":"submitTask","params":{...}}
← {"id":"req-uuid","ok":true,"result":{...}}
← {"id":"req-uuid","ok":false,"error":{"code":"...","message":"..."}}
```

`rpc::call(socket, method, params)` 返回 `Result<serde_json::Value, String>`，
已封装连接/分帧/响应解析。method 对齐 `contracts/agentd.yaml` 的 6 个 rpc。

骨架中定义 `Backend` 轻封装（`src/backend.rs`，见 §6），映射如下：

| 工作台操作 | agentd RPC 方法 | params（示意） | 返回 |
|---|---|---|---|
| 发起任务 | `submitTask` | `{ intent, role, target, budget, idempotencyKey }` | `taskId` |
| 查任务状态 | `getStatus` | `{ taskId }` | `TaskStatus`（enum 见 agentd.yaml） |
| 拉审计事件 | `listEvents` | `{ taskId }` | `[AuditEvent]`（→ 追加进 `TimelineEvent`） |
| 发起审批请求（宿主侧发出，console 展示） | `requestApproval` | `{ taskId, summary, diff, approvalsRequired }` | `requestId`（→ 合成 `ApprovalCard`） |
| 授/驳审批 | `grantApproval` | `{ requestId, nonce, approver, signedAtMs, signature }` | `ok`（→ 记录 `ApprovalSubmission`） |

> 审批判定权与验签在宿主（agentd / ais-core），console 只做「录入 + 只读展示」，
> 与 `console/src/lib.rs` 顶部契约注释一致（`submit_approval` 不持判定权）。

### 拉取模型（poll 还是 push）

MVP 阶段 console 用**定时轮询**（GUI 空闲回调 `glib::timeout_add_local`，每 1~2s 调
一次 `getStatus` + `listEvents`，把增量事件追加进 `ConsoleState.timeline`）。AD-0010
明确 MVP 无 server-push/streaming，轮询是当前协议约束下的唯一路径；后续若引入订阅，
再评估 `tokio` 或 socket 长连接推送。

---

## 4. 界面组件 → console lib 数据模型映射

`console` crate 的 `lib.rs` 已提供纯数据模型；GTK 侧把 `GObject` 行对象映射到它们：

| 界面组件 | 数据模型（lib.rs） | 渲染要点 |
|---|---|---|
| 对话窗口（聊天流） | 复用 `TimelineEvent`（`kind == ToolCall/PlanProposed/TaskTransition` 等作为对话气泡） | 按 `seq` 升序渲染；`summary` 为气泡正文，`kind.as_str()` 为气泡 meta 标签 |
| 任务时间线视图 | `TimelineEvent`（全文） | `gtk4::gio::ListStore` 存 `TimelineRow`，`GtkColumnView` 列：`seq` / `ts_ms`（→ 本地时间） / `kind.as_str()` / `summary`；只追加，顶部最新 |
| 审批视图（卡片列表） | `ApprovalCard` | `pending_approvals(now_ms)` 过滤过期；卡片显示 `summary` + `diff_summary` + `required`（「需 N 人」）；过期卡进入「已过期」分组（`is_expired(now_ms)`） |
| 审批操作 | `ApprovalSubmission` | 「批准/驳回」按钮 → 走 `grantApproval` → 记录 `submit_approval(...)`（只记录） |
| 通知 | `Notification` | `notifications()` 已按 `level` 降序；`AdwToast`/`AdwToastOverlay` 展示，`NotificationLevel::Error` 用 `AdwToast` 的高优先级样式 |

### 三个视图页签（`AdwTabView`）

1. **对话（Chat）**：聊天流 + 底部输入框 → `submitTask`；`AdwToast` 显示「已提交 taskId」。
2. **时间线（Timeline）**：审计事件列表，随 `listEvents` 增量更新。
3. **审批（Approvals）**：待审批卡 + 已过期组 + 批准/驳回按钮。

lib.rs 的纯逻辑（`ConsoleState` 聚合、时间线单调性、过期过滤、通知稳定排序）**不改动**，
作为 GTK 层之下的「状态源」。GUI 层只读 `ConsoleState` 的快照并映射到 `ListStore`。

---

## 5. 全局唤起

`Super+Space` 唤起工作台有两种做法，按 GNOME 版本与「免重守护」目标取舍：

### 5.1 首选：GNOME 自定义快捷键（settings 级，零代码守护）

GNOME 原生支持全局快捷键；用发行版安装脚本写入 dconf / gsettings，把
`Super+Space` 绑定到 `ais-console`（或其唤醒动作）：

```bash
# 安装时注入（发行版 build.sh 片段示意）
gsettings set org.gnome.settings-daemon.plugins.media-keys custom-keybindings \
  "['/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/custom0/']"
gsettings set org.gnome.settings-daemon.plugins.media-keys.custom-keybindings:/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/custom0/ name 'ais-console'
gsettings set org.gnome.settings-daemon.plugins.media-keys.custom-keybindings:/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/custom0/ command 'ais-console --activate'
gsettings set org.gnome.settings-daemon.plugins.media-keys.custom-keybindings:/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/custom0/ binding 'Super+space'
```

优点：GNOME 官方机制，无 keylogger、无异构守护进程；Wayland 安全模型内（符合 ADR-0006）。

### 5.2 备选：应用内 app action + `--activate`

GTK4 侧把「唤起/聚焦」做成 `gio` 的 app action（`app.activate`），并让 `main` 支持
`--gapplication-service` / 单实例（`gio::Application` 的 `FLAGS_NON_UNIQUE` 关闭即可
保证单实例）。用户按 `Super+Space` → `ais-console --activate` → D-Bus 激活已运行实例的
`activate` 动作 → `AdwApplication` 的 `connect_activate` 把窗口 `present()` 到前台。

```rust
// 骨架示意（见 main.rs）
app.connect_activate(|app| {
    if let Some(win) = app.active_window() {
        win.present();               // 已运行 → 聚焦
    } else {
        build_main_window(app);      // 首次 → 建窗口
    }
});
```

> 组合使用：GNOME 快捷键（5.1）负责「捕获全局按键」，`gio` app action（5.2）负责
> 「单实例 + 聚焦到前台」。二者都不需要自建的后台守护，Wayland 下安全。

---

## 6. 代码骨架结构（`console/src/`）

```
console/src/
├── lib.rs          # 既有 440 行纯数据模型（本次不改动）
├── main.rs         # 入口：feature 门控；gtk4 开→GUI，关→占位提示
├── backend.rs      # ais-rpc 客户端轻封装（Backend::submit_task / get_status / list_events / request_approval / grant_approval）
├── ui/
│   ├── mod.rs      # build_main_window：AdwApplicationWindow + HeaderBar + AdwTabView 三页签
│   ├── chat.rs     # 对话视图（气泡列表 + 输入框 → submitTask）
│   ├── timeline.rs # 时间线视图（GtkColumnView 绑定 TimelineEvent）
│   └── approvals.rs# 审批视图（待审批/已过期卡 + 批准驳回）
└── state.rs        # GObject 行对象：TimelineRow / ApprovalCardRow / NotificationRow（映射 lib.rs 结构）
```

> 本次交付只落地 `main.rs` 的**可编译骨架**（`#[cfg(feature = "gtk4")]` 下的
> `AdwApplicationWindow` + 顶栏 + 三页签占位）+ `Cargo.toml` feature 门 + 本方案文档。
> `backend.rs` / `ui/*.rs` / `state.rs` 为后续照做蓝图，未在本机展开为真实文件（本机
> 无 gtk4，无法验证）。

---

## 7. 构建与验证（x86 环境）

```bash
cd skeleton

# 本机（arm Mac，无 gtk4）：workspace 全绿，不编译 gtk4
cargo test --workspace                 # 默认 feature=gkt4 关闭 → 只测纯逻辑

# x86 Linux / GNOME：开启 GUI
cargo build -p ais-console --features gtk4
cargo run   -p ais-console --features gtk4

# 交叉编译（需 zig + cargo-zigbuild，见 CROSS-COMPILE.md）
cargo zigbuild -p ais-console --features gtk4 --target x86_64-unknown-linux-gnu
```

> **本机无 gtk4，未编译。** arm Mac 上 `gtk4`/`libadwaita` 需系统 `libgtk-4-dev` 且
> 目标环境为 Linux；本机仅保证 `cargo test --workspace`（默认 feature）通过，GUI 代码
> 正确性留待 x86 Linux/GNOME 环境 `cargo build --features gtk4` 验证。

---

## 8. 待决 / 风险

- **轮询 vs 推送**：MVP 轮询简单但 1~2s 延迟；后续评估订阅（见 ADR-0010「未决」）。
- **Wayland 全局键**：GNOME 5.1 方案依赖发行版安装脚本注入 dconf；纯自定义合成器
  （如 COSMIC）需另做 portal 对接（ADR-0006 已列风险）。
- **gtk4-rs 版本**：`gtk4 0.9` / `libadwaita 0.7` 要求 `libgtk-4 >= 4.12`、`libadwaita
  >= 1.4`；旧 GNOME 需降 `gtk4` feature `v4_10`。以目标发行版底座版本为准。
