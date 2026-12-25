// ais-snapd 系统服务入口（M5+ 运行时接线，对齐 contracts/snapd.yaml）。
//
// 语义（对齐 agentd 模板与 ADR-0010）：
//   - 建一个空的执行上下文 ExecutionContext（快照/回滚的纯逻辑核心）。
//   - 读环境变量 AIS_SNAPD_SOCK：指定则在该 Unix socket 上提供 JSON RPC，默认
//     /run/ais/snapd.sock；空则跳过 RPC 仅常驻。
//   - 停机：不显式捕获信号；systemd 的 SIGTERM 默认终止进程。

use ais_snapd::{rpc::serve_rpc, ExecutionContext};

fn main() {
    // 1) 建核心实例：仅承载可单测的纯逻辑，不接真实文件系统 / 系统调用。
    let ctx = ExecutionContext::new();

    // 2) RPC 监听 + 常驻：serve_rpc 阻塞在 accept 循环，直到进程被 SIGTERM 终止。
    match std::env::var("AIS_SNAPD_SOCK") {
        Ok(sock) if !sock.is_empty() => {
            eprintln!("[ais-snapd] RPC 监听 {sock}");
            if let Err(e) = serve_rpc(ctx, ais_snapd::PackageRegistry::new(), &sock) {
                eprintln!("[ais-snapd] RPC 服务失败: {e}");
                std::process::exit(1);
            }
        }
        _ => {
            eprintln!("[ais-snapd] 常驻运行中（未设置 AIS_SNAPD_SOCK，无 RPC）");
            loop {
                std::thread::sleep(std::time::Duration::from_secs(3600));
            }
        }
    }
}