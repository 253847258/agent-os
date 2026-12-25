// ais-policyd 系统服务入口（M2+ 运行时接线）。
//
// 语义（对齐 contracts/policyd.yaml 与 agentd 模板）：
//   - 读环境变量 AIS_POLICYD_SOCK：指定则在该 Unix socket 上提供 JSON RPC，默认
//     /run/ais/policyd.sock；空则跳过 RPC 仅常驻。
//   - 核心实例 ApprovalGate 无外部持久化依赖（审批状态机为主进程内状态）。
//   - 停机：不显式捕获信号；systemd 的 SIGTERM 默认终止进程。

use ais_policyd::{rpc::serve_rpc, ApprovalGate};

fn main() {
    // 1) 建核心实例：审批状态机（风险分级/哈希绑定/TTL/nonce 一次性）。
    let gate = ApprovalGate::new();

    // 2) RPC 监听 + 常驻：serve_rpc 阻塞在 accept 循环，直到进程被 SIGTERM 终止。
    match std::env::var("AIS_POLICYD_SOCK") {
        Ok(sock) if !sock.is_empty() => {
            eprintln!("[ais-policyd] RPC 监听 {sock}");
            if let Err(e) = serve_rpc(gate, &sock) {
                eprintln!("[ais-policyd] RPC 服务失败: {e}");
                std::process::exit(1);
            }
        }
        _ => {
            eprintln!("[ais-policyd] 常驻运行中（未设置 AIS_POLICYD_SOCK，无 RPC）");
            loop {
                std::thread::sleep(std::time::Duration::from_secs(3600));
            }
        }
    }
}
