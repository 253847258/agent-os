//! ais-a2ad 的群目录（M8-P2 发现层：mDNS/手动登记 + TTL 过期 + 指纹漂移检测）。
//!
//! 与信任表（授权层）分层：
//! - **发现层（本模块）**：谁在群里——mDNS 广播/手动登记条目，TTL 过期失效，
//!   **指纹漂移检测**（同名成员公钥指纹变化 = 身份可能被替换，标记需重审）；
//! - **授权层（A2aDaemon.peers）**：谁被信任——本机管理员批准，入站守卫以此为准。
//!
//! 安全语义：指纹漂移时该成员的信任自动撤销（防身份替换冒充）；过期条目
//! 不进入活跃列表（mDNS 停播的成员自动淡出）。

use crate::AgentCard;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// 发现方式。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiscoverySource {
    /// mDNS 自动发现（带 TTL）。
    Mdns,
    /// 本机管理员手动登记（无过期）。
    Manual,
}

impl DiscoverySource {
    pub fn as_str(&self) -> &'static str {
        match self {
            DiscoverySource::Mdns => "mdns",
            DiscoverySource::Manual => "manual",
        }
    }
}

/// 目录条目。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DirectoryEntry {
    pub card: AgentCard,
    pub source: DiscoverySource,
    pub first_seen_ms: u64,
    /// mDNS 条目的过期时刻（TTL）；Manual = None（不过期）。
    pub expires_at_ms: Option<u64>,
    /// 指纹漂移：同名成员的公钥指纹与首次登记不一致（需重审，信任应撤销）。
    pub fingerprint_drift: bool,
    /// 活跃（未过期且未漂移）。
    pub active: bool,
}

/// 群目录（发现层）。
#[derive(Default)]
pub struct PeerDirectory {
    /// 成员名（card.name）→ 条目。
    entries: HashMap<String, DirectoryEntry>,
}

impl PeerDirectory {
    pub fn new() -> Self {
        Self::default()
    }

    /// 登记/刷新条目：
    /// - mDNS：同 name 重复广播刷新 TTL 与 card（指纹不变则保留首见时间）；
    /// - Manual：登记即持久（无 TTL）；
    /// - **指纹漂移检测**：同名新指纹 ≠ 既有指纹 → 标记 drift（不覆盖既有指纹，
    ///   调用方应撤销信任并提示重审）。
    pub fn upsert(
        &mut self,
        card: AgentCard,
        source: DiscoverySource,
        ttl_ms: Option<u64>,
        now_ms: u64,
    ) -> DirectoryEntry {
        let name = card.name.clone();
        let fingerprint = card.public_key_fingerprint.clone();
        match self.entries.get_mut(&name) {
            Some(existing) => {
                let drifted = !fingerprint.is_empty()
                    && !existing.card.public_key_fingerprint.is_empty()
                    && fingerprint != existing.card.public_key_fingerprint;
                if drifted {
                    // 指纹漂移：保留既有指纹（身份未确认），标记需重审。
                    existing.fingerprint_drift = true;
                    existing.active = false;
                    existing.clone()
                } else {
                    // 同指纹：刷新（card 元数据可更新，指纹不变）。
                    existing.card = card;
                    if source == DiscoverySource::Mdns {
                        existing.expires_at_ms = ttl_ms.map(|t| now_ms + t);
                    } else {
                        existing.expires_at_ms = None;
                    }
                    existing.source = source;
                    existing.active = true;
                    existing.clone()
                }
            }
            None => {
                let entry = DirectoryEntry {
                    card,
                    source,
                    first_seen_ms: now_ms,
                    expires_at_ms: match source {
                        DiscoverySource::Mdns => ttl_ms.map(|t| now_ms + t),
                        DiscoverySource::Manual => None,
                    },
                    fingerprint_drift: false,
                    active: true,
                };
                self.entries.insert(name, entry.clone());
                entry
            }
        }
    }

    /// 过期失效：mDNS 条目 TTL 到期 → active=false（停播淡出）。
    pub fn expire(&mut self, now_ms: u64) -> usize {
        let mut expired = 0;
        for entry in self.entries.values_mut() {
            if let Some(expires) = entry.expires_at_ms {
                if now_ms >= expires && entry.active {
                    entry.active = false;
                    expired += 1;
                }
            }
        }
        expired
    }

    /// 活跃成员（未过期且未漂移）。
    pub fn active(&self, now_ms: u64) -> Vec<&DirectoryEntry> {
        let mut v: Vec<&DirectoryEntry> = self
            .entries
            .values()
            .filter(|e| e.active && !e.fingerprint_drift)
            .filter(|e| e.expires_at_ms.map(|x| now_ms < x).unwrap_or(true))
            .collect();
        v.sort_by(|a, b| a.card.name.cmp(&b.card.name));
        v
    }

    /// 需重审成员（指纹漂移）。
    pub fn drifted(&self) -> Vec<&DirectoryEntry> {
        self.entries.values().filter(|e| e.fingerprint_drift).collect()
    }

    /// 查询条目。
    pub fn get(&self, name: &str) -> Option<&DirectoryEntry> {
        self.entries.get(name)
    }

    /// 目录大小。
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(name: &str, fp: &str) -> AgentCard {
        let mut c = AgentCard::defaults(name, "unix:/tmp/x.sock");
        c.public_key_fingerprint = fp.to_string();
        c
    }

    #[test]
    fn mdns_entry_expires_after_ttl() {
        let mut d = PeerDirectory::new();
        d.upsert(card("host-b", "fp-b"), DiscoverySource::Mdns, Some(30_000), 1000);
        assert_eq!(d.active(1000).len(), 1);
        assert_eq!(d.active(30_999).len(), 1);
        assert_eq!(d.expire(31_000), 1, "TTL 到期失效");
        assert!(d.active(31_000).is_empty(), "停播淡出");
    }

    #[test]
    fn mdns_refresh_extends_ttl() {
        let mut d = PeerDirectory::new();
        d.upsert(card("host-b", "fp-b"), DiscoverySource::Mdns, Some(30_000), 1000);
        // 20s 后重复广播 → TTL 刷新。
        d.upsert(card("host-b", "fp-b"), DiscoverySource::Mdns, Some(30_000), 21_000);
        assert_eq!(d.active(40_000).len(), 1, "刷新后 TTL 延长（1000+30000 过期，但刷新到 21000+30000）");
        assert_eq!(d.expire(51_001), 1);
    }

    #[test]
    fn manual_entry_never_expires() {
        let mut d = PeerDirectory::new();
        d.upsert(card("host-b", "fp-b"), DiscoverySource::Manual, None, 1000);
        assert_eq!(d.active(10_000_000).len(), 1);
    }

    #[test]
    fn fingerprint_drift_flags_reevaluation() {
        let mut d = PeerDirectory::new();
        d.upsert(card("host-b", "fp-b"), DiscoverySource::Manual, None, 1000);
        // 同名字但新指纹 → 漂移标记（身份可能被替换）。
        let entry = d.upsert(card("host-b", "fp-evil"), DiscoverySource::Manual, None, 2000);
        assert!(entry.fingerprint_drift);
        // 既有指纹保留（不覆盖），活跃列表不含漂移成员。
        assert_eq!(d.get("ai.agentos.host-b").unwrap().card.public_key_fingerprint, "fp-b");
        assert!(d.active(3000).is_empty(), "漂移成员不可用");
        assert_eq!(d.drifted().len(), 1, "需重审");
    }

    #[test]
    fn same_fingerprint_updates_metadata() {
        let mut d = PeerDirectory::new();
        d.upsert(card("host-b", "fp-b"), DiscoverySource::Manual, None, 1000);
        let mut updated = card("host-b", "fp-b");
        updated.description = "更新后的描述".into();
        let entry = d.upsert(updated.clone(), DiscoverySource::Manual, None, 2000);
        assert!(!entry.fingerprint_drift);
        assert_eq!(entry.card.description, "更新后的描述");
        assert_eq!(entry.first_seen_ms, 1000, "首见时间保留");
    }
}