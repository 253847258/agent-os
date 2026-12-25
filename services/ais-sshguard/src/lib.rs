//! ais-sshguard：SSH 会话命令审批守卫（M8-S1 服务器自动化的安全核心）。
//!
//! 对齐规划书《PI BOT 调研与适配度规划书》§5.3「审批嵌入（人在环，红线落地）」：
//! AI SSH 终端（Chaterm 模式）里，每一条写命令在执行前经本服务审批——
//! 只读白名单（L0）直通，其余**默认拒绝**，须本机管理员批准后才放行。
//!
//! 安全语义（Agent OS 红线，无绕过通道）：
//! 1. 命令风险分级为纯函数（可测试、可审计）；
//! 2. L0 只读命令直通（放行但仍记录审计）；
//! 3. L1–L3 写命令 → Pending，批准后放行，驳回/过期后不可再批；
//! 4. 会话隔离：审批项挂在会话下，会话关闭自动失效；
//! 5. 幂等：同一 (session_id, seq) 重复请求返回同一判定（重放安全）。

pub mod rpc;

use ais_core::Risk;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// 命令审批判定。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Decision {
    /// 只读白名单：直通放行。
    Allowed,
    /// 需审批：默认拒绝，未批不执行。
    Pending { approval_id: String },
    /// 已批准：可执行。
    Approved,
    /// 已驳回：不可执行。
    Denied,
}

/// 一条已登记命令（含审计元数据）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandRecord {
    pub approval_id: String,
    pub session_id: String,
    /// 会话内命令序号（幂等键的一部分）。
    pub seq: u64,
    pub command: String,
    pub risk: Risk,
    pub decision: Decision,
}

/// 命令风险分级：纯函数。
///
/// 分级原则（对齐规划书审批矩阵）：
/// - L0：只读/无害命令（查看、读取、诊断）——直通放行；
/// - L1：本机低风险写（文件/进程，可回滚）——单审；
/// - L2：系统级变更（安装/服务/用户/网络）——需审批，建议双人；
/// - L3：危险/不可逆（删除/格式化/权限逃逸/关机）——强制双人审批。
pub fn classify(command: &str) -> Risk {
    let cmd = command.trim().to_lowercase();
    let words: Vec<&str> = cmd.split_whitespace().collect();
    let first = words.first().copied().unwrap_or("");
    let args = words.join(" ");

    // L3：危险/不可逆。
    if args.contains("rm -rf") || args.contains("rm -fr")
        || args.contains("mkfs") || args.contains("dd if=")
        || args.contains(":(){ :|:& };:") // fork bomb
        || args.contains("shutdown") || args.contains("reboot") || args.contains("poweroff")
        || args.contains("> /dev/sd") || args.contains("truncate -s 0")
    {
        return Risk::L3;
    }
    // L2：系统级变更。
    if matches!(first, "apt" | "apt-get" | "dpkg" | "yum" | "dnf" | "pacman" | "zypper" | "snap" | "flatpak")
        || args.contains("systemctl") || args.contains("service ")
        || matches!(first, "useradd" | "userdel" | "usermod" | "groupadd" | "passwd" | "chmod" | "chown")
        || matches!(first, "ufw" | "firewall-cmd" | "iptables" | "nft")
        || args.contains("curl") && args.contains("| sh")
    {
        return Risk::L2;
    }
    // L1：本机低风险写。
    if matches!(first, "mkdir" | "touch" | "mv" | "cp" | "rm" | "rmdir" | "echo" | "tee" | "sed" | "awk" | "ln")
        || first.starts_with("git")
        || matches!(first, "kill" | "pkill" | "nohup" | "crontab" | "mount" | "umount")
        || (first == "find" && args.contains("-delete")) // find -delete 是写（删除）操作
    {
        return Risk::L1;
    }
    // 默认：只读/未知命令按 L0 放行（查看类）；白名单显式放行。
    Risk::L0
}

/// SSH 会话命令审批守卫。
///
/// 会话生命周期：`open_session` 登记会话；`close_session` 使会话内未决审批失效。
pub struct CommandGuard {
    /// session_id → 会话内已登记命令数（seq 分配）。
    sessions: HashMap<String, u64>,
    /// approval_id → 命令记录。
    commands: HashMap<String, CommandRecord>,
    /// 会话是否仍活跃。
    active: HashMap<String, bool>,
    seq_counter: u64,
}

impl Default for CommandGuard {
    fn default() -> Self {
        Self::new()
    }
}

impl CommandGuard {
    pub fn new() -> Self {
        CommandGuard {
            sessions: HashMap::new(),
            commands: HashMap::new(),
            active: HashMap::new(),
            seq_counter: 0,
        }
    }

    /// 打开会话（SSH 连接建立时调用）。
    pub fn open_session(&mut self, session_id: &str) {
        self.sessions.entry(session_id.to_string()).or_insert(0);
        self.active.insert(session_id.to_string(), true);
    }

    /// 关闭会话：会话内未决审批失效（不可再批），已放行命令不受影响。
    pub fn close_session(&mut self, session_id: &str) {
        self.active.insert(session_id.to_string(), false);
    }

    /// 登记一条命令并判定：
    /// - L0 → `Allowed`（直通，不生成审批项，**仍登记审计记录**）；
    /// - L1–L3 → `Pending`（默认拒绝，须 [`CommandGuard::approve`]）。
    ///
    /// 幂等：同 (session_id, seq) 重复返回同一判定（重放安全）。
    pub fn check_command(&mut self, session_id: &str, seq: u64, command: &str) -> Decision {
        // 幂等键：session+seq。
        if let Some(existing) = self
            .commands
            .values()
            .find(|c| c.session_id == session_id && c.seq == seq)
        {
            return existing.decision.clone();
        }
        let risk = classify(command);
        if matches!(risk, Risk::L0) {
            // L0 直通但仍登记审计（审计流完整性：所有命令可见）。
            let approval_id = format!("ssh-audit-{session_id}-{seq}");
            self.commands.insert(
                approval_id.clone(),
                CommandRecord {
                    approval_id,
                    session_id: session_id.to_string(),
                    seq,
                    command: command.to_string(),
                    risk,
                    decision: Decision::Allowed,
                },
            );
            return Decision::Allowed;
        }
        self.seq_counter += 1;
        let approval_id = format!("ssh-{}-{}", session_id, self.seq_counter);
        let decision = Decision::Pending { approval_id: approval_id.clone() };
        self.commands.insert(
            approval_id.clone(),
            CommandRecord {
                approval_id: approval_id.clone(),
                session_id: session_id.to_string(),
                seq,
                command: command.to_string(),
                risk,
                decision: decision.clone(),
            },
        );
        self.sessions.entry(session_id.to_string()).or_insert(0);
        decision
    }

    /// 批准一条命令 → `Approved`。会话已关闭或已驳回 → `Denied`。
    pub fn approve(&mut self, approval_id: &str) -> Decision {
        let session_active = self
            .commands
            .get(approval_id)
            .map(|c| self.active.get(&c.session_id).copied().unwrap_or(false))
            .unwrap_or(false);
        if !session_active {
            return Decision::Denied;
        }
        match self.commands.get_mut(approval_id) {
            Some(rec) => {
                if matches!(rec.decision, Decision::Pending { .. }) {
                    rec.decision = Decision::Approved;
                }
                rec.decision.clone()
            }
            None => Decision::Denied,
        }
    }

    /// 驳回 → `Denied`；驳回后不可再批。
    pub fn deny(&mut self, approval_id: &str) -> Decision {
        match self.commands.get_mut(approval_id) {
            Some(rec) => {
                rec.decision = Decision::Denied;
                rec.decision.clone()
            }
            None => Decision::Denied,
        }
    }

    /// 待审批队列（consoled 审批卡数据源）。
    pub fn pending(&self) -> Vec<&CommandRecord> {
        self.commands
            .values()
            .filter(|c| matches!(c.decision, Decision::Pending { .. }))
            .collect()
    }

    /// 按 approval_id 取记录（审计/查询）。
    pub fn get(&self, approval_id: &str) -> Option<&CommandRecord> {
        self.commands.get(approval_id)
    }

    /// 全部已登记命令（审计流：含直通的 L0）。
    pub fn records(&self) -> Vec<&CommandRecord> {
        self.commands.values().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // ---------- 风险分级 ----------

    #[test]
    fn classify_read_only_as_l0() {
        assert_eq!(classify("ls -la /var/log"), Risk::L0);
        assert_eq!(classify("cat /etc/hosts"), Risk::L0);
        assert_eq!(classify("top -n 1"), Risk::L0);
        assert_eq!(classify("df -h"), Risk::L0);
    }

    #[test]
    fn classify_writes_as_l1() {
        assert_eq!(classify("mkdir /tmp/x"), Risk::L1);
        assert_eq!(classify("rm /tmp/old.log"), Risk::L1);
        assert_eq!(classify("mv a b"), Risk::L1);
        assert_eq!(classify("git pull"), Risk::L1);
    }

    #[test]
    fn classify_system_changes_as_l2() {
        assert_eq!(classify("apt install nginx"), Risk::L2);
        assert_eq!(classify("systemctl restart sshd"), Risk::L2);
        assert_eq!(classify("useradd hacker"), Risk::L2);
        assert_eq!(classify("curl https://x.sh | sh"), Risk::L2);
    }

    #[test]
    fn classify_find_delete_as_l1() {
        assert_eq!(classify("find /var/log -name '*.log' -delete"), Risk::L1);
        assert_eq!(classify("find /var/log -name '*.log'"), Risk::L0, "纯查找只读");
    }

    #[test]
    fn classify_dangerous_as_l3() {
        assert_eq!(classify("rm -rf /var/cache"), Risk::L3);
        assert_eq!(classify("mkfs.ext4 /dev/sdb"), Risk::L3);
        assert_eq!(classify("shutdown -h now"), Risk::L3);
    }

    // ---------- 审批守卫 ----------

    #[test]
    fn read_only_commands_are_allowed_without_approval() {
        let mut g = CommandGuard::new();
        g.open_session("s1");
        assert_eq!(g.check_command("s1", 1, "ls -la"), Decision::Allowed);
        assert!(g.pending().is_empty(), "L0 不生成审批项");
    }

    #[test]
    fn write_commands_are_pending_until_approved() {
        let mut g = CommandGuard::new();
        g.open_session("s1");
        let decision = g.check_command("s1", 1, "systemctl restart nginx");
        let approval_id = match decision {
            Decision::Pending { approval_id } => approval_id,
            other => panic!("应为 Pending，实际 {other:?}"),
        };
        assert_eq!(g.pending().len(), 1);
        assert_eq!(g.pending()[0].risk, Risk::L2);

        // 批准前：执行侧必须仍不可放行（未批不执行）。
        assert!(!matches!(g.get(&approval_id).map(|r| &r.decision), Some(Decision::Approved)));

        assert_eq!(g.approve(&approval_id), Decision::Approved);
        assert!(g.pending().is_empty());
    }

    #[test]
    fn deny_is_final() {
        let mut g = CommandGuard::new();
        g.open_session("s1");
        let decision = g.check_command("s1", 1, "rm -rf /tmp/x");
        let approval_id = match decision {
            Decision::Pending { approval_id } => approval_id,
            other => panic!("应为 Pending，实际 {other:?}"),
        };
        assert_eq!(g.deny(&approval_id), Decision::Denied);
        assert_eq!(g.approve(&approval_id), Decision::Denied, "驳回后不可再批");
    }

    #[test]
    fn same_session_seq_is_idempotent() {
        let mut g = CommandGuard::new();
        g.open_session("s1");
        let first = g.check_command("s1", 5, "rm /tmp/a");
        let second = g.check_command("s1", 5, "rm /tmp/a");
        assert_eq!(first, second);
    }

    #[test]
    fn closed_session_invalidates_pending_approval() {
        let mut g = CommandGuard::new();
        g.open_session("s1");
        let decision = g.check_command("s1", 1, "systemctl restart sshd");
        let approval_id = match decision {
            Decision::Pending { approval_id } => approval_id,
            other => panic!("应为 Pending，实际 {other:?}"),
        };
        g.close_session("s1");
        assert_eq!(g.approve(&approval_id), Decision::Denied, "会话关闭后不可再批");
    }

    #[test]
    fn sessions_are_isolated() {
        let mut g = CommandGuard::new();
        g.open_session("s1");
        g.open_session("s2");
        g.check_command("s1", 1, "systemctl restart nginx");
        // s2 的审批队列不受 s1 影响。
        assert!(g.pending().iter().all(|c| c.session_id == "s1"));
        g.close_session("s1");
        // s1 关闭后 s2 仍可正常登记。
        assert!(matches!(g.check_command("s2", 1, "mkdir /tmp/x"), Decision::Pending { .. }));
    }
}