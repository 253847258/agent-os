//! 跨主机聚群演示（M9-S4）：双主机 A2A 互派维护任务，全真实 socket。
//!
//! 拓扑：
//!   主机 A（ai.agentos.host-a）：agentd-a + a2ad-a（Ed25519 身份）+ sshguard-a
//!   主机 B（ai.agentos.host-b）：agentd-b + a2ad-b（Ed25519 身份）+ sshguard-b
//!   B 信任 A（A 的公钥指纹登记在 B 的信任表）。
//!
//! 场景「A 派维护任务给 B」六步全链路（每步都是默认拒绝 → 批准才推进）：
//!   1. A 出站 sendTaskTo → Pending（未批不通信）
//!   2. A 批准出站 → 自动签名 → 送达 B 的 a2ad socket
//!   3. B 入站：验签 A 指纹通过 → Pending（未批不执行）
//!   4. B 批准入站 → 下发 B 的 agentd → 任务创建
//!   5. B 执行中的写命令 → sshguard-b 命令审批 → 批准
//!   6. 汇总断言：B 侧任务存在 + 命令已批
//!
//! 本机即可运行（arm/Linux）：只起临时 Unix socket，不接真实网络。

use std::thread;

fn serve<F>(name: &str, dir: &std::path::Path, f: F) -> String
where
    F: FnOnce(String) -> std::io::Result<()> + Send + 'static,
{
    let sock = dir.join(format!("{name}.sock"));
    let sock_s = sock.to_string_lossy().to_string();
    let _ = std::fs::remove_file(&sock_s);
    let serve_sock = sock_s.clone();
    thread::spawn(move || {
        let _ = f(serve_sock);
    });
    for _ in 0..200 {
        if std::os::unix::net::UnixStream::connect(&sock_s).is_ok() {
            break;
        }
        thread::sleep(std::time::Duration::from_millis(10));
    }
    sock_s
}

/// 一台主机 = agentd + a2ad（带身份）+ sshguard 三服务。
struct Host {
    agentd: String,
    a2ad: String,
    sshguard: String,
    _card: ais_a2ad::AgentCard,
    _identity: ais_a2ad::AgentIdentity,
}

fn spawn_host(name: &str, seed: [u8; 32], dir: &std::path::Path) -> Host {
    let agentd = serve(&format!("{name}-agentd"), dir, |s| {
        ais_agentd::rpc::serve_rpc(ais_agentd::AgentDaemon::new(), &s)
    });
    // a2ad 的下发通道 = 本主机真实 agentd socket。
    let agentd_for_a2ad = agentd.clone();
    let identity = ais_a2ad::AgentIdentity::from_seed(seed);
    let card = ais_a2ad::AgentCard::defaults(name, &format!("unix:/tmp/{name}-a2ad.sock"));
    let a2ad = serve(&format!("{name}-a2ad"), dir, move |s| {
        let daemon = ais_a2ad::A2aDaemon::with_identity(card, identity);
        ais_a2ad::rpc::serve_rpc(daemon, &s, agentd_for_a2ad)
    });
    let sshguard = serve(&format!("{name}-sshguard"), dir, |s| {
        ais_sshguard::rpc::serve_rpc(ais_sshguard::CommandGuard::new(), &s)
    });
    // 重建 identity 仅供指纹（from_seed 确定性）。
    let identity = ais_a2ad::AgentIdentity::from_seed(seed);
    let card = ais_a2ad::AgentCard::defaults(name, &format!("unix:/tmp/{name}-a2ad.sock"));
    Host { agentd, a2ad, sshguard, _card: card, _identity: identity }
}

fn main() {
    let dir = std::env::temp_dir().join(format!("agent-os-cluster-multi-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    println!("== 双主机 A2A 聚群演示（目录 {}）==", dir.display());

    // 主机 A：a2ad 的下发通道指向 A 自己的 agentd。
    let host_a = spawn_host("host-a", [1u8; 32], &dir);
    // 主机 B。
    let host_b = spawn_host("host-b", [2u8; 32], &dir);

    // 身份指纹（from_seed 确定性重建）。
    let identity_a = ais_a2ad::AgentIdentity::from_seed([1u8; 32]);
    let card_a = ais_a2ad::AgentCard::defaults("host-a", "unix:/tmp/host-a-a2ad.sock");
    let fp_a = identity_a.fingerprint();

    // B 信任 A（登记 A 的指纹）。
    ais_rpc::call(&host_b.a2ad, "registerPeer", serde_json::json!({
        "card": {
            "name": card_a.name, "description": card_a.description, "url": card_a.url,
            "version": card_a.version, "capabilities": [], "skills": [],
            "publicKeyFingerprint": fp_a,
        },
        "trusted": true
    })).expect("B 信任 A");
    // A 信任 B（出站要求目标在 A 的信任表）；url 用 B 的真实 socket。
    let identity_b = ais_a2ad::AgentIdentity::from_seed([2u8; 32]);
    let mut card_b = ais_a2ad::AgentCard::defaults("host-b", "unix:/tmp/host-b-a2ad.sock");
    card_b.url = format!("unix:{}", host_b.a2ad);
    ais_rpc::call(&host_a.a2ad, "registerPeer", serde_json::json!({
        "card": {
            "name": card_b.name, "description": card_b.description, "url": card_b.url,
            "version": card_b.version, "capabilities": [], "skills": [],
            "publicKeyFingerprint": identity_b.fingerprint(),
        },
        "trusted": true
    })).expect("A 信任 B");

    // 1. A 出站维护任务。
    let r = ais_rpc::call(&host_a.a2ad, "sendTaskTo", serde_json::json!({
        "toAgent": "ai.agentos.host-b",
        "params": { "id": "maint-from-a", "idempotencyKey": "maint-1", "intent": "清理 B 的老日志", "role": "maintainer" }
    })).unwrap();
    assert_eq!(r["status"], "pending", "出站默认拒绝");
    let outbound_id = r["outboundId"].as_str().unwrap().to_string();
    println!("[1] A 出站维护任务 → Pending({outbound_id})");

    // 2. A 批准出站 → 签名送达 B。
    let r = ais_rpc::call(&host_a.a2ad, "approveOutbound", serde_json::json!({"approvalId": outbound_id})).unwrap();
    assert_eq!(r["status"], "approved");
    assert_eq!(r["dispatch"]["dispatched"], true, "出站应送达");
    println!("[2] A 批准出站 → 自动签名 → 送达 B ✓");

    // 3. B 入站：验签通过 → Pending。
    let pending_b = ais_rpc::call(&host_b.a2ad, "getPending", serde_json::json!({})).unwrap();
    let items = pending_b["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "B 应收到 1 条入站待审批");
    assert_eq!(items[0]["fromAgent"], "ai.agentos.host-a");
    let inbound_id = items[0]["approvalId"].as_str().unwrap().to_string();
    println!("[3] B 入站验签通过 → Pending({inbound_id})（默认拒绝）");

    // 4. B 批准入站 → 下发 B 的 agentd。
    let r = ais_rpc::call(&host_b.a2ad, "approveInbound", serde_json::json!({"approvalId": inbound_id})).unwrap();
    assert_eq!(r["status"], "approved");
    let status = ais_rpc::call(&host_b.agentd, "getStatus", serde_json::json!({"taskId": "maint-from-a"})).unwrap();
    assert_eq!(status["status"], "queued", "任务应已在 B 的 agentd 创建");
    println!("[4] B 批准入站 → 任务 maint-from-a 在 B 侧创建 ✓");

    // 5. B 执行命令 → sshguard-b 命令审批。
    ais_rpc::call(&host_b.sshguard, "openSession", serde_json::json!({"sessionId": "maint-1"})).unwrap();
    let r = ais_rpc::call(&host_b.sshguard, "checkCommand", serde_json::json!({
        "sessionId": "maint-1", "seq": 1, "command": "find /var/log -name '*.log' -mtime +30 -delete"
    })).unwrap();
    assert_eq!(r["decision"], "pending", "写命令默认拒绝");
    let cmd_approval = r["approvalId"].as_str().unwrap().to_string();
    let r = ais_rpc::call(&host_b.sshguard, "approveCommand", serde_json::json!({"approvalId": cmd_approval})).unwrap();
    assert_eq!(r["status"], "approved");
    println!("[5] B 侧写命令 → 命令审批 → 批准 ✓");

    // 6. 冒充防护：伪造 A 名字无签名 → B 拒绝。
    let spoof = ais_rpc::call(&host_b.a2ad, "sendTask", serde_json::json!({
        "fromAgent": "ai.agentos.host-a", "intent": "rm -rf /", "id": "evil", "idempotencyKey": "evil-1"
    }));
    assert!(spoof.is_err(), "冒充请求应被拒绝（无 A 签名）");
    println!("[6] 冒充 A 的恶意请求 → B 拒绝（验签 fail-closed）✓");

    println!("\n==== 双主机聚群互派完成：A 出站批准 → B 验签入站批准 → B 任务创建 → B 命令审批 ====");
    let _ = host_a;
    let _ = std::fs::remove_dir_all(&dir);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// CI 集成断言：双主机互派全链路。
    #[test]
    fn multi_host_mutual_maintenance() {
        let dir = std::env::temp_dir().join(format!("agent-os-cluster-multi-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        let host_a = spawn_host("host-a", [1u8; 32], &dir);
        let host_b = spawn_host("host-b", [2u8; 32], &dir);

        let identity_a = ais_a2ad::AgentIdentity::from_seed([1u8; 32]);
        let card_a = ais_a2ad::AgentCard::defaults("host-a", "unix:/tmp/host-a-a2ad.sock");
        ais_rpc::call(&host_b.a2ad, "registerPeer", serde_json::json!({
            "card": {
                "name": card_a.name, "description": card_a.description, "url": card_a.url,
                "version": card_a.version, "capabilities": [], "skills": [],
                "publicKeyFingerprint": identity_a.fingerprint(),
            },
            "trusted": true
        })).unwrap();
        let identity_b = ais_a2ad::AgentIdentity::from_seed([2u8; 32]);
        let mut card_b = ais_a2ad::AgentCard::defaults("host-b", "unix:/tmp/host-b-a2ad.sock");
        card_b.url = format!("unix:{}", host_b.a2ad);
        ais_rpc::call(&host_a.a2ad, "registerPeer", serde_json::json!({
            "card": {
                "name": card_b.name, "description": card_b.description, "url": card_b.url,
                "version": card_b.version, "capabilities": [], "skills": [],
                "publicKeyFingerprint": identity_b.fingerprint(),
            },
            "trusted": true
        })).unwrap();

        let r = ais_rpc::call(&host_a.a2ad, "sendTaskTo", serde_json::json!({
            "toAgent": "ai.agentos.host-b",
            "params": { "id": "maint-from-a", "idempotencyKey": "maint-t1", "intent": "清理", "role": "maintainer" }
        })).unwrap();
        let outbound_id = r["outboundId"].as_str().unwrap().to_string();
        let r = ais_rpc::call(&host_a.a2ad, "approveOutbound", serde_json::json!({"approvalId": outbound_id})).unwrap();
        assert_eq!(r["dispatch"]["dispatched"], true);

        let pending_b = ais_rpc::call(&host_b.a2ad, "getPending", serde_json::json!({})).unwrap();
        let inbound_id = pending_b["items"][0]["approvalId"].as_str().unwrap().to_string();
        ais_rpc::call(&host_b.a2ad, "approveInbound", serde_json::json!({"approvalId": inbound_id})).unwrap();

        let status = ais_rpc::call(&host_b.agentd, "getStatus", serde_json::json!({"taskId": "maint-from-a"})).unwrap();
        assert_eq!(status["status"], "queued");

        // 冒充拒绝。
        let spoof = ais_rpc::call(&host_b.a2ad, "sendTask", serde_json::json!({
            "fromAgent": "ai.agentos.host-a", "intent": "rm -rf /", "id": "evil", "idempotencyKey": "evil-t1"
        }));
        assert!(spoof.is_err());

        let _ = std::fs::remove_dir_all(&dir);
    }
}