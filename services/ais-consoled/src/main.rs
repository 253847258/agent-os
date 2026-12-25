// ais-consoled 系统服务入口（M5+ 运行时接线）。
//
// 语义（对齐 contracts/consoled.yaml 与 ais-agentd 模板）：
//   - 建核心实例：AuthorizationBroker::new()（默认拒绝：无任何已授权会话）。
//   - 读环境变量 AIS_CONSOLED_SOCK：指定则在该 Unix socket 上提供 JSON RPC，
//     默认 /run/ais/consoled.sock；空则跳过 RPC 仅常驻。
//   - 停机：不显式捕获信号；systemd 的 SIGTERM 默认终止进程。

use ais_consoled::{rpc::serve_rpc, AuthorizationBroker};

fn main() {
    // 1) 建核心实例（授权/鉴权桥，默认拒绝）。
    let broker = AuthorizationBroker::new();

    // 2) RPC 监听 + 常驻：serve_rpc 阻塞在 accept 循环，直到进程被 SIGTERM 终止。
    match std::env::var("AIS_CONSOLED_SOCK") {
        Ok(sock) if !sock.is_empty() => {
            eprintln!("[ais-consoled] RPC 监听 {sock}");
            if let Err(e) = serve_rpc(broker, &sock) {
                eprintln!("[ais-consoled] RPC 服务失败: {e}");
                std::process::exit(1);
            }
        }
        _ => {
            eprintln!("[ais-consoled] 常驻运行中（未设置 AIS_CONSOLED_SOCK，无 RPC）");
            loop {
                std::thread::sleep(std::time::Duration::from_secs(3600));
            }
        }
    }
}
