# ADR-0005 · 桌面集成层用 Rust（libcosmic/GTK4），不重写完整 DE

- 状态：**提议** · 日期：2026-12-24

## 决策
工作台 Console 用 Rust（首选 libcosmic，备选 GTK4），保持与 Ubuntu 默认 GNOME/Wayland 共存；先拼装 GNOME + 自研组件，M5+ 视情况评估 COSMIC 组件。全局唤起、通知、文件管理器右键、审批卡均作为桌面集成点。

## 理由
Rust + Wayland 免 keylogger/输入欺骗（参考 COSMIC 的安全收益）；组件化可定制。

## 后果
Rust 学习成本；Wayland 合成器适配需安全授权桥（ADR-0006）。
