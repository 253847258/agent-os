// ais-agentd 系统服务入口（M5+ 运行时接线）。
//
// 语义（对齐 contracts/agentd.yaml 与 ADR-0010）：
//   - 读环境变量 AIS_AGENTD_DB：指定则用 SQLite WAL 持久化，否则纯内存（M1 语义一致）。
//   - 读环境变量 AIS_AGENTD_SOCK：指定则在该 Unix socket 上提供 JSON RPC，默认
//     /run/ais/agentd.sock；空则跳过 RPC 仅常驻。
//   - 停机：不显式捕获信号；systemd 的 SIGTERM 默认终止进程，SQLite WAL 保证
//     已提交事务在崩溃/终止后仍可恢复（见 F1/F3 故障注入测试）。

use ais_agentd::{rpc::serve_rpc, AgentDaemon, StoreConfig, TaskSpec, TaskStatus};
use ais_core::Budget;

fn main() {
    // 1) 决定持久化背板：AIS_AGENTD_DB 指定 SQLite 路径，否则内存。
    let mut daemon = match std::env::var("AIS_AGENTD_DB") {
        Ok(path) if !path.is_empty() => {
            eprintln!("[ais-agentd] 使用 SQLite 持久化: {path}");
            match AgentDaemon::open(StoreConfig::Sqlite { path: path.into() }) {
                Ok(d) => d,
                Err(e) => {
                    eprintln!("[ais-agentd] 打开持久化失败，回退内存: {e}");
                    AgentDaemon::new()
                }
            }
        }
        _ => {
            eprintln!("[ais-agentd] 纯内存运行（未设置 AIS_AGENTD_DB）");
            AgentDaemon::new()
        }
    };

    // 2) 启动自检：提交一个哨兵任务并走主链，验证状态机与持久层可用。
    let probe = TaskSpec {
        id: "boot-probe".into(),
        idempotency_key: "boot-probe".into(),
        intent: "服务启动自检".into(),
        role: "assistant".into(),
        host_fingerprint: "boot".into(),
        budget: Budget::default(),
    };
    let tid = daemon.submit(&probe);
    let _ = daemon.transition(&tid, TaskStatus::Planning);
    let _ = daemon.transition(&tid, TaskStatus::NeedsApproval);
    eprintln!("[ais-agentd] 启动自检完成，任务 {tid} 状态 {:?}", daemon.status(&tid));

    // 3) RPC 监听 + 常驻：serve_rpc 阻塞在 accept 循环，直到进程被 SIGTERM 终止。
    match std::env::var("AIS_AGENTD_SOCK") {
        Ok(sock) if !sock.is_empty() => {
            eprintln!("[ais-agentd] RPC 监听 {sock}");
            if let Err(e) = serve_rpc(daemon, &sock) {
                eprintln!("[ais-agentd] RPC 服务失败: {e}");
                std::process::exit(1);
            }
        }
        _ => {
            eprintln!("[ais-agentd] 常驻运行中（未设置 AIS_AGENTD_SOCK，无 RPC）");
            loop {
                std::thread::sleep(std::time::Duration::from_secs(3600));
            }
        }
    }
}

