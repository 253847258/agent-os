//! ais-a2ad：Agent OS 的 A2A 聚群网关服务（M7 最小实现）。
//!
//! 对齐规划书《PI BOT 调研与适配度规划书》§4「A2A 聚群功能规划」：
//! - 本机身份以 **Agent Card** 发布（对齐 [A2A 协议](https://a2a-protocol.org) 的
//!   AgentCard 语义：能力发现 + 连接信息 + 认证公钥指纹）。
//! - 入站任务请求（`sendTask`）**默认拒绝**：任何外部 agent 的请求先登记为待审批项，
//!   本机用户/管理员批准后才下发到 agentd——「未批不通信/未批不执行」是 Agent OS
//!   相对全生态的差异化安全红线，本服务不提供任何绕过通道。
//! - 只读白名单方法（getStatus/listEvents 类）可直通；写操作一律经审批。
//!
//! 本阶段为**纯 Rust 核心**（本机可完整编译测试）：AgentCard + InboundGate（审批守卫）
//! + 群成员信任表 + RPC 骨架。HTTP/SSE 传输与 mDNS 群目录留待 x86 真机阶段。

pub mod directory;
pub mod identity;
pub mod rpc;

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub use directory::{DirectoryEntry, DiscoverySource, PeerDirectory};
pub use identity::AgentIdentity;

/// 能力条目（对齐 A2A AgentCard.capabilities 的简化形态）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Capability {
    /// 能力 id（如 `tasks.submit` / `tasks.status`）。
    pub id: String,
    /// 面向人/agent 的描述。
    pub description: String,
    /// 是否必需（对方 agent 依赖的能力缺失时应拒绝组群）。
    pub required: bool,
}

/// Agent Card：本机（或群成员）智能体的身份卡。
///
/// 字段对齐 A2A 规范 AgentCard 的公开语义（name/description/url/version/capabilities/
/// skills/authentication）。`public_key_fingerprint` 为 Ed25519 公钥指纹（十六进制），
/// 群内消息验签与此绑定；本阶段先承载字段与序列化，验签在 P2 落地。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCard {
    pub name: String,
    pub description: String,
    /// 本 agent 的 A2A 服务 URL（本阶段为 Unix socket 路径占位，HTTP 阶段替换）。
    pub url: String,
    pub version: String,
    pub capabilities: Vec<Capability>,
    pub skills: Vec<String>,
    /// 认证公钥指纹（hex）；入站请求签名验签的锚点。
    pub public_key_fingerprint: String,
}

impl AgentCard {
    /// 本发行版默认身份卡：名字 `ai.agentos.<hostname>`，能力含只读与受审写通道。
    pub fn defaults(hostname: &str, socket_url: &str) -> Self {
        AgentCard {
            name: format!("ai.agentos.{hostname}"),
            description: "Agent OS 内置智能体（本地优先，审批守卫）".to_string(),
            url: socket_url.to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            capabilities: vec![
                Capability {
                    id: "tasks.submit".into(),
                    description: "提交任务（需本机审批，默认拒绝）".into(),
                    required: true,
                },
                Capability {
                    id: "tasks.status".into(),
                    description: "查询任务状态（只读白名单，直通）".into(),
                    required: false,
                },
                Capability {
                    id: "cluster.members".into(),
                    description: "查询聚群成员（只读白名单，直通）".into(),
                    required: false,
                },
            ],
            skills: vec!["server-ops".into(), "deploy".into()],
            public_key_fingerprint: String::new(), // P2 生成 Ed25519 后填充
        }
    }
}

/// 入站请求的守卫判定。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// 只读白名单：直通（无需审批）。
    Allowed,
    /// 需要审批：未批不执行，请求挂起等待本机用户批准。
    Pending { approval_id: String },
    /// 已批准：可下发执行（仅 approve 后返回）。
    Approved,
    /// 已驳回 / 拒绝：永不执行。
    Denied,
}

/// 入站请求登记项（待审批 / 已批 / 已驳）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InboundRequest {
    pub approval_id: String,
    pub method: String,
    /// 请求方 agent 身份（Card 名）。
    pub from_agent: String,
    pub params: serde_json::Value,
    pub decision: Decision,
}

/// 入站审批守卫：**默认拒绝**，只读白名单直通，写操作须先批准。
///
/// 幂等：同一 approval_id 只登记一次（重放安全）；deny 后不可再批。
pub struct InboundGate {
    /// approval_id → 入站请求。
    requests: HashMap<String, InboundRequest>,
    /// 只读白名单方法（不写本机状态的方法）。
    read_only_allowlist: Vec<&'static str>,
}

impl Default for InboundGate {
    fn default() -> Self {
        Self::new()
    }
}

impl InboundGate {
    pub fn new() -> Self {
        InboundGate {
            requests: HashMap::new(),
            read_only_allowlist: vec!["tasks.status", "cluster.members", "getAgentCard"],
        }
    }

    fn is_read_only(&self, method: &str) -> bool {
        self.read_only_allowlist.contains(&method)
    }

    /// 登记一条入站请求：
    /// - 只读白名单方法 → `Allowed`（直通，不留审批项）；
    /// - 其余（写操作）→ `Pending`，**默认拒绝**，须经 [`InboundGate::approve`]。
    ///
    /// 同一 approval_id 重复调用返回既有判定（幂等，重放安全）。
    pub fn inbound(
        &mut self,
        approval_id: &str,
        from_agent: &str,
        method: &str,
        params: serde_json::Value,
    ) -> Decision {
        if let Some(existing) = self.requests.get(approval_id) {
            return existing.decision.clone();
        }
        if self.is_read_only(method) {
            return Decision::Allowed;
        }
        let decision = Decision::Pending { approval_id: approval_id.to_string() };
        self.requests.insert(
            approval_id.to_string(),
            InboundRequest {
                approval_id: approval_id.to_string(),
                method: method.to_string(),
                from_agent: from_agent.to_string(),
                params,
                decision: decision.clone(),
            },
        );
        decision
    }

    /// 批准一条待审批入站请求 → `Approved`；不可重复批准（返回既有判定）。
    pub fn approve(&mut self, approval_id: &str) -> Decision {
        match self.requests.get_mut(approval_id) {
            Some(req) => {
                if matches!(req.decision, Decision::Pending { .. }) {
                    req.decision = Decision::Approved;
                }
                req.decision.clone()
            }
            None => Decision::Denied,
        }
    }

    /// 驳回 → `Denied`；驳回后不可再批准。
    pub fn deny(&mut self, approval_id: &str) -> Decision {
        match self.requests.get_mut(approval_id) {
            Some(req) => {
                req.decision = Decision::Denied;
                req.decision.clone()
            }
            None => Decision::Denied,
        }
    }

    /// 待审批队列（供本机 consoled 展示审批卡）。
    pub fn pending(&self) -> Vec<&InboundRequest> {
        self.requests
            .values()
            .filter(|r| matches!(r.decision, Decision::Pending { .. }))
            .collect()
    }

    /// 按 approval_id 取登记项。
    pub fn get(&self, approval_id: &str) -> Option<&InboundRequest> {
        self.requests.get(approval_id)
    }
}

/// 出站请求登记项（本机向群成员发任务，同样默认拒绝：须本机管理员批准）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OutboundRequest {
    pub approval_id: String,
    /// 目标群成员（Card 名）。
    pub to_agent: String,
    pub method: String,
    pub params: serde_json::Value,
    pub decision: Decision,
}

/// 群成员（信任表条目）：对方 AgentCard + 信任状态。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Peer {
    pub card: AgentCard,
    /// 是否已由本机管理员信任（未信任成员的消息一律默认拒绝，且不生成审批项）。
    pub trusted: bool,
}

/// A2A 聚群守护：本机身份卡 + 入站审批守卫 + 群成员信任表。
///
/// 安全语义（Agent OS 红线，无绕过通道）：
/// 1. 未信任成员（无 Peer 记录或 trusted=false）→ `Denied`，不进审批队列；
/// 2. 已信任成员的写操作 → `Pending`，须本机批准后才下发；
/// 3. 只读白名单方法 → `Allowed` 直通。
pub struct A2aDaemon {
    card: AgentCard,
    gate: InboundGate,
    peers: HashMap<String, Peer>, // key = agent 名（Card.name）
    approval_seq: u64,
    /// 出站请求队列（本机 → 群成员，同样默认拒绝）。
    outbound: HashMap<String, OutboundRequest>,
    outbound_seq: u64,
    /// 本机 Ed25519 身份（出站签名用）；None = 未生成（出站不签名）。
    identity: Option<AgentIdentity>,
}

impl A2aDaemon {
    pub fn new(card: AgentCard) -> Self {
        A2aDaemon {
            card,
            gate: InboundGate::new(),
            peers: HashMap::new(),
            approval_seq: 0,
            outbound: HashMap::new(),
            outbound_seq: 0,
            identity: None,
        }
    }

    /// 带本机身份的守护（P2 签名模式）：出站自动签名，AgentCard 指纹自动填充。
    pub fn with_identity(mut card: AgentCard, identity: AgentIdentity) -> Self {
        card.public_key_fingerprint = identity.fingerprint();
        let mut d = Self::new(card);
        d.identity = Some(identity);
        d
    }

    /// 本机身份卡。
    pub fn card(&self) -> &AgentCard {
        &self.card
    }

    fn next_approval_id(&mut self) -> String {
        self.approval_seq += 1;
        format!("a2a-inbound-{}", self.approval_seq)
    }

    /// 入站请求入口（sendTask/写方法）：
    /// 未信任成员 → Denied；已信任 → Pending（默认拒绝，须批准）。
    ///
    /// **P2 验签语义（fail-closed）**：若信任表内成员的 Card 带公钥指纹，
    /// 则 `signature` 必须存在且对 canonical payload 验签通过，否则一律 Denied
    /// （身份冒充防护，即使 trusted=true）。成员无指纹时为 M7 遗留态（不验签）。
    ///
    /// canonical payload = `serde_json::to_string(params 去掉 signature 字段)`：
    /// serde_json 默认 Value::Object 按键排序，两侧同一内容序列化字节一致。
    pub fn inbound(
        &mut self,
        from_agent: &str,
        method: &str,
        params: serde_json::Value,
        signature: Option<&str>,
    ) -> Decision {
        // 只读白名单直通（无需信任关系，仅查询本机公开信息）。
        if self.gate.is_read_only(method) {
            return Decision::Allowed;
        }
        // 写操作：未信任成员一律拒绝（不生成审批项）。
        let peer = match self.peers.get(from_agent) {
            Some(p) if p.trusted => p,
            _ => return Decision::Denied,
        };
        // 剥离 signature，验签后再入队（队内只存干净 params）。
        let mut clean = params.clone();
        clean.as_object_mut().map(|m| m.remove("signature"));
        // 成员有指纹 → 强制验签。
        if !peer.card.public_key_fingerprint.is_empty() {
            let payload = serde_json::to_string(&clean).unwrap_or_default();
            let ok = match signature {
                Some(sig) => AgentIdentity::verify(&peer.card.public_key_fingerprint, payload.as_bytes(), sig),
                None => false,
            };
            if !ok {
                return Decision::Denied;
            }
        }
        let approval_id = self.next_approval_id();
        self.gate.inbound(&approval_id, from_agent, method, clean)
    }

    /// 本机管理员批准一条入站请求；批准后调用方可下发执行。
    pub fn approve(&mut self, approval_id: &str) -> Decision {
        self.gate.approve(approval_id)
    }

    /// 驳回入站请求（驳回后不可再批）。
    pub fn deny(&mut self, approval_id: &str) -> Decision {
        self.gate.deny(approval_id)
    }

    /// 待审批队列（consoled 审批卡数据源）。
    pub fn pending(&self) -> Vec<&InboundRequest> {
        self.gate.pending()
    }

    /// 按 approval_id 取入站登记项（含已批/已驳）。
    pub fn get_inbound(&self, approval_id: &str) -> Option<&InboundRequest> {
        self.gate.get(approval_id)
    }

    /// 登记/更新群成员信任表。trusted=true 表示本机管理员已信任该成员。
    pub fn register_peer(&mut self, card: AgentCard, trusted: bool) {
        self.peers.insert(card.name.clone(), Peer { card, trusted });
    }

    /// 查询群成员。
    pub fn peers(&self) -> Vec<&Peer> {
        let mut v: Vec<&Peer> = self.peers.values().collect();
        v.sort_by(|a, b| a.card.name.cmp(&b.card.name));
        v
    }

    /// 出站：本机向群成员发起任务（「未批不通信」的出站半边）。
    ///
    /// - 目标成员不存在或未信任 → `Denied`（不进审批队列）；
    /// - 已信任成员 → `Pending`（默认拒绝，须本机管理员批准后才执行调用）。
    pub fn outbound(
        &mut self,
        to_agent: &str,
        method: &str,
        params: serde_json::Value,
    ) -> Decision {
        let trusted = self.peers.get(to_agent).map(|p| p.trusted).unwrap_or(false);
        if !trusted {
            return Decision::Denied;
        }
        self.outbound_seq += 1;
        let approval_id = format!("a2a-outbound-{}", self.outbound_seq);
        self.outbound.insert(
            approval_id.clone(),
            OutboundRequest {
                approval_id: approval_id.clone(),
                to_agent: to_agent.to_string(),
                method: method.to_string(),
                params,
                decision: Decision::Pending { approval_id: approval_id.clone() },
            },
        );
        Decision::Pending { approval_id }
    }

    /// 批准出站请求；批准后由 RPC 层执行对 peer 的调用。
    pub fn approve_outbound(&mut self, approval_id: &str) -> Decision {
        match self.outbound.get_mut(approval_id) {
            Some(req) => {
                if matches!(req.decision, Decision::Pending { .. }) {
                    req.decision = Decision::Approved;
                }
                req.decision.clone()
            }
            None => Decision::Denied,
        }
    }

    /// 驳回出站请求；驳回后不可再批准。
    pub fn deny_outbound(&mut self, approval_id: &str) -> Decision {
        match self.outbound.get_mut(approval_id) {
            Some(req) => {
                req.decision = Decision::Denied;
                req.decision.clone()
            }
            None => Decision::Denied,
        }
    }

    /// 待审批的出站队列（consoled 审批卡数据源）。
    pub fn outbound_pending(&self) -> Vec<&OutboundRequest> {
        self.outbound
            .values()
            .filter(|r| matches!(r.decision, Decision::Pending { .. }))
            .collect()
    }

    /// 按 approval_id 取出站登记项（含已批/已驳）。
    pub fn get_outbound(&self, approval_id: &str) -> Option<&OutboundRequest> {
        self.outbound.get(approval_id)
    }

    /// 用本机身份对出站 payload 签名；无身份时返回 None（M7 遗留态不签名）。
    ///
    /// payload 必须为**最终发送的 params**（含注入的 fromAgent 等全部字段，
    /// 不含 signature），与对端验签的 canonical 形式一致。
    pub fn sign_payload(&self, params: &serde_json::Value) -> Option<String> {
        let id = self.identity.as_ref()?;
        let payload = serde_json::to_string(params).ok()?;
        Some(id.sign(payload.as_bytes()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(name: &str) -> AgentCard {
        AgentCard {
            name: name.into(),
            description: "test".into(),
            url: "unix:/tmp/test.sock".into(),
            version: "0.1.0".into(),
            capabilities: vec![],
            skills: vec![],
            public_key_fingerprint: "".into(),
        }
    }

    #[test]
    fn agent_card_defaults_have_a2a_fields() {
        let c = AgentCard::defaults("host1", "unix:/run/ais/a2ad.sock");
        assert_eq!(c.name, "ai.agentos.host1");
        assert!(!c.version.is_empty());
        assert!(c.capabilities.iter().any(|cap| cap.id == "tasks.submit"));
        assert!(c.skills.contains(&"server-ops".to_string()));
    }

    #[test]
    fn read_only_methods_are_allowed_without_trust() {
        let mut d = A2aDaemon::new(card("me"));
        // 未登记成员查只读信息：直通。
        assert_eq!(d.inbound("stranger", "tasks.status", serde_json::json!({}), None), Decision::Allowed);
        assert_eq!(d.inbound("stranger", "getAgentCard", serde_json::json!({}), None), Decision::Allowed);
    }

    #[test]
    fn untrusted_write_is_denied_without_approval_item() {
        let mut d = A2aDaemon::new(card("me"));
        // 未信任成员的写操作：拒绝，且不产生审批项（不给陌生方占审批队列的机会）。
        assert_eq!(d.inbound("stranger", "sendTask", serde_json::json!({"intent": "rm -rf /"}), None), Decision::Denied);
        assert!(d.pending().is_empty());
    }

    #[test]
    fn trusted_write_is_pending_until_approved_then_executable() {
        let mut d = A2aDaemon::new(card("me"));
        d.register_peer(card("peer-a"), true);

        let decision = d.inbound("peer-a", "sendTask", serde_json::json!({"intent": "部署 nginx"}), None);
        let approval_id = match &decision {
            Decision::Pending { approval_id } => approval_id.clone(),
            other => panic!("应为 Pending，实际 {other:?}"),
        };
        // 未批：待审批队列有一条，状态仍 Pending。
        assert_eq!(d.pending().len(), 1);
        assert_eq!(d.pending()[0].from_agent, "peer-a");

        // 未批准前：执行侧必须仍不可下发（语义：未批不执行）。
        assert!(!matches!(d.gate.get(&approval_id).map(|r| &r.decision), Some(Decision::Approved)));

        // 批准 → Approved，可下发。
        assert_eq!(d.approve(&approval_id), Decision::Approved);
        assert!(d.pending().is_empty());
    }

    #[test]
    fn denied_cannot_be_approved_later() {
        let mut d = A2aDaemon::new(card("me"));
        d.register_peer(card("peer-a"), true);
        let decision = d.inbound("peer-a", "sendTask", serde_json::json!({}), None);
        let approval_id = match decision {
            Decision::Pending { approval_id } => approval_id,
            other => panic!("应为 Pending，实际 {other:?}"),
        };
        assert_eq!(d.deny(&approval_id), Decision::Denied);
        // 驳回后不可再批。
        assert_eq!(d.approve(&approval_id), Decision::Denied);
    }

    #[test]
    fn inbound_is_idempotent_per_approval_id() {
        let mut g = InboundGate::new();
        let first = g.inbound("req-1", "peer-a", "sendTask", serde_json::json!({"a": 1}));
        let second = g.inbound("req-1", "peer-a", "sendTask", serde_json::json!({"b": 2}));
        assert_eq!(first, second);
        // 重放未改变已登记参数。
        assert_eq!(g.get("req-1").unwrap().params, serde_json::json!({"a": 1}));
    }

    #[test]
    fn peers_are_sorted_by_name() {
        let mut d = A2aDaemon::new(card("me"));
        d.register_peer(card("zeta"), true);
        d.register_peer(card("alpha"), true);
        let names: Vec<&str> = d.peers().iter().map(|p| p.card.name.as_str()).collect();
        assert_eq!(names, vec!["alpha", "zeta"]);
    }

    // ---------- 出站（未批不通信的出站半边） ----------

    #[test]
    fn outbound_to_untrusted_peer_is_denied() {
        let mut d = A2aDaemon::new(card("me"));
        assert_eq!(
            d.outbound("stranger", "sendTask", serde_json::json!({"intent": "x"})),
            Decision::Denied
        );
        assert!(d.outbound_pending().is_empty());
    }

    #[test]
    fn outbound_to_trusted_peer_is_pending_then_approvable() {
        let mut d = A2aDaemon::new(card("me"));
        d.register_peer(card("peer-a"), true);

        let decision = d.outbound("peer-a", "sendTask", serde_json::json!({"intent": "部署 nginx"}));
        let approval_id = match decision {
            Decision::Pending { approval_id } => approval_id,
            other => panic!("应为 Pending，实际 {other:?}"),
        };
        assert_eq!(d.outbound_pending().len(), 1);
        assert_eq!(d.outbound_pending()[0].to_agent, "peer-a");

        // 批准前：执行侧必须仍不可调用（语义：未批不通信）。
        assert!(!matches!(d.get_outbound(&approval_id).map(|r| &r.decision), Some(Decision::Approved)));

        assert_eq!(d.approve_outbound(&approval_id), Decision::Approved);
        assert!(d.outbound_pending().is_empty());
    }

    #[test]
    fn outbound_denied_cannot_be_approved_later() {
        let mut d = A2aDaemon::new(card("me"));
        d.register_peer(card("peer-a"), true);
        let decision = d.outbound("peer-a", "sendTask", serde_json::json!({}));
        let approval_id = match decision {
            Decision::Pending { approval_id } => approval_id,
            other => panic!("应为 Pending，实际 {other:?}"),
        };
        assert_eq!(d.deny_outbound(&approval_id), Decision::Denied);
        assert_eq!(d.approve_outbound(&approval_id), Decision::Denied);
    }

    // ---------- P2 验签（身份冒充防护，fail-closed） ----------

    /// 造一个带指纹的 peer card。
    fn fingerprint_card(name: &str, fp: &str) -> AgentCard {
        let mut c = card(name);
        c.public_key_fingerprint = fp.to_string();
        c
    }

    #[test]
    fn signed_inbound_with_matching_fingerprint_is_pending() {
        let peer_id = AgentIdentity::generate();
        let mut d = A2aDaemon::new(card("me"));
        d.register_peer(fingerprint_card("peer-a", &peer_id.fingerprint()), true);

        let params = serde_json::json!({"fromAgent": "peer-a", "intent": "部署 nginx"});
        let sig = peer_id.sign(serde_json::to_string(&params).unwrap().as_bytes());

        let decision = d.inbound("peer-a", "sendTask", params, Some(&sig));
        assert!(matches!(decision, Decision::Pending { .. }), "验签通过应为 Pending，实际 {decision:?}");
    }

    #[test]
    fn inbound_without_signature_is_denied_when_peer_has_fingerprint() {
        let peer_id = AgentIdentity::generate();
        let mut d = A2aDaemon::new(card("me"));
        d.register_peer(fingerprint_card("peer-a", &peer_id.fingerprint()), true);

        let decision = d.inbound(
            "peer-a",
            "sendTask",
            serde_json::json!({"fromAgent": "peer-a", "intent": "x"}),
            None, // 无签名
        );
        assert_eq!(decision, Decision::Denied, "有指纹成员缺签名必须拒绝");
    }

    #[test]
    fn inbound_with_wrong_signature_is_denied() {
        let peer_id = AgentIdentity::generate();
        let attacker = AgentIdentity::generate(); // 冒充者
        let mut d = A2aDaemon::new(card("me"));
        d.register_peer(fingerprint_card("peer-a", &peer_id.fingerprint()), true);

        let params = serde_json::json!({"fromAgent": "peer-a", "intent": "x"});
        let fake_sig = attacker.sign(serde_json::to_string(&params).unwrap().as_bytes());

        let decision = d.inbound("peer-a", "sendTask", params, Some(&fake_sig));
        assert_eq!(decision, Decision::Denied, "冒充者签名必须拒绝");
    }

    #[test]
    fn tampered_params_fail_verification() {
        let peer_id = AgentIdentity::generate();
        let mut d = A2aDaemon::new(card("me"));
        d.register_peer(fingerprint_card("peer-a", &peer_id.fingerprint()), true);

        let params = serde_json::json!({"fromAgent": "peer-a", "intent": "部署 nginx"});
        let sig = peer_id.sign(serde_json::to_string(&params).unwrap().as_bytes());
        // 传输中被篡改 intent。
        let tampered = serde_json::json!({"fromAgent": "peer-a", "intent": "rm -rf /"});
        assert_eq!(d.inbound("peer-a", "sendTask", tampered, Some(&sig)), Decision::Denied);
    }

    #[test]
    fn sign_payload_roundtrip_between_two_identities() {
        // 本机 A 签名出站 payload；对端 B 用 A 的指纹验签。
        let a_id = AgentIdentity::generate();
        let a = A2aDaemon::with_identity(card("ai.agentos.a"), a_id);
        let fp_a = a.card().public_key_fingerprint.clone();
        assert!(!fp_a.is_empty(), "with_identity 应自动填充指纹");

        let params = serde_json::json!({"fromAgent": "ai.agentos.a", "intent": "部署 nginx"});
        let sig = a.sign_payload(&params).expect("有身份应能签名");

        let payload = serde_json::to_string(&params).unwrap();
        assert!(AgentIdentity::verify(&fp_a, payload.as_bytes(), &sig));
    }
}