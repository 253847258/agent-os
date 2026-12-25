---
name: organize-downloads
description: 整理下载文件夹，把文件按类型归档。Use when the user asks to clean or organize the Downloads folder.
license: Apache-2.0
metadata: {version: 0.1.0, owner: agente-os}
---
# 整理下载文件夹（回滚可逆）

## 步骤（只读扫描 → 计划 → 可回滚移动）
1. 只读列出 ~/Downloads（文件名/大小/修改时间/扩展名）。
2. 分类：文档(pdf/docx/...)→Documents、图片→Pictures、压缩包→按用户偏好或默认不移动。
3. 分类结果先给用户看摘要，再执行 move。
4. move 前记录快照/逆操作，验证目标已移动、源已不存在。

## 禁止
- 不删除任何文件（只移动）；不跨分区外发；不改权限让文件可执行。
- 不读取文件内容用于云端；隐私优先（localFirst）。
