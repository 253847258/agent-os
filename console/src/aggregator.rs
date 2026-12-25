//! 五源审批聚合（M9-P5，Pi BOT 控制台「审批中心」的数据层）。
//!
//! 把 5 个服务的待审批项归一化为统一视图（设计定稿 §2.4 的纯逻辑实现）：
//! - agentd：getTaskGraph 中 needs_approval 节点（任务级审批）；
//! - sshguard：getPending（命令级审批）；
//! - a2ad：getPending + getOutboundPending（通信级审批，入站/出站双闸）；
//! - infrad：getPendingPlans（IaC 计划审批）；
//! - alertd：getPendingHeals（自愈动作审批）。
//!
//! 聚合结果按风险降序（L3 最上）；L2+ 标注双人审批（needs_dual）。
//! 容错：单服务不可达时跳过该源（聚合不因一个服务故障整体失败）。

use serde::Serialize;

/// 审批来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ApprovalSource {
    Agentd,
    Sshguard,
    A2adInbound,
    A2adOutbound,
    Infrad,
    Alertd,
}

impl ApprovalSource {
    pub fn as_str(&self) -> &'static str {
        match self {
            ApprovalSource::Agentd => "agentd",
            ApprovalSource::Sshguard => "sshguard",
            ApprovalSource::A2adInbound => "a2ad-inbound",
            ApprovalSource::A2adOutbound => "a2ad-outbound",
            ApprovalSource::Infrad => "infrad",
            ApprovalSource::Alertd => "alertd",
        }
    }
}

/// 归一化审批项。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnifiedApproval {
    pub source: ApprovalSource,
    /// 源内审批 id（批准/驳回操作的句柄）。
    pub approval_id: String,
    pub summary: String,
    /// 风险等级字符串（L0-L3）。
    pub risk: String,
    /// L2+ 需双人审批。
    pub needs_dual: bool,
}

/// 各服务 socket 路径（由环境变量/配置填充）。
#[derive(Debug, Clone)]
pub struct Aggregator {
    pub agentd: String,
    pub sshguard: String,
    pub a2ad: String,
    pub infrad: String,
    pub alertd: String,
}

impl Default for Aggregator {
    fn default() -> Self {
        Aggregator {
            agentd: "/run/ais/agentd.sock".into(),
            sshguard: "/run/ais/sshguard.sock".into(),
            a2ad: "/run/ais/a2ad.sock".into(),
            infrad: "/run/ais/infrad.sock".into(),
            alertd: "/run/ais/alertd.sock".into(),
        }
    }
}

fn risk_level(s: &str) -> u32 {
    match s {
        "L0" => 0,
        "L1" => 1,
        "L2" => 2,
        "L3" => 3,
        _ => 0,
    }
}

impl Aggregator {
    /// 聚合五源待审批项，按风险降序（同级按来源稳定序）。
    pub fn collect(&self) -> Vec<UnifiedApproval> {
        let mut items = Vec::new();
        items.extend(self.collect_agentd());
        items.extend(self.collect_sshguard());
        items.extend(self.collect_a2ad());
        items.extend(self.collect_infrad());
        items.extend(self.collect_alertd());
        items.sort_by(|a, b| risk_level(&b.risk).cmp(&risk_level(&a.risk)).then(a.approval_id.cmp(&b.approval_id)));
        items
    }

    /// agentd：任务图中 needs_approval 节点。
    fn collect_agentd(&self) -> Vec<UnifiedApproval> {
        let mut out = Vec::new();
        if let Ok(r) = ais_rpc::call(&self.agentd, "getTaskGraph", serde_json::json!({})) {
            if let Some(nodes) = r.get("nodes").and_then(|v| v.as_array()) {
                for n in nodes {
                    if n.get("status").and_then(|v| v.as_str()) == Some("needs_approval") {
                        out.push(UnifiedApproval {
                            source: ApprovalSource::Agentd,
                            approval_id: n["taskId"].as_str().unwrap_or("?").to_string(),
                            summary: format!("任务待审批：{}", n["taskId"].as_str().unwrap_or("?")),
                            risk: "L2".into(),
                            needs_dual: true,
                        });
                    }
                }
            }
        }
        out
    }

    /// sshguard：命令级待审批。
    fn collect_sshguard(&self) -> Vec<UnifiedApproval> {
        let mut out = Vec::new();
        if let Ok(r) = ais_rpc::call(&self.sshguard, "getPending", serde_json::json!({})) {
            if let Some(items) = r.get("items").and_then(|v| v.as_array()) {
                for it in items {
                    let risk = it["risk"].as_str().unwrap_or("L1").to_string();
                    out.push(UnifiedApproval {
                        source: ApprovalSource::Sshguard,
                        approval_id: it["approvalId"].as_str().unwrap_or("?").to_string(),
                        summary: format!("命令：{}", it["command"].as_str().unwrap_or("?")),
                        needs_dual: risk_level(&risk) >= 2,
                        risk,
                    });
                }
            }
        }
        out
    }

    /// a2ad：入站 + 出站双闸。
    fn collect_a2ad(&self) -> Vec<UnifiedApproval> {
        let mut out = Vec::new();
        for (method, source) in [
            ("getPending", ApprovalSource::A2adInbound),
            ("getOutboundPending", ApprovalSource::A2adOutbound),
        ] {
            if let Ok(r) = ais_rpc::call(&self.a2ad, method, serde_json::json!({})) {
                if let Some(items) = r.get("items").and_then(|v| v.as_array()) {
                    for it in items {
                        let key = if source == ApprovalSource::A2adInbound { "approvalId" } else { "outboundId" };
                        out.push(UnifiedApproval {
                            source,
                            approval_id: it[key].as_str().unwrap_or("?").to_string(),
                            summary: format!(
                                "{}：{}",
                                if source == ApprovalSource::A2adInbound { "入站" } else { "出站" },
                                it.get("fromAgent").or_else(|| it.get("toAgent")).and_then(|v| v.as_str()).unwrap_or("?")
                            ),
                            risk: "L2".into(),
                            needs_dual: true,
                        });
                    }
                }
            }
        }
        out
    }

    /// infrad：IaC 计划待审批。
    fn collect_infrad(&self) -> Vec<UnifiedApproval> {
        let mut out = Vec::new();
        if let Ok(r) = ais_rpc::call(&self.infrad, "getPendingPlans", serde_json::json!({})) {
            if let Some(items) = r.get("items").and_then(|v| v.as_array()) {
                for it in items {
                    // 风险峰值 = 资源风险最大值。
                    let mut peak = 0u32;
                    if let Some(resources) = it["resources"].as_array() {
                        for res in resources {
                            peak = peak.max(risk_level(res["risk"].as_str().unwrap_or("L0")));
                        }
                    }
                    let risk = match peak {
                        0 => "L0", 1 => "L1", 2 => "L2", _ => "L3",
                    };
                    out.push(UnifiedApproval {
                        source: ApprovalSource::Infrad,
                        approval_id: it["planId"].as_str().unwrap_or("?").to_string(),
                        summary: format!("IaC 计划：{}（{} 资源）", it["planId"].as_str().unwrap_or("?"), it["resources"].as_array().map(|a| a.len()).unwrap_or(0)),
                        needs_dual: peak >= 2,
                        risk: risk.into(),
                    });
                }
            }
        }
        out
    }

    /// alertd：自愈动作待审批。
    fn collect_alertd(&self) -> Vec<UnifiedApproval> {
        let mut out = Vec::new();
        if let Ok(r) = ais_rpc::call(&self.alertd, "getPendingHeals", serde_json::json!({})) {
            if let Some(items) = r.get("items").and_then(|v| v.as_array()) {
                for it in items {
                    let risk = it["risk"].as_str().unwrap_or("L1").to_string();
                    out.push(UnifiedApproval {
                        source: ApprovalSource::Alertd,
                        approval_id: it["approvalId"].as_str().unwrap_or("?").to_string(),
                        summary: format!("自愈：{}", it["description"].as_str().unwrap_or("?")),
                        needs_dual: risk_level(&risk) >= 2,
                        risk,
                    });
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 起一个 RPC 服务 helper。
    fn serve<F>(name: &str, dir: &std::path::Path, f: F) -> String
    where
        F: FnOnce(String) -> std::io::Result<()> + Send + 'static,
    {
        let sock = dir.join(format!("{name}.sock"));
        let sock_s = sock.to_string_lossy().to_string();
        let _ = std::fs::remove_file(&sock_s);
        let serve_sock = sock_s.clone();
        std::thread::spawn(move || {
            let _ = f(serve_sock);
        });
        for _ in 0..200 {
            if std::os::unix::net::UnixStream::connect(&sock_s).is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        sock_s
    }

    #[test]
    fn collect_aggregates_five_sources_sorted_by_risk() {
        let dir = std::env::temp_dir().join(format!("ais-agg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();

        let sshguard = serve("sshguard", &dir, |s| {
            ais_sshguard::rpc::serve_rpc(ais_sshguard::CommandGuard::new(), &s)
        });
        let a2ad = serve("a2ad", &dir, |s| {
            ais_a2ad::rpc::serve_rpc(
                ais_a2ad::A2aDaemon::new(ais_a2ad::AgentCard::defaults("agg-host", &format!("unix:{s}"))),
                &s,
                String::new(),
            )
        });
        let infrad = serve("infrad", &dir, |s| {
            ais_infrad::rpc::serve_rpc(ais_infrad::InfraDaemon::new(), &s)
        });
        let alertd = serve("alertd", &dir, |s| {
            ais_alertd::rpc::serve_rpc(ais_alertd::AlertDaemon::new(), &s)
        });
        let agentd = serve("agentd", &dir, |s| {
            ais_agentd::rpc::serve_rpc(ais_agentd::AgentDaemon::new(), &s)
        });

        // 各源注入一条待审批。
        ais_rpc::call(&sshguard, "openSession", serde_json::json!({"sessionId": "s1"})).unwrap();
        ais_rpc::call(&sshguard, "checkCommand", serde_json::json!({"sessionId": "s1", "seq": 1, "command": "rm -rf /x"})).unwrap(); // L3
        ais_rpc::call(&a2ad, "registerPeer", serde_json::json!({
            "card": { "name": "peer-a", "description": "p", "url": "unix:/tmp/p", "version": "0.1.0",
                      "capabilities": [], "skills": [], "publicKeyFingerprint": "" },
            "trusted": true
        })).unwrap();
        ais_rpc::call(&a2ad, "sendTask", serde_json::json!({"fromAgent": "peer-a", "intent": "部署"})).unwrap();
        ais_rpc::call(&infrad, "proposePlan", serde_json::json!({
            "plan": { "planId": "p1", "targetHost": "self", "provider": "local", "version": 1,
                      "resources": [{ "name": "nginx", "kind": "package", "action": "create", "risk": "L2", "reversible": true, "idempotent": true }] }
        })).unwrap();
        ais_rpc::call(&alertd, "reportAlert", serde_json::json!({"source": "prom", "metric": "m1", "severity": "warning", "message": "x"})).unwrap();
        let alert = ais_rpc::call(&alertd, "getAlerts", serde_json::json!({})).unwrap();
        let alert_id = alert["items"][0]["alertId"].as_str().unwrap().to_string();
        ais_rpc::call(&alertd, "proposeHeal", serde_json::json!({"approvalId": "h1", "alertId": alert_id, "description": "清理", "risk": "L1"})).unwrap();

        let agg = Aggregator {
            agentd: agentd.clone(),
            sshguard: sshguard.clone(),
            a2ad: a2ad.clone(),
            infrad: infrad.clone(),
            alertd: alertd.clone(),
        };
        let items = agg.collect();
        // 4 源有 pending（agentd 无 needs_approval 任务）。
        assert_eq!(items.len(), 4, "sshguard+a2ad+infrad+alertd = 4");
        // 风险降序：L3（rm -rf）最上。
        assert_eq!(items[0].source, ApprovalSource::Sshguard);
        assert_eq!(items[0].risk, "L3");
        assert!(items[0].needs_dual, "L3 需双人");
        // L2 项 needs_dual。
        assert!(items.iter().any(|i| i.risk == "L2" && i.needs_dual));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unreachable_source_is_skipped() {
        let agg = Aggregator {
            agentd: "/tmp/nonexistent-agentd.sock".into(),
            sshguard: "/tmp/nonexistent-ssh.sock".into(),
            a2ad: "/tmp/nonexistent-a2ad.sock".into(),
            infrad: "/tmp/nonexistent-infrad.sock".into(),
            alertd: "/tmp/nonexistent-alertd.sock".into(),
        };
        assert!(agg.collect().is_empty(), "全部不可达 → 空列表（容错）");
    }
}