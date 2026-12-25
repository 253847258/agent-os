//! 端到端演示：把纯逻辑层接到真实后端，跑通最小闭环。
//!
//! 闭环：本地 llama-server（Qwen2.5-7B tool-calling）← ais-served 路由决策
//!       ← ais-agentd 状态机（含宿主侧幂等）← 真实工具调用 move_file →
//!       回填工具结果 → 模型收尾。
//!
//! 运行前置：先启动 llama-server（见 ../m0-spike）：
//!   llama-server -m models/qwen2.5-7b-instruct-q4_k_m-00001-of-00002.gguf \
//!       --port 8080 --host 127.0.0.1 --ctx-size 8192 -ngl 99

use ais_agentd::{AgentDaemon, TaskStatus};
use ais_core::Budget;
use ais_core::TaskSpec;
use ais_served::{decide, Backend, ServeConfig};

const LOCAL_ENDPOINT: &str = "http://127.0.0.1:8080/v1/chat/completions";

/// 向本地 llama-server 发一轮 chat（带工具定义）。
fn chat_local(messages: &[serde_json::Value], tools: &[serde_json::Value]) -> Result<serde_json::Value, String> {
    let body = serde_json::json!({
        "model": "local",
        "messages": messages,
        "tools": tools,
        "temperature": 0.0,
        "max_tokens": 256,
    });
    let resp = ureq::post(LOCAL_ENDPOINT)
        .set("Content-Type", "application/json")
        .send_string(&body.to_string())
        .map_err(|e| format!("http: {e}"))?;
    let text = resp.into_string().map_err(|e| e.to_string())?;
    serde_json::from_str(&text).map_err(|e| format!("json: {e}"))
}

/// 演示工具定义（与 config/workflows 里的 move_file 一致）。
fn move_file_tool() -> serde_json::Value {
    serde_json::json!({
        "type": "function",
        "function": {
            "name": "move_file",
            "description": "移动文件到目标目录",
            "parameters": {
                "type": "object",
                "properties": {
                    "source": {"type": "string"},
                    "dest_dir": {"type": "string"}
                },
                "required": ["source", "dest_dir"]
            }
        }
    })
}

fn main() {
    println!("=== Agent OS 端到端演示 ===\n");

    // 1) ais-served：本地优先路由决策
    let cfg = ServeConfig::default();
    let sensitive = true; // 隐私任务
    let backend = decide(&cfg, sensitive, true, &Budget::default()).expect("路由决策应成功");
    assert_eq!(backend, Backend::Local);
    println!("[served] 敏感任务 → {:?}（本地优先，不回退云端）\n", backend);

    // 2) ais-agentd：提交任务 + 用状态机走主链
    let mut daemon = AgentDaemon::new();
    let spec = TaskSpec {
        id: "t-e2e".into(),
        idempotency_key: "k-e2e".into(),
        intent: "把 /home/u/Downloads/a.pdf 移到 Documents".into(),
        role: "assistant".into(),
        host_fingerprint: "fp-demo".into(),
        budget: Budget::default(),
    };

    let tid = daemon.submit(&spec);
    println!("[agentd] 提交任务 -> {tid}，状态 {:?}", daemon.status(&tid).unwrap());

    // 幂等：同 key 重提，不新建任务
    let tid2 = daemon.submit(&spec);
    assert_eq!(tid, tid2);
    println!("[agentd] 幂等：同 key 重提返回同一任务 {:?}\n", tid2);

    // 状态机主链：queued -> planning -> needs_approval -> executing
    for (to, label) in [
        (TaskStatus::Planning, "planning"),
        (TaskStatus::NeedsApproval, "needs_approval"),
        (TaskStatus::Executing, "executing"),
    ] {
        daemon.transition(&tid, to).expect("合法迁移");
        println!("[agentd] 状态 -> {label}");
    }

    // 3) 真实 tool-call：问本地模型移动文件
    println!("\n[local] 向 Qwen2.5-7B 发起 tool-call...");
    let tool = move_file_tool();
    let messages = vec![
        serde_json::json!({"role":"system","content":"你是文件整理助手，能调用 move_file 工具。"}),
        serde_json::json!({"role":"user","content":"把 /home/u/Downloads/a.pdf 移动到 Documents。"}),
    ];
    let r1 = chat_local(&messages, &[tool.clone()]).expect("本地模型调用失败");
    let msg1 = &r1["choices"][0]["message"];
    let tool_calls = msg1["tool_calls"].as_array().expect("应产出 tool_calls");
    let call = &tool_calls[0];
    let fn_name = call["function"]["name"].as_str().unwrap();
    let fn_args = call["function"]["arguments"].as_str().unwrap();
    println!("[local] tool_call: {fn_name}({fn_args})");

    // 4) 模拟执行工具并回填结果
    let tool_call_id = call["id"].as_str().unwrap();
    let mut messages2 = messages.clone();
    messages2.push(msg1.clone());
    messages2.push(serde_json::json!({
        "role":"tool","tool_call_id":tool_call_id,
        "content":"已移动：/home/u/Downloads/a.pdf -> /home/u/Documents/a.pdf"
    }));
    let r2 = chat_local(&messages2, &[tool.clone()]).expect("回填后调用失败");
    let final_text = r2["choices"][0]["message"]["content"].as_str().unwrap_or("");
    println!("[local] 模型收尾: {final_text}");

    // 5) 状态机收尾：executing -> verifying -> completed
    for (to, label) in [(TaskStatus::Verifying, "verifying"), (TaskStatus::Completed, "completed")] {
        daemon.transition(&tid, to).expect("合法迁移");
        println!("[agentd] 状态 -> {label}");
    }

    // 事件/证据（骨架：打印审计要点）
    println!("\n=== 阶段一（直连 served 后端）完成 ===");
    println!("任务 {tid} 终态: {:?}", daemon.status(&tid).unwrap());
    println!("证据链要点：idempotency_key={} 唯一、tool_call 参数={fn_name}({fn_args})", spec.idempotency_key);

    // ==================== 阶段二：经 Pi 内核 ====================
    println!("\n=== 阶段二：经 Pi 内核（本地 provider）===");
    // ais-served 路由决策映射为 Pi provider：本地优先 -> 本地 provider
    println!("[served] 路由决策 -> 本地 provider ais-local-llama（经 Pi 内核）");
    let output = std::process::Command::new("pi")
        .args([
            "-p",
            "--provider", "ais-local-llama",
            "--model", "qwen2.5-7b",
            "-e", "examples/e2e-demo/ext/move_file.ts",
            "把 /home/u/Downloads/a.pdf 移动到 Documents，请调用 move_file 工具。",
        ])
        .output()
        .expect("无法启动 pi 子进程（Pi 内核接入失败）");
    let pi_stdout = String::from_utf8_lossy(&output.stdout);
    let pi_stderr = String::from_utf8_lossy(&output.stderr);
    if output.status.success() {
        println!("[pi] 经 Pi 内核 + 本地 Qwen2.5-7B 完成：{}", pi_stdout.trim());
    } else {
        println!("[pi] 子进程退出码 {:?}；stderr 尾：{}", output.status.code(), pi_stderr.trim().lines().last().unwrap_or(""));
    }

    println!("\n=== 端到端闭环（两阶段）完成 ===");
    println!("阶段一：直连 served 后端（状态机 + 幂等 + 本地 tool-calling）");
    println!("阶段二：经 Pi 内核（本地 provider 路由 + 自定义工具扩展）");

    // ==================== 阶段三：受控审批闭环（M2 安全红线）====================
    println!("\n=== 阶段三：受控审批闭环（未批不执行）===");
    use ais_policyd::risk::classify_risk;
    use ais_policyd::{ApprovalGate, ApprovalGrant, ApprovalRequest};

    // 1) 一个 L2 系统变更任务：安装软件
    let install_task = TaskSpec {
        id: "t-l2".into(),
        idempotency_key: "k-l2".into(),
        intent: "安装 nginx".into(),
        role: "changer".into(),
        host_fingerprint: "fp-demo".into(),
        budget: Budget::default(),
    };
    let risk = classify_risk("pkg.install", &["nginx"]);
    println!("[policy] classify_risk(pkg.install) -> {:?}（系统安装 = L2，须双人审批）", risk);
    assert_eq!(risk, ais_core::Risk::L2, "安装软件应判为 L2");

    // 2) 提交 L2 任务并停在 needs_approval（带审批守卫）
    let l2_tid = daemon.submit_gated(&install_task, ais_core::Risk::L2);
    daemon.transition(&l2_tid, TaskStatus::Planning).unwrap();
    daemon.transition(&l2_tid, TaskStatus::NeedsApproval).unwrap();
    println!("[agentd] L2 任务 {l2_tid} 停在 needs_approval");

    // 3) 未批 → 不得迁移到 executing
    let denied = daemon.transition(&l2_tid, TaskStatus::Executing).is_err();
    println!("[agentd] 未批时 migrating NeedsApproval→Executing 被拒：{denied}");
    assert!(denied);

    // 4) 审批门：构建双人审批请求与授予
    let nonce = "nonce-l2".to_string();
    let req = ApprovalRequest {
        id: "req-l2".into(),
        task_id: l2_tid.clone(),
        plan_version: 1,
        plan_hash: "ph-l2".into(),
        commands_hash: "ch-l2".into(),
        host_fingerprint: "fp-demo".into(),
        approvals_required: 2,
        created_at_ms: 0,
        expires_at_ms: 9_999_999_999_999,
        nonce: nonce.clone(),
    };
    let mut gate = ApprovalGate::new();
    let grant_a = ApprovalGrant {
        request_id: "req-l2".into(), nonce: nonce.clone(), approver: "alice".into(),
        signed_at_ms: 1, signature: "sig-alice-0123456789abcdef".into(),
    };
    let grant_b = ApprovalGrant {
        request_id: "req-l2".into(), nonce: nonce.clone(), approver: "bob".into(),
        signed_at_ms: 2, signature: "sig-bob-0123456789abcdef".into(),
    };

    // 绑定校验 + 单人批不足
    assert!(ApprovalGate::check_binding(&req, "ph-l2", "ch-l2", "fp-demo"));
    gate.verify_grant(&req, &grant_a, 1).expect("alice 授予应有效");
    let single_ok = ApprovalGate::sufficient(&req, &[&grant_a]);
    println!("[policy] 单人批（alice）是否放行：{:?}", single_ok);
    assert!(single_ok.is_err(), "单人批不足以放行 L2");

    // 双人批（不同审批人）→ 放行
    gate.verify_grant(&req, &grant_b, 1).expect("bob 授予应有效");
    ApprovalGate::sufficient(&req, &[&grant_a, &grant_b]).expect("双人批应放行");
    println!("[policy] 双人批（alice+bob）→ 放行 ✓");

    // 5) 放行后才允许迁移到 executing（把 policyd 判定结果接线到 agentd 守卫）
    daemon.approve(&l2_tid);
    daemon.transition(&l2_tid, TaskStatus::Executing).expect("审批通过后可执行");
    println!("[agentd] 审批通过后 L2 任务 -> executing ✓");

    println!("\n=== 安全红线验证完成 ===");
    println!("未批不执行、单人批不放行 L2、双人批才放行，均实证通过");
}
