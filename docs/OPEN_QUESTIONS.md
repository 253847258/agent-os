# 原升 Agent OS · 评审需确认的开放问题

> 状态口径：**[已回答]** = 本轮（M0 选型 / M1 纵切）实现已给出结论并入发布说明；
> **[仍开放]** = 尚无结论，保留待评审并归入 [RELEASE-NOTES.md §3 已知限制](RELEASE-NOTES.md)。

## Q1 · 品牌
是否沿用「原升」，代码名 `ais` 是否查重通过？发行版正式名建议「原升 Agent OS」。
- 推荐：沿用，立项当天启动查重。
- 状态：**[仍开放]** —— 品牌查重未执行（RISK_REGISTER R-11、README「不在本骨架内」）。
  归入已知限制「未做：品牌查重、法务许可结论、对外公开分发」。

## Q2 · 桌面基点
GNOME 拼装自研工作台，还是直接投入 COSMIC？（推荐前者，M5+ 再评估 COSMIC。）
- 推荐：GNOME + 自研 Rust 组件先跑通，降低风险。
- 状态：**[仍开放]** —— `console` 仅纯逻辑核心，`libcosmic/GTK4` GUI 选型未定
  （ARCHITECTURE-NOTES §2.8）。归入已知限制「桌面工作台 GUI 未实现」。

## Q3 · 本地档位
desktop 起步默认 7–8B 是否定；edge/mini 变体是否需要并列排期？
- 推荐：M1 只做 desktop（7–8B），edge/mini 列 M5+。
- 状态：**[已回答]** —— 版本基线锁定 Qwen2.5-7B-Instruct Q4_K_M 为 desktop 默认
  （`contracts/VERSION_BASELINE.md`、ADR-0004 实测通过）；edge/mini 仍列 M5+。
  残留限制（需 `--ctx-size ≥32768`、x86/无 GPU 质量）归入发布说明 §3。

## Q4 · 语音入口
是否 M1 就做语音唤起（本地 whisper 优先）？
- 推荐：M1 先键盘/快捷键唤起，语音列 M5+。
- 状态：**[仍开放]** —— 本轮未涉及语音；whisper.cpp 仍为 THIRD_PARTY「候选（M5+）」。
  归入已知限制「语音入口未做」。

## Q5 · 开源与分发
自研 Apache-2.0 公开开源 + 发行版镜像公开分发节奏？
- 推荐：Apache-2.0 对外，法务复核后发布 ISO/镜像。
- 状态：**[仍开放]** —— 自研部分许可方向已定 Apache-2.0（ADR-0007），但法务复核与
  ISO/镜像公开分发节奏未定（AOS-20）。归入已知限制「未做：法务许可结论、对外公开分发」。
