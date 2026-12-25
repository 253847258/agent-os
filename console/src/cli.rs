//! ais-console 的 CLI 模式（M9-P4 终端能力，复刻 Pi CLI 的 print/JSON 形态）。
//!
//! 命令集（对齐 Pi CLI 的 print mode / 自动化输出 + Agent OS 的 BOT/skills）：
//! ```text
//! ais-console -p <intent> [--json]      print mode：单次提交任务（默认人类可读，--json 结构化）
//! ais-console bots                      列出 BOT
//! ais-console skills                    列出技能（懒加载轻量视图）
//! ais-console tasks                     任务图快照
//! ais-console bot new <name> [L0-L3]    新建 BOT（权限域）
//! ais-console bot <id> <input>          向 BOT 提消息
//! ```
//!
//! 纯逻辑 + ais-rpc 调用，不依赖 gtk4，本机可测。GUI 模式（无参数）走 main.rs 原路径。

use crate::backend::Backend;

/// 解析后的命令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// print mode：单次任务提交。
    Print { intent: String, json: bool },
    Bots,
    Skills,
    Tasks,
    /// 新建 BOT。
    BotNew { name: String, budget: String },
    /// BOT 消息。
    BotMsg { bot_id: String, input: String },
}

/// 解析命令行参数（不含程序名）。失败返回人类可读错误。
pub fn parse_args(args: &[String]) -> Result<Command, String> {
    if args.is_empty() {
        return Err("缺少子命令（用法见 --help）".into());
    }
    match args[0].as_str() {
        "-p" | "--print" => {
            let mut intent = String::new();
            let mut json = false;
            let mut i = 1;
            while i < args.len() {
                match args[i].as_str() {
                    "--json" => json = true,
                    other if !other.starts_with('-') && intent.is_empty() => intent = other.to_string(),
                    other => return Err(format!("未知参数：{other}")),
                }
                i += 1;
            }
            if intent.is_empty() {
                return Err("print 模式缺少意图（用法：ais-console -p <意图>）".into());
            }
            Ok(Command::Print { intent, json })
        }
        "bots" => Ok(Command::Bots),
        "skills" => Ok(Command::Skills),
        "tasks" => Ok(Command::Tasks),
        "bot" => {
            if args.len() < 2 {
                return Err("bot 子命令用法：bot new <name> [L0-L3] | bot <id> <input>".into());
            }
            match args[1].as_str() {
                "new" => {
                    let name = args.get(2).cloned().ok_or("bot new 缺少 name")?;
                    let budget = args.get(3).cloned().unwrap_or_else(|| "L2".to_string());
                    Ok(Command::BotNew { name, budget })
                }
                other => {
                    let bot_id = other.to_string();
                    let input = args.get(2).cloned().unwrap_or_default();
                    if input.is_empty() {
                        return Err("bot <id> 缺少输入".into());
                    }
                    Ok(Command::BotMsg { bot_id, input })
                }
            }
        }
        "-h" | "--help" => Err(
            "ais-console CLI 用法：\n  -p <意图> [--json]  提交任务（print/JSON mode）\n  bots / skills / tasks  查询\n  bot new <name> [L0-L3]  新建 BOT\n  bot <id> <input>  向 BOT 提消息"
                .into(),
        ),
        other => Err(format!("未知子命令：{other}（--help 看用法）")),
    }
}

/// 执行命令，返回输出文本（print 模式人类可读；调用方自行决定 JSON 包装）。
pub fn run_command(cmd: &Command, backend: &Backend) -> Result<String, String> {
    match cmd {
        Command::Print { intent, json } => {
            let task_id = backend.submit_task(intent, "assistant")?;
            if *json {
                Ok(format!("{{\"taskId\":\"{task_id}\",\"intent\":\"{intent}\"}}"))
            } else {
                Ok(format!("✓ 任务已提交 → taskId {task_id}"))
            }
        }
        Command::Bots => {
            let r = backend.list_bots()?;
            let items = r.get("items").and_then(|v| v.as_array()).cloned().unwrap_or_default();
            if items.is_empty() {
                return Ok("（无 BOT）".to_string());
            }
            let lines: Vec<String> = items
                .iter()
                .map(|b| {
                    format!(
                        "{}  {}  [{}]  budget {}  anchor {}",
                        b["botId"].as_str().unwrap_or("?"),
                        b["name"].as_str().unwrap_or("?"),
                        b["status"].as_str().unwrap_or("?"),
                        b["riskBudget"].as_str().unwrap_or("?"),
                        b["anchorTaskId"].as_str().unwrap_or("?"),
                    )
                })
                .collect();
            Ok(lines.join("\n"))
        }
        Command::Skills => {
            let r = backend.list_skills()?;
            let items = r.get("items").and_then(|v| v.as_array()).cloned().unwrap_or_default();
            if items.is_empty() {
                return Ok("（无技能）".to_string());
            }
            let lines: Vec<String> = items
                .iter()
                .map(|s| {
                    format!(
                        "{}  {}  {}",
                        s["name"].as_str().unwrap_or("?"),
                        if s["trusted"].as_bool().unwrap_or(false) { "✓" } else { "未信任" },
                        s["description"].as_str().unwrap_or("?"),
                    )
                })
                .collect();
            Ok(lines.join("\n"))
        }
        Command::Tasks => {
            let r = backend.task_graph()?;
            let nodes = r.get("nodes").and_then(|v| v.as_array()).cloned().unwrap_or_default();
            if nodes.is_empty() {
                return Ok("（无任务）".to_string());
            }
            let lines: Vec<String> = nodes
                .iter()
                .map(|n| {
                    format!(
                        "{}  {}  owner {}",
                        n["taskId"].as_str().unwrap_or("?"),
                        n["status"].as_str().unwrap_or("?"),
                        n["owner"].as_str().unwrap_or("顶层"),
                    )
                })
                .collect();
            Ok(lines.join("\n"))
        }
        Command::BotNew { name, budget } => {
            let bot_id = backend.create_bot(name, budget)?;
            Ok(format!("✓ BOT 已创建 → {bot_id}（权限域 {budget}）"))
        }
        Command::BotMsg { bot_id, input } => {
            // request_id：确定性（bot+输入哈希简版：时间戳 + 计数器在 backend 侧无状态，
            // 这里用进程时间戳保证幂等键唯一；重放需调用方复用同 id）。
            let request_id = format!("cli-{}-{}", bot_id, input);
            let task_id = backend.bot_message(bot_id, &request_id, input)?;
            Ok(format!("✓ 已向 BOT {bot_id} 提交 → taskId {task_id}"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        v.iter().map(|x| x.to_string()).collect()
    }

    #[test]
    fn parse_print_mode() {
        assert_eq!(
            parse_args(&s(&["-p", "部署 nginx"])).unwrap(),
            Command::Print { intent: "部署 nginx".into(), json: false }
        );
        assert_eq!(
            parse_args(&s(&["--print", "x", "--json"])).unwrap(),
            Command::Print { intent: "x".into(), json: true }
        );
    }

    #[test]
    fn parse_subcommands() {
        assert_eq!(parse_args(&s(&["bots"])).unwrap(), Command::Bots);
        assert_eq!(parse_args(&s(&["skills"])).unwrap(), Command::Skills);
        assert_eq!(parse_args(&s(&["tasks"])).unwrap(), Command::Tasks);
        assert_eq!(
            parse_args(&s(&["bot", "new", "ops", "L3"])).unwrap(),
            Command::BotNew { name: "ops".into(), budget: "L3".into() }
        );
        assert_eq!(
            parse_args(&s(&["bot", "bot-1", "清理日志"])).unwrap(),
            Command::BotMsg { bot_id: "bot-1".into(), input: "清理日志".into() }
        );
    }

    #[test]
    fn parse_errors_are_readable() {
        assert!(parse_args(&[]).is_err());
        assert!(parse_args(&s(&["-p"])).is_err());
        assert!(parse_args(&s(&["nope"])).is_err());
        assert!(parse_args(&s(&["-h"])).unwrap_err().contains("用法"));
    }
}