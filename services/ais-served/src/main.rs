// ais-served 系统服务入口（M1 最小可运行雏形，已接入 RPC）。
//
// 语义（对齐 contracts/served.yaml）：
//   - 读环境变量 AIS_SERVED_SOCK：指定则在该 Unix socket 上提供 JSON RPC（camelCase
//     方法，核心 decide 为纯函数路由决策），默认 /run/ais/served.sock；空则跳过 RPC
//     仅常驻。
//   - 本服务无有状态核心实例，serve_rpc(socket_path) 无需实例参数，直接按 env 调用。
//   - 停机：不显式捕获信号；systemd 的 SIGTERM 默认终止进程。

use ais_served::rpc::serve_rpc;

fn main() {
    match std::env::var("AIS_SERVED_SOCK") {
        Ok(sock) if !sock.is_empty() => {
            eprintln!("[ais-served] RPC 监听 {sock}");
            if let Err(e) = serve_rpc(&sock) {
                eprintln!("[ais-served] RPC 服务失败: {e}");
                std::process::exit(1);
            }
        }
        _ => {
            eprintln!("[ais-served] 常驻运行中（未设置 AIS_SERVED_SOCK，无 RPC）");
            loop {
                std::thread::sleep(std::time::Duration::from_secs(3600));
            }
        }
    }
}
