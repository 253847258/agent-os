//! ais-agentd 的 skills 注册表（M9-P3 复刻 Pi 的 skills 机制）。
//!
//! 对齐 [Agent Skills 规范](https://agentskills.io/specification)（Pi 同源）：
//! - 技能 = 目录内的 `SKILL.md`（frontmatter: name/description + 正文指令）+
//!   可选 scripts/references/assets 子目录；
//! - **懒加载**：启动扫描只收集 name/description 注入系统提示，任务匹配时才载入
//!   全文（对齐 Pi「keeps detailed guidance out of context until needed」）；
//! - **信任审批**：Agent OS 差异——skills 注册即待信任（默认不可用），本机管理员
//!   批准后才进入可用列表（Pi 只警告「只加载可信来源」，Agent OS 把它变成硬约束）。

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// 技能错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SkillError {
    /// frontmatter 缺失或非法。
    BadFrontmatter(String),
    /// 缺少必填字段（name/description）。
    MissingField(String),
    /// 重复注册。
    Duplicate(String),
    /// 技能未信任（不可用）。
    Untrusted(String),
}

impl std::fmt::Display for SkillError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SkillError::BadFrontmatter(s) => write!(f, "SKILL.md frontmatter 非法：{s}"),
            SkillError::MissingField(s) => write!(f, "SKILL.md 缺少必填字段：{s}"),
            SkillError::Duplicate(n) => write!(f, "技能重名：{n}"),
            SkillError::Untrusted(n) => write!(f, "技能未信任，不可用：{n}"),
        }
    }
}

impl std::error::Error for SkillError {}

/// 解析后的技能（轻量视图 = 无正文；全文视图 = 含 body）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Skill {
    pub name: String,
    pub description: String,
    /// SKILL.md 正文指令（懒加载：列表视图为 None）。
    pub body: Option<String>,
    /// 是否已由本机管理员信任（未信任技能不进入可用列表）。
    pub trusted: bool,
}

/// 解析 SKILL.md 内容（frontmatter + 正文）。
///
/// 格式（Agent Skills 规范）：
/// ```markdown
/// ---
/// name: pdf-tools
/// description: Extract text and tables from PDF files. Use when ...
/// ---
/// # 正文指令...
/// ```
///
/// 只认 `name`/`description` 两个必填键（其余 frontmatter 字段忽略但保留宽容），
/// 手写解析避免引入 YAML 依赖；非法 frontmatter 返回错误（fail-closed）。
pub fn parse_skill_md(content: &str) -> Result<(String, String, String), SkillError> {
    let trimmed = content.trim_start();
    if !trimmed.starts_with("---") {
        return Err(SkillError::BadFrontmatter("缺少开头 ---".into()));
    }
    let rest = &trimmed[3..];
    let end = rest.find("\n---").or_else(|| rest.find("\r\n---"))
        .ok_or_else(|| SkillError::BadFrontmatter("缺少结尾 ---".into()))?;
    let fm = &rest[..end];
    let body = rest[end..].trim_start_matches(['-', '\n', '\r']).trim().to_string();

    let mut name = None;
    let mut description = None;
    for line in fm.lines() {
        let line = line.trim();
        if let Some(v) = line.strip_prefix("name:") {
            name = Some(v.trim().to_string());
        } else if let Some(v) = line.strip_prefix("description:") {
            description = Some(v.trim().to_string());
        }
    }
    let name = name.filter(|n| !n.is_empty()).ok_or_else(|| SkillError::MissingField("name".into()))?;
    let description = description.filter(|d| !d.is_empty()).ok_or_else(|| SkillError::MissingField("description".into()))?;
    Ok((name, description, body))
}

/// 技能注册表。
#[derive(Default)]
pub struct SkillRegistry {
    /// name → (description, body, trusted)。
    skills: HashMap<String, (String, String, bool)>,
}

impl SkillRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// 注册技能（解析 SKILL.md 内容）。默认 **untrusted**（Agent OS 审批语义）。
    /// 幂等：同名重复注册返回既有（重放安全）。
    pub fn register(&mut self, skill_md: &str) -> Result<Skill, SkillError> {
        let (name, description, body) = parse_skill_md(skill_md)?;
        if let Some((desc, _, trusted)) = self.skills.get(&name) {
            return Ok(Skill {
                name,
                description: desc.clone(),
                body: None,
                trusted: *trusted,
            });
        }
        self.skills.insert(name.clone(), (description.clone(), body, false));
        Ok(Skill { name, description, body: None, trusted: false })
    }

    /// 轻量列表（name + description，无正文）——注入系统提示用。
    pub fn list(&self) -> Vec<Skill> {
        let mut v: Vec<Skill> = self
            .skills
            .iter()
            .map(|(name, (desc, _, trusted))| Skill {
                name: name.clone(),
                description: desc.clone(),
                body: None,
                trusted: *trusted,
            })
            .collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }

    /// 可用列表：仅已信任技能（未批不可用）。
    pub fn available(&self) -> Vec<Skill> {
        self.list().into_iter().filter(|s| s.trusted).collect()
    }

    /// 懒加载全文：任务匹配时才取正文；未信任技能拒绝（fail-closed）。
    pub fn load(&self, name: &str) -> Result<Skill, SkillError> {
        let (desc, body, trusted) = self
            .skills
            .get(name)
            .ok_or_else(|| SkillError::Untrusted(name.to_string()))?;
        if !trusted {
            return Err(SkillError::Untrusted(name.to_string()));
        }
        Ok(Skill {
            name: name.to_string(),
            description: desc.clone(),
            body: Some(body.clone()),
            trusted: true,
        })
    }

    /// 本机管理员信任一个技能（审批后启用）。
    pub fn trust(&mut self, name: &str) -> Result<(), SkillError> {
        match self.skills.get_mut(name) {
            Some((_, _, trusted)) => {
                *trusted = true;
                Ok(())
            }
            None => Err(SkillError::Untrusted(name.to_string())),
        }
    }

    /// 按描述做简单关键词匹配（懒加载的「任务匹配」判定，MVP 版）。
    /// 返回匹配的可用技能名（按匹配度：命中词数降序）。
    pub fn match_task(&self, task_text: &str) -> Vec<String> {
        let text = task_text.to_lowercase();
        let mut scored: Vec<(usize, String)> = self
            .skills
            .iter()
            .filter(|(_, (_, _, trusted))| *trusted)
            .map(|(name, (desc, _, _))| {
                let lower_desc = desc.to_lowercase();
                // 英文词命中。
                let mut hits: usize = lower_desc
                    .split_whitespace()
                    .filter(|w| w.chars().count() > 2 && text.contains(*w))
                    .count();
                // 中文 n-gram 命中（split_whitespace 对中文无效，走 2 字子串）。
                if hits == 0 {
                    let chars: Vec<char> = lower_desc.chars().filter(|c| !c.is_whitespace()).collect();
                    for pair in chars.windows(2) {
                        let s: String = pair.iter().collect();
                        if text.contains(&s) {
                            hits += 1;
                        }
                    }
                }
                (hits, name.clone())
            })
            .filter(|(hits, _)| *hits > 0)
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
        scored.into_iter().map(|(_, n)| n).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SKILL_MD: &str = "---\nname: pdf-tools\ndescription: Extract text and tables from PDF files. Use when reading, converting, or inspecting PDFs.\n---\n# PDF tools\n\nRead `references/formats.md` before converting a document.\n";

    #[test]
    fn parse_valid_skill_md() {
        let (name, desc, body) = parse_skill_md(SKILL_MD).unwrap();
        assert_eq!(name, "pdf-tools");
        assert!(desc.contains("PDF"));
        assert!(body.contains("# PDF tools"), "正文应保留: {body}");
    }

    #[test]
    fn parse_rejects_missing_frontmatter() {
        assert!(matches!(parse_skill_md("no frontmatter"), Err(SkillError::BadFrontmatter(_))));
        assert!(matches!(parse_skill_md("---\nname: x\n---\nbody"), Err(SkillError::MissingField(_))));
    }

    #[test]
    fn register_is_lazy_and_untrusted_by_default() {
        let mut r = SkillRegistry::new();
        let skill = r.register(SKILL_MD).unwrap();
        assert!(!skill.trusted, "默认未信任");
        // 列表不含正文。
        let listed = r.list();
        assert!(listed.iter().all(|s| s.body.is_none()), "懒加载：列表无正文");
        // 未信任不可加载全文。
        assert!(matches!(r.load("pdf-tools"), Err(SkillError::Untrusted(_))));
        // 信任后可用 + 可加载全文。
        r.trust("pdf-tools").unwrap();
        assert_eq!(r.available().len(), 1);
        let full = r.load("pdf-tools").unwrap();
        assert!(full.body.unwrap().contains("# PDF tools"));
    }

    #[test]
    fn register_is_idempotent() {
        let mut r = SkillRegistry::new();
        r.register(SKILL_MD).unwrap();
        r.trust("pdf-tools").unwrap();
        let again = r.register(SKILL_MD).unwrap();
        assert!(again.trusted, "重复注册保留既有信任状态");
        assert_eq!(r.list().len(), 1);
    }

    #[test]
    fn match_task_finds_trusted_skill() {
        let mut r = SkillRegistry::new();
        r.register(SKILL_MD).unwrap();
        r.register("---\nname: shell-ops\ndescription: 在服务器上运行 shell 命令，用于部署与维护。\n---\nbody").unwrap();
        // 未信任前不匹配。
        assert!(r.match_task("帮我部署 nginx 到服务器").is_empty());
        // 信任后按描述命中。
        r.trust("shell-ops").unwrap();
        let hits = r.match_task("帮我部署 nginx 到服务器");
        assert_eq!(hits, vec!["shell-ops".to_string()]);
        // PDF 任务命中 pdf-tools（需先信任）。
        r.trust("pdf-tools").unwrap();
        let hits = r.match_task("转换这份 PDF 为文本");
        assert_eq!(hits, vec!["pdf-tools".to_string()]);
    }
}