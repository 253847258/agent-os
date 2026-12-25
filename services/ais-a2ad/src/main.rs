// ais-a2ad 系统服务入口：A2A 聚群网关（M7 最小实现）。
//
// 环境变量：
//   AIS_A2AD_SOCK   —— 本服务 RPC socket，默认 /run/ais/a2ad.sock；空则仅常驻。
//   AIS_AGENTD_SOCK —— 批准后下发的 agentd socket，默认 /run/ais/agentd.sock。
//   AIS_HOSTNAME    —— 本机主机名（Agent Card 名字的一部分），默认 hostname 命令。
//
// 停机：systemd SIGTERM 默认终止进程（与其余服务一致）。

use ais_a2ad::{rpc::serve_rpc, A2aDaemon};

fn main() {
    let hostname = std::env::var("AIS_HOSTNAME").unwrap_or_else(|_| {
        std::process::Command::new("hostname")
            .output()
            .ok()
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|| "localhost".to_string())
    });

    let sock = std::env::var("AIS_A2AD_SOCK").unwrap_or_else(|_| "/run/ais/a2ad.sock".to_string());
    let agentd_sock =
        std::env::var("AIS_AGENTD_SOCK").unwrap_or_else(|_| "/run/ais/agentd.sock".to_string());

    // 本机身份卡：url 填本服务 socket（HTTP 阶段替换为 A2A URL）。
    let card = ais_a2ad::AgentCard::defaults(&hostname, &format!("unix:{sock}"));
    let daemon = A2aDaemon::new(card);

    if sock.is_empty() {
        eprintln!("[ais-a2ad] 常驻运行中（未设置 AIS_A2AD_SOCK，无 RPC）");
        loop {
            std::thread::sleep(std::time::Duration::from_secs(3600));
        }
    }

    eprintln!("[ais-a2ad] RPC 监听 {sock}（下发通道 {agentd_sock}）");
    if let Err(e) = serve_rpc(daemon, &sock, agentd_sock) {
        eprintln!("[ais-a2ad] RPC 服务失败: {e}");
        std::process::exit(1);
    }
}