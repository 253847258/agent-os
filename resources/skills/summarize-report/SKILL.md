---
name: summarize-report
description: 汇总本地活动记录并生成只读周报。Use when the user asks for a summary, weekly report, or activity digest from local data.
license: Apache-2.0
metadata: {version: 0.1.0, owner: agente-os}
---
# 汇总与周报（只读，无系统变更）

## 用途
把指定周期的本地活动记录汇总成一份结构化周报，全程只读、无副作用（L0）。

## 步骤（只读采集 → 汇总 → 本地写档）
1. 按 period（ISO 周次，如 2026-W52）只读采集本地活动/日志。
2. 按项目与类型聚合：会议、代码提交、安装/变更、待办与风险。
3. 生成中文 Markdown 周报，写入 output 路径（仅新建文件，不覆盖已有数据）。
4. 只读校验：确认报告文件已生成本地文件、内容非空。

## 禁止
- 不修改任何系统状态、不安装/删除、不改配置、不发网络请求。
- 不读取或上传源码、凭据等隐私内容到云端（localFirst，隐私分区锁定本地）。
- 报告不得包含敏感字段（密钥、令牌、账号口令等）；输出前脱敏。
