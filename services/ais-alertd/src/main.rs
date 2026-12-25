// ais-alertd 系统服务入口：告警与自愈守护（M9-S3）。
//
// 环境变量：
//   AIS_ALERTD_SOCK —— 本服务 RPC socket，默认 /run/ais/alertd.sock；空则仅常驻。
//
// 停机：systemd SIGTERM 默认终止进程（与其余服务一致）。

use ais_alertd::{rpc::serve_rpc, AlertDaemon};

fn main() {
    let sock = std::env::var("AIS_ALERTD_SOCK").unwrap_or_else(|_| "/run/ais/alertd.sock".to_string());

    let daemon = AlertDaemon::new();

    if sock.is_empty() {
        eprintln!("[ais-alertd] 常驻运行中（未设置 AIS_ALERTD_SOCK，无 RPC）");
        loop {
            std::thread::sleep(std::time::Duration::from_secs(3600));
        }
    }

    eprintln!("[ais-alertd] RPC 监听 {sock}");
    if let Err(e) = serve_rpc(daemon, &sock) {
        eprintln!("[ais-alertd] RPC 服务失败: {e}");
        std::process::exit(1);
    }
}