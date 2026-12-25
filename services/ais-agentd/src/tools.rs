//! ais-agentd 的工具注册表（M9-P3 复刻 Pi 的 extensions.registerTool 机制）。
//!
//! Pi 的 extensions 可 `pi.registerTool()` 注册 LLM 可调用的自定义工具（进程内、
//! 同 OS 权限，官方警告只加载可信来源）。Agent OS 复刻为**受控注册表**：
//! - 工具声明（name/description/参数 JSON Schema/风险）登记后**默认未信任**；
//! - 本机管理员 `trust` 后才可被 BOT/任务引用；
//! - BOT 的 `tools` 字段必须是注册表中**已信任**的工具（P1 的自由字符串在此闭环）。
//!
//! 安全语义：未信任工具不可用（fail-closed）；工具风险参与审批分级。

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// 工具错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolError {
    Duplicate(String),
    Untrusted(String),
    NotFound(String),
    BadSpec(String),
}

impl std::fmt::Display for ToolError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ToolError::Duplicate(n) => write!(f, "工具重名：{n}"),
            ToolError::Untrusted(n) => write!(f, "工具未信任，不可用：{n}"),
            ToolError::NotFound(n) => write!(f, "工具不存在：{n}"),
            ToolError::BadSpec(s) => write!(f, "工具声明非法：{s}"),
        }
    }
}

impl std::error::Error for ToolError {}

/// 工具声明（对齐 A2A/MCP 的工具描述形态的简化版）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// 参数 JSON Schema（片段，供 LLM 工具调用与参数校验）。
    pub parameters: serde_json::Value,
    /// 工具风险（调用时参与审批分级）。
    pub risk: ais_core::Risk,
}

impl ToolSpec {
    /// 声明合法性校验（fail-closed）。
    pub fn validate(&self) -> Result<(), ToolError> {
        if self.name.trim().is_empty() {
            return Err(ToolError::BadSpec("name 为空".into()));
        }
        if self.description.trim().is_empty() {
            return Err(ToolError::BadSpec("description 为空".into()));
        }
        if !self.parameters.is_object() && !self.parameters.is_null() {
            return Err(ToolError::BadSpec("parameters 必须是 JSON Schema 对象".into()));
        }
        Ok(())
    }
}

/// 工具注册表（登记不判定；信任审批由本机管理员驱动）。
#[derive(Default)]
pub struct ToolRegistry {
    /// name → (spec, trusted)。
    tools: HashMap<String, (ToolSpec, bool)>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// 注册工具（默认未信任）。幂等：同名重复注册返回既有。
    pub fn register(&mut self, spec: ToolSpec) -> Result<bool, ToolError> {
        spec.validate()?;
        if self.tools.contains_key(&spec.name) {
            return Ok(self.tools.get(&spec.name).map(|(_, t)| *t).unwrap_or(false));
        }
        self.tools.insert(spec.name.clone(), (spec, false));
        Ok(false)
    }

    /// 轻量列表（name/description/risk/trusted）。
    pub fn list(&self) -> Vec<(String, String, ais_core::Risk, bool)> {
        let mut v: Vec<_> = self
            .tools
            .iter()
            .map(|(n, (s, t))| (n.clone(), s.description.clone(), s.risk, *t))
            .collect();
        v.sort_by(|a, b| a.0.cmp(&b.0));
        v
    }

    /// 取工具声明（未信任拒绝，fail-closed）。
    pub fn get(&self, name: &str) -> Result<&ToolSpec, ToolError> {
        match self.tools.get(name) {
            Some((spec, true)) => Ok(spec),
            Some((_, false)) => Err(ToolError::Untrusted(name.to_string())),
            None => Err(ToolError::NotFound(name.to_string())),
        }
    }

    /// 信任工具（本机管理员审批后启用）。
    pub fn trust(&mut self, name: &str) -> Result<(), ToolError> {
        match self.tools.get_mut(name) {
            Some((_, trusted)) => {
                *trusted = true;
                Ok(())
            }
            None => Err(ToolError::NotFound(name.to_string())),
        }
    }

    /// 校验 BOT 的工具集：全部存在且已信任（P1 的 tools 字段在此闭环）。
    pub fn validate_toolset(&self, tools: &[String]) -> Result<(), ToolError> {
        for t in tools {
            match self.tools.get(t) {
                Some((_, true)) => {}
                Some((_, false)) => return Err(ToolError::Untrusted(t.clone())),
                None => return Err(ToolError::NotFound(t.clone())),
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tool(name: &str, risk: ais_core::Risk) -> ToolSpec {
        ToolSpec {
            name: name.into(),
            description: format!("{name} 工具"),
            parameters: serde_json::json!({ "type": "object", "properties": {} }),
            risk,
        }
    }

    #[test]
    fn register_is_untrusted_and_lazy() {
        let mut r = ToolRegistry::new();
        assert!(!r.register(tool("shell", ais_core::Risk::L2)).unwrap(), "默认未信任");
        assert!(matches!(r.get("shell"), Err(ToolError::Untrusted(_))));
        r.trust("shell").unwrap();
        assert_eq!(r.get("shell").unwrap().name, "shell");
        assert_eq!(r.list().len(), 1);
    }

    #[test]
    fn bad_spec_is_rejected() {
        let mut r = ToolRegistry::new();
        let bad = ToolSpec {
            name: String::new(),
            description: "x".into(),
            parameters: serde_json::Value::Null,
            risk: ais_core::Risk::L1,
        };
        assert!(matches!(r.register(bad), Err(ToolError::BadSpec(_))));
    }

    #[test]
    fn validate_toolset_requires_trusted() {
        let mut r = ToolRegistry::new();
        r.register(tool("file", ais_core::Risk::L1)).unwrap();
        r.register(tool("shell", ais_core::Risk::L2)).unwrap();
        r.trust("file").unwrap();
        // 含未信任工具 → 拒绝。
        assert!(matches!(
            r.validate_toolset(&["file".into(), "shell".into()]),
            Err(ToolError::Untrusted(_))
        ));
        // 全部信任 → 通过。
        r.trust("shell").unwrap();
        assert!(r.validate_toolset(&["file".into(), "shell".into()]).is_ok());
        // 未知工具 → NotFound。
        assert!(matches!(r.validate_toolset(&["nope".into()]), Err(ToolError::NotFound(_))));
    }

    #[test]
    fn register_is_idempotent() {
        let mut r = ToolRegistry::new();
        r.register(tool("shell", ais_core::Risk::L2)).unwrap();
        r.trust("shell").unwrap();
        let trusted = r.register(tool("shell", ais_core::Risk::L2)).unwrap();
        assert!(trusted, "重复注册保留既有信任状态");
    }
}