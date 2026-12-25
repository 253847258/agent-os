// ais-otad 系统服务入口（M5+ 运行时接线，对齐 contracts/otad.yaml）。
//
// 语义（对齐 agentd 模板与 ADR-0010）：
//   - 读环境变量 AIS_OTAD_SOCK：指定则在该 Unix socket 上提供 JSON RPC
//     （state / snapshot / verify / rollback），默认 /run/ais/otad.sock；
//     空则跳过 RPC 仅常驻。
//   - 生产环境应将内存 SlotStore 替换为分区标志后端（见 lib.rs 顶部说明），
//     此处用 rpc::MemorySlotStore 只为让泛型 Otad<S> 接线到具体类型。
//   - 停机：不显式捕获信号；systemd 的 SIGTERM 默认终止进程。

use ais_otad::rpc::{serve_rpc, MemorySlotStore};
use ais_otad::{Otad, SlotId};

fn main() {
    // 1) 建核心实例：Otad 是泛型 <S: SlotStore>，用内存 SlotStore 落成具体类型。
    let otad = Otad::new(MemorySlotStore::new(SlotId::A));
    eprintln!("[ais-otad] 已初始化 OTA 引擎（内存 SlotStore，Active=A）");

    // 2) RPC 监听 + 常驻：serve_rpc 阻塞在 accept 循环，直到进程被 SIGTERM 终止。
    match std::env::var("AIS_OTAD_SOCK") {
        Ok(sock) if !sock.is_empty() => {
            eprintln!("[ais-otad] RPC 监听 {sock}");
            if let Err(e) = serve_rpc(otad, &sock) {
                eprintln!("[ais-otad] RPC 服务失败: {e}");
                std::process::exit(1);
            }
        }
        _ => {
            eprintln!("[ais-otad] 常驻运行中（未设置 AIS_OTAD_SOCK，无 RPC）");
            loop {
                std::thread::sleep(std::time::Duration::from_secs(3600));
            }
        }
    }
}
