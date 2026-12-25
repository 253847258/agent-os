// ais-sshguard 系统服务入口：SSH 会话命令审批守卫（M8-S1）。
//
// 环境变量：
//   AIS_SSHGUARD_SOCK —— 本服务 RPC socket，默认 /run/ais/sshguard.sock；空则仅常驻。
//
// 停机：systemd SIGTERM 默认终止进程（与其余服务一致）。

use ais_sshguard::{rpc::serve_rpc, CommandGuard};

fn main() {
    let sock = std::env::var("AIS_SSHGUARD_SOCK").unwrap_or_else(|_| "/run/ais/sshguard.sock".to_string());

    let guard = CommandGuard::new();

    if sock.is_empty() {
        eprintln!("[ais-sshguard] 常驻运行中（未设置 AIS_SSHGUARD_SOCK，无 RPC）");
        loop {
            std::thread::sleep(std::time::Duration::from_secs(3600));
        }
    }

    eprintln!("[ais-sshguard] RPC 监听 {sock}");
    if let Err(e) = serve_rpc(guard, &sock) {
        eprintln!("[ais-sshguard] RPC 服务失败: {e}");
        std::process::exit(1);
    }
}