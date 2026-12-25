// ais-infrad 系统服务入口：基础设施智能体守护（M8-S2）。
//
// 环境变量：
//   AIS_INFRAD_SOCK —— 本服务 RPC socket，默认 /run/ais/infrad.sock；空则仅常驻。
//
// 停机：systemd SIGTERM 默认终止进程（与其余服务一致）。

use ais_infrad::{rpc::serve_rpc, InfraDaemon};

fn main() {
    let sock = std::env::var("AIS_INFRAD_SOCK").unwrap_or_else(|_| "/run/ais/infrad.sock".to_string());

    let daemon = InfraDaemon::new();

    if sock.is_empty() {
        eprintln!("[ais-infrad] 常驻运行中（未设置 AIS_INFRAD_SOCK，无 RPC）");
        loop {
            std::thread::sleep(std::time::Duration::from_secs(3600));
        }
    }

    eprintln!("[ais-infrad] RPC 监听 {sock}");
    if let Err(e) = serve_rpc(daemon, &sock) {
        eprintln!("[ais-infrad] RPC 服务失败: {e}");
        std::process::exit(1);
    }
}