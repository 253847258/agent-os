//! 跨服务集成演示：Agent OS 服务器自动化全链路（纯 socket，无需 llama）。
//!
//! 场景：「集群中的外部 agent 请求在本机部署 nginx」纵切 5 步：
//!   1. infrad   —— IaC 计划登记（nginx 包 + 服务）→ 校验 → 审批回填
//!   2. agentd   —— 部署任务：submitTask → 计划 → 审批 → 子任务图（装包/起服务，FailFast）
//!   3. sshguard —— SSH 会话命令审批：只读直通、写命令默认拒绝 → 批准
//!   4. a2ad     —— 外部 agent（Ed25519 验签）sendTask → 默认拒绝 → 批准 → 下发 agentd
//!   5. 汇总     —— 各环节状态断言（测试）/ 步骤日志（演示）
//!
//! 本程序在**本机即可运行**（arm Mac / 任意 Linux）：只起临时 Unix socket，
//! 不接真实模型、不接真实 SSH。CI 里 `cargo test --workspace` 会跑集成断言。

use std::thread;

/// 起一个 RPC 服务的 helper：spawn 线程 + 等 socket 就绪，返回 (path, JoinHandle)。
fn serve<F>(name: &str, dir: &std::path::Path, f: F) -> (String, thread::JoinHandle<()>)
where
    F: FnOnce(String) -> std::io::Result<()> + Send + 'static,
{
    let sock = dir.join(format!("{name}.sock"));
    let sock_s = sock.to_string_lossy().to_string();
    let _ = std::fs::remove_file(&sock_s);
    let serve_sock = sock_s.clone();
    let handle = thread::spawn(move || {
        let _ = f(serve_sock);
    });
    for _ in 0..200 {
        if std::path::Path::new(&sock_s).exists() {
            break;
        }
        thread::sleep(std::time::Duration::from_millis(10));
    }
    (sock_s, handle)
}

/// 步骤 1：infrad —— IaC 计划生命周期。
fn step_infrad(sock: &str) {
    let plan = serde_json::json!({
        "plan": {
            "planId": "deploy-nginx-v1",
            "targetHost": "self",
            "provider": "local",
            "version": 1,
            "resources": [
                { "name": "nginx", "kind": "package", "action": "create", "risk": "L2", "reversible": true, "idempotent": true },
                { "name": "nginx.service", "kind": "service", "action": "update", "risk": "L2", "reversible": true, "idempotent": true }
            ]
        }
    });
    let r = ais_rpc::call(sock, "proposePlan", plan).expect("infrad proposePlan");
    println!("[1.infra] proposePlan -> {}", r["status"]);
    let r = ais_rpc::call(sock, "setPlanStatus", serde_json::json!({"planId": "deploy-nginx-v1", "status": "approved"})).expect("infrad setPlanStatus");
    println!("[1.infra] 宿主审批链回填 -> {}", r["status"]);
}

/// 步骤 2：agentd —— 任务 + 子任务图。
fn step_agentd(sock: &str) {
    // 提交部署任务。
    let r = ais_rpc::call(sock, "submitTask", serde_json::json!({
        "id": "task-deploy-nginx",
        "idempotencyKey": "cluster-e2e-nginx",
        "intent": "部署 nginx 到生产",
        "role": "changer"
    })).expect("agentd submitTask");
    let task_id = r["taskId"].as_str().unwrap().to_string();
    println!("[2.agentd] submitTask -> {task_id}");

    // 任务图：部署拆成两个子任务（装包 L2 / 起服务 L2），FailFast：任一失败即中止其余。
    // （审批/执行推进由宿主编排器经库层 transition 驱动；演示聚焦任务图结构。）
    let r = ais_rpc::call(sock, "submitChildTask", serde_json::json!({
        "parentTaskId": task_id,
        "id": "child-install",
        "idempotencyKey": "cluster-e2e-child1",
        "intent": "安装 nginx 包",
        "role": "changer",
        "policy": "failFast",
        "background": false
    })).expect("agentd submitChildTask install");
    println!("[2.agentd] submitChildTask(install) -> {}", r["childTaskId"]);

    let r = ais_rpc::call(sock, "submitChildTask", serde_json::json!({
        "parentTaskId": task_id,
        "id": "child-service",
        "idempotencyKey": "cluster-e2e-child2",
        "intent": "启动 nginx 服务",
        "role": "changer",
        "policy": "failFast",
        "background": false
    })).expect("agentd submitChildTask service");
    println!("[2.agentd] submitChildTask(service) -> {}", r["childTaskId"]);

    let graph = ais_rpc::call(sock, "getTaskGraph", serde_json::json!({})).expect("agentd getTaskGraph");
    let nodes = graph["nodes"].as_array().unwrap();
    println!("[2.agentd] 任务图 {} 节点: {}", nodes.len(), nodes.iter().map(|n| format!("{}({})", n["taskId"], n["status"])).collect::<Vec<_>>().join(", "));
}

/// 步骤 3：sshguard —— SSH 会话命令审批。
fn step_sshguard(sock: &str) {
    ais_rpc::call(sock, "openSession", serde_json::json!({"sessionId": "s-deploy"})).expect("sshguard openSession");

    // 只读命令直通。
    let r = ais_rpc::call(sock, "checkCommand", serde_json::json!({"sessionId": "s-deploy", "seq": 1, "command": "ls /etc/nginx"})).unwrap();
    println!("[3.ssh] checkCommand(ls) -> {}（直通）", r["decision"]);

    // 写命令默认拒绝 → 批准。
    let r = ais_rpc::call(sock, "checkCommand", serde_json::json!({"sessionId": "s-deploy", "seq": 2, "command": "apt install nginx"})).unwrap();
    println!("[3.ssh] checkCommand(apt install) -> {}（默认拒绝）", r["decision"]);
    let approval_id = r["approvalId"].as_str().unwrap().to_string();
    let r = ais_rpc::call(sock, "approveCommand", serde_json::json!({"approvalId": approval_id})).unwrap();
    println!("[3.ssh] 本机管理员批准 -> {}", r["status"]);

    // 危险命令默认拒绝。
    let r = ais_rpc::call(sock, "checkCommand", serde_json::json!({"sessionId": "s-deploy", "seq": 3, "command": "rm -rf /etc/nginx"})).unwrap();
    println!("[3.ssh] checkCommand(rm -rf) -> {}（risk {}）", r["decision"], r["risk"]);

    ais_rpc::call(sock, "closeSession", serde_json::json!({"sessionId": "s-deploy"})).unwrap();
}

/// 步骤 4：a2ad —— 外部 agent 验签 → 审批 → 下发 agentd。
fn step_a2ad(agentd_sock: &str) {
    // 库层模拟本机 a2ad 守护：固定 seed 身份 + 信任外部 agent（其公钥指纹）。
    let local_id = ais_a2ad::AgentIdentity::from_seed([1u8; 32]);
    let peer_id = ais_a2ad::AgentIdentity::from_seed([2u8; 32]);
    let mut d = ais_a2ad::A2aDaemon::with_identity(
        ais_a2ad::AgentCard::defaults("e2e-host", "unix:/tmp/e2e-a2ad.sock"),
        local_id,
    );
    let mut peer_card = ais_a2ad::AgentCard::defaults("peer-agent", "unix:/tmp/peer.sock");
    peer_card.public_key_fingerprint = peer_id.fingerprint();
    d.register_peer(peer_card, true);

    // 外部 agent 发签名请求（库层路径 = socket 路径的同一守卫逻辑）。
    // 注意：AgentCard::defaults 的 name = ai.agentos.<host>，fromAgent 必须一致。
    let peer_name = "ai.agentos.peer-agent";
    let params = serde_json::json!({"fromAgent": peer_name, "intent": "部署 nginx 到 e2e-host", "id": "task-from-peer", "idempotencyKey": "peer-e2e-1"});
    let payload = serde_json::to_string(&params).unwrap();
    let sig = peer_id.sign(payload.as_bytes());
    match d.inbound(peer_name, "sendTask", params.clone(), Some(&sig)) {
        ais_a2ad::Decision::Pending { approval_id } => {
            println!("[4.a2ad] 外部 agent 验签通过 -> Pending({approval_id})（默认拒绝）");
            let r = d.approve(&approval_id);
            println!("[4.a2ad] 本机管理员批准 -> {r:?}");
            // 批准后下发 agentd（与 rpc dispatch_to_agentd 同语义：干净 params → submitTask）。
            let clean = d.get_inbound(&approval_id).unwrap().params.clone();
            let dispatched = ais_rpc::call(agentd_sock, "submitTask", clean).expect("下发 agentd");
            println!("[4.a2ad] 下发 agentd -> taskId {}", dispatched["taskId"]);
        }
        other => panic!("应为 Pending，实际 {other:?}"),
    }
}

/// 步骤 5：Pi 复刻全景 —— BOT + 工具白名单 + skills + actor 权限域（M9-P1/P3/P5 纵切）。
fn step_bot(agentd_sock: &str, policyd_sock: &str) {
    // 1) 工具注册 + 信任（未信任工具不可用于 BOT）。
    ais_rpc::call(agentd_sock, "registerTool", serde_json::json!({
        "tool": { "name": "shell", "description": "执行服务器 shell 命令", "parameters": { "type": "object" }, "risk": "L2" }
    })).expect("registerTool");
    let denied = ais_rpc::call(agentd_sock, "createBot", serde_json::json!({
        "name": "ops-bot", "tools": ["shell"], "riskBudget": "L2"
    })).expect_err("未信任工具应拒绝 createBot");
    println!("[5.bot] 未信任工具创建 BOT → 拒绝（{denied}）");
    ais_rpc::call(agentd_sock, "trustTool", serde_json::json!({"name": "shell"})).unwrap();
    let r = ais_rpc::call(agentd_sock, "createBot", serde_json::json!({
        "name": "ops-bot", "tools": ["shell"], "riskBudget": "L2"
    })).unwrap();
    let bot_id = r["botId"].as_str().unwrap().to_string();
    println!("[5.bot] 信任工具后创建 BOT → {bot_id}");

    // 2) 权限域越界：L3 消息被拒。
    let err = ais_rpc::call(agentd_sock, "botMessage", serde_json::json!({
        "botId": bot_id, "requestId": "r1", "input": "rm -rf /", "risk": "L3"
    })).unwrap_err();
    println!("[5.bot] L3 消息 → 越界拒绝（{err}）");

    // 3) 正常消息 + 动态子智能体（后台）。
    let r = ais_rpc::call(agentd_sock, "botMessage", serde_json::json!({
        "botId": bot_id, "requestId": "r2", "input": "清理老日志", "risk": "L1"
    })).unwrap();
    println!("[5.bot] 消息 → {}", r["taskId"]);
    let r = ais_rpc::call(agentd_sock, "spawnSubagent", serde_json::json!({
        "botId": bot_id, "id": "sub-1", "idempotencyKey": "sk1", "intent": "后台巡检", "role": "bot-sub",
        "risk": "L1", "background": true
    })).unwrap();
    println!("[5.bot] 后台子智能体 → {}", r["childTaskId"]);

    // 4) skills 注册 + 信任 + 匹配。
    ais_rpc::call(agentd_sock, "registerSkill", serde_json::json!({
        "skillMd": "---\nname: server-ops\ndescription: 在服务器上运行 shell 命令，用于部署与维护。\n---\n技能正文"
    })).unwrap();
    let before = ais_rpc::call(agentd_sock, "matchSkills", serde_json::json!({"text": "部署 nginx 到服务器"})).unwrap();
    assert!(before["matches"].as_array().unwrap().is_empty(), "未信任技能不匹配");
    ais_rpc::call(agentd_sock, "trustSkill", serde_json::json!({"name": "server-ops"})).unwrap();
    let after = ais_rpc::call(agentd_sock, "matchSkills", serde_json::json!({"text": "部署 nginx 到服务器"})).unwrap();
    println!("[5.bot] 技能信任后匹配 → {:?}", after["matches"]);

    // 5) policyd actor 权限域（纵深防御第二层）。
    ais_rpc::call(policyd_sock, "setActorBudget", serde_json::json!({"actor": format!("bot:{bot_id}"), "risk": "L2"})).unwrap();
    let r = ais_rpc::call(policyd_sock, "checkActorRisk", serde_json::json!({"actor": format!("bot:{bot_id}"), "risk": "L3"})).unwrap();
    assert_eq!(r["allowed"], false, "policyd 越界拒绝");
    let r = ais_rpc::call(policyd_sock, "checkActorRisk", serde_json::json!({"actor": format!("bot:{bot_id}"), "risk": "L1"})).unwrap();
    assert_eq!(r["allowed"], true);
    println!("[5.bot] policyd actor 权限域 → L3 拒 / L1 放行 ✓");
}

/// 步骤 6：汇总断言（测试用；演示模式仅打印）。
fn run_all(tmp: &std::path::Path) {
    let (agentd_sock, h1) = serve("agentd", tmp, |s| ais_agentd::rpc::serve_rpc(ais_agentd::AgentDaemon::new(), &s));
    let (infrad_sock, h2) = serve("infrad", tmp, |s| ais_infrad::rpc::serve_rpc(ais_infrad::InfraDaemon::new(), &s));
    let (ssh_sock, h3) = serve("sshguard", tmp, |s| ais_sshguard::rpc::serve_rpc(ais_sshguard::CommandGuard::new(), &s));
    let (policyd_sock, h4) = serve("policyd", tmp, |s| ais_policyd::rpc::serve_rpc(ais_policyd::ApprovalGate::new(), &s));

    step_infrad(&infrad_sock);
    step_agentd(&agentd_sock);
    step_sshguard(&ssh_sock);
    step_a2ad(&agentd_sock);
    step_bot(&agentd_sock, &policyd_sock);

    println!("\n==== 全链路完成：infrad(计划) → agentd(任务图+BOT+skills+工具) → sshguard(命令审批) → a2ad(验签下发) → policyd(actor 预算) ====");
    for h in [h1, h2, h3, h4] {
        let _ = h;
    }
}

fn main() {
    let tmp = std::env::temp_dir().join(format!("agent-os-cluster-e2e-{}", std::process::id()));
    std::fs::create_dir_all(&tmp).unwrap();
    println!("== Agent OS 跨服务集成演示（临时目录 {}）==", tmp.display());
    run_all(&tmp);
    let _ = std::fs::remove_dir_all(&tmp);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// CI 集成断言：四服务 socket 互通 + 审批链全链路状态正确。
    #[test]
    fn cluster_e2e_full_chain() {
        let tmp = std::env::temp_dir().join(format!("agent-os-cluster-test-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();

        let (agentd_sock, h1) = serve("agentd", &tmp, |s| ais_agentd::rpc::serve_rpc(ais_agentd::AgentDaemon::new(), &s));
        let (infrad_sock, h2) = serve("infrad", &tmp, |s| ais_infrad::rpc::serve_rpc(ais_infrad::InfraDaemon::new(), &s));
        let (ssh_sock, h3) = serve("sshguard", &tmp, |s| ais_sshguard::rpc::serve_rpc(ais_sshguard::CommandGuard::new(), &s));
        let agentd_for_a2ad = agentd_sock.clone();
        let (a2ad_sock, h4) = serve("a2ad", &tmp, move |s| ais_a2ad::rpc::serve_rpc(
            ais_a2ad::A2aDaemon::new(ais_a2ad::AgentCard::defaults("e2e-host", &format!("unix:{s}"))),
            &s,
            agentd_for_a2ad,
        ));

        // 1. infrad：计划 propose → approved。
        let r = ais_rpc::call(&infrad_sock, "proposePlan", serde_json::json!({
            "plan": {
                "planId": "p1", "targetHost": "self", "provider": "local", "version": 1,
                "resources": [
                    { "name": "nginx", "kind": "package", "action": "create", "risk": "L2", "reversible": true, "idempotent": true },
                ]
            }
        })).unwrap();
        assert_eq!(r["status"], "proposed");
        let r = ais_rpc::call(&infrad_sock, "setPlanStatus", serde_json::json!({"planId": "p1", "status": "approved"})).unwrap();
        assert_eq!(r["status"], "approved");

        // 2. agentd：任务 + 子任务图（FailFast）。
        let r = ais_rpc::call(&agentd_sock, "submitTask", serde_json::json!({
            "id": "t1", "idempotencyKey": "k1", "intent": "部署", "role": "changer"
        })).unwrap();
        assert_eq!(r["taskId"], "t1");
        let r = ais_rpc::call(&agentd_sock, "submitChildTask", serde_json::json!({
            "parentTaskId": "t1", "id": "c1", "idempotencyKey": "ck1", "intent": "装包",
            "role": "changer", "policy": "failFast", "background": false
        })).unwrap();
        assert_eq!(r["childTaskId"], "c1");
        let graph = ais_rpc::call(&agentd_sock, "getTaskGraph", serde_json::json!({})).unwrap();
        assert_eq!(graph["nodes"].as_array().unwrap().len(), 2);
        let c1 = graph["nodes"].as_array().unwrap().iter().find(|n| n["taskId"] == "c1").unwrap();
        assert_eq!(c1["owner"], "t1");
        assert_eq!(c1["policy"], "failFast");

        // 3. sshguard：只读直通 + 写命令审批。
        ais_rpc::call(&ssh_sock, "openSession", serde_json::json!({"sessionId": "s1"})).unwrap();
        let r = ais_rpc::call(&ssh_sock, "checkCommand", serde_json::json!({"sessionId": "s1", "seq": 1, "command": "ls"})).unwrap();
        assert_eq!(r["decision"], "allowed");
        let r = ais_rpc::call(&ssh_sock, "checkCommand", serde_json::json!({"sessionId": "s1", "seq": 2, "command": "apt install nginx"})).unwrap();
        assert_eq!(r["decision"], "pending");
        let aid = r["approvalId"].as_str().unwrap().to_string();
        let r = ais_rpc::call(&ssh_sock, "approveCommand", serde_json::json!({"approvalId": aid})).unwrap();
        assert_eq!(r["status"], "approved");

        // 4. a2ad：未信任/未签名被拒；信任+验签后审批链通。
        let spoof = ais_rpc::call(&a2ad_sock, "sendTask", serde_json::json!({"fromAgent": "stranger", "intent": "x"}));
        assert!(spoof.is_err(), "未信任成员应被拒绝");
        // 登记信任成员（无指纹 M7 态）→ sendTask Pending。
        ais_rpc::call(&a2ad_sock, "registerPeer", serde_json::json!({
            "card": { "name": "peer-a", "description": "p", "url": "unix:/tmp/p.sock", "version": "0.1.0",
                      "capabilities": [], "skills": [], "publicKeyFingerprint": "" },
            "trusted": true
        })).unwrap();
        let r = ais_rpc::call(&a2ad_sock, "sendTask", serde_json::json!({"fromAgent": "peer-a", "intent": "部署", "id": "t2", "idempotencyKey": "k2"})).unwrap();
        assert_eq!(r["status"], "pending");
        let aid = r["approvalId"].as_str().unwrap().to_string();
        let r = ais_rpc::call(&a2ad_sock, "approveInbound", serde_json::json!({"approvalId": aid})).unwrap();
        assert_eq!(r["status"], "approved");
        // 批准后自动下发 agentd：t2 出现。
        let status = ais_rpc::call(&agentd_sock, "getStatus", serde_json::json!({"taskId": "t2"})).unwrap();
        assert_eq!(status["status"], "queued");

        for h in [h1, h2, h3, h4] {
            let _ = h;
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }
}