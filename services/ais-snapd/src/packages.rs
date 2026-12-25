//! ais-snapd 的签名包分发（M9-P3 复刻 Pi packages 机制）。
//!
//! Pi 把 extensions+skills+themes 打包为 packages 经 npm/git 分发（无签名约束）。
//! Agent OS 复刻为**签名包 + 审批启用**：
//! - 包 = name/version/skills/tools 清单 + 发布者 Ed25519 签名；
//! - 安装时验签（发布者指纹必须在信任表且验签通过，fail-closed）；
//! - 验签通过后**未批不启用**（Pending）→ 本机管理员批准 → Active；
//! - 包引用 skills/tools 名称（agentd 注册表在信任后同步启用）。
//!
//! 安全语义：签名失败/发布者未信任/未批准——包一律不可用。

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// 包状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PackageStatus {
    /// 验签通过，等待本机管理员批准（未批不启用）。
    Pending,
    /// 已批准启用。
    Active,
    /// 签名失败 / 发布者未信任 / 已驳回。
    Rejected,
}

impl PackageStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            PackageStatus::Pending => "pending",
            PackageStatus::Active => "active",
            PackageStatus::Rejected => "rejected",
        }
    }
}

/// 包声明（canonical payload = 其 serde_json 序列化，验签对象）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Package {
    pub name: String,
    pub version: String,
    /// 包内 skills（agentd 注册表技能名）。
    pub skills: Vec<String>,
    /// 包内 tools（agentd 工具注册表工具名）。
    pub tools: Vec<String>,
    /// 发布者公钥指纹（hex，验签锚点）。
    pub publisher_fingerprint: String,
}

/// 包注册表。
#[derive(Default)]
pub struct PackageRegistry {
    /// (name, version) → (package, status)。
    packages: HashMap<(String, String), (Package, PackageStatus)>,
    /// 发布者指纹 → 是否信任。
    publishers: HashMap<String, bool>,
}

impl PackageRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// 信任发布者（本机管理员登记公钥指纹）。
    pub fn trust_publisher(&mut self, fingerprint: &str) {
        self.publishers.insert(fingerprint.to_string(), true);
    }

    /// 撤销发布者信任。
    pub fn untrust_publisher(&mut self, fingerprint: &str) {
        self.publishers.insert(fingerprint.to_string(), false);
    }

    /// 安装包：
    /// - 发布者未信任 → Rejected；
    /// - 签名验签失败 → Rejected（fail-closed）；
    /// - 验签通过 → Pending（未批不启用）。
    ///
    /// 幂等：同 (name, version) 重复安装返回既有状态（重放安全）。
    pub fn install(&mut self, package: Package, signature: &str) -> PackageStatus {
        let key = (package.name.clone(), package.version.clone());
        if let Some((_, status)) = self.packages.get(&key) {
            return *status;
        }
        let trusted = self
            .publishers
            .get(&package.publisher_fingerprint)
            .copied()
            .unwrap_or(false);
        if !trusted {
            self.packages.insert(key.clone(), (package, PackageStatus::Rejected));
            return PackageStatus::Rejected;
        }
        // 验签：canonical payload = 包声明序列化。
        let payload = match serde_json::to_string(&package) {
            Ok(p) => p,
            Err(_) => {
                self.packages.insert(key.clone(), (package, PackageStatus::Rejected));
                return PackageStatus::Rejected;
            }
        };
        let ok = verify_ed25519(&package.publisher_fingerprint, payload.as_bytes(), signature);
        let status = if ok { PackageStatus::Pending } else { PackageStatus::Rejected };
        self.packages.insert(key, (package, status));
        status
    }

    /// 批准启用（Pending → Active）。
    pub fn approve(&mut self, name: &str, version: &str) -> PackageStatus {
        let key = (name.to_string(), version.to_string());
        match self.packages.get_mut(&key) {
            Some((_, status @ PackageStatus::Pending)) => {
                *status = PackageStatus::Active;
                *status
            }
            Some((_, status)) => *status,
            None => PackageStatus::Rejected,
        }
    }

    /// 驳回（Pending → Rejected；驳回后不可再批）。
    pub fn reject(&mut self, name: &str, version: &str) -> PackageStatus {
        let key = (name.to_string(), version.to_string());
        match self.packages.get_mut(&key) {
            Some((_, status @ PackageStatus::Pending)) => {
                *status = PackageStatus::Rejected;
                *status
            }
            Some((_, status)) => *status,
            None => PackageStatus::Rejected,
        }
    }

    /// 待审批包列表。
    pub fn pending(&self) -> Vec<&Package> {
        let mut v: Vec<&Package> = self
            .packages
            .iter()
            .filter(|(_, (_, s))| *s == PackageStatus::Pending)
            .map(|(_, (p, _))| p)
            .collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }

    /// 已启用包列表。
    pub fn active(&self) -> Vec<&Package> {
        let mut v: Vec<&Package> = self
            .packages
            .iter()
            .filter(|(_, (_, s))| *s == PackageStatus::Active)
            .map(|(_, (p, _))| p)
            .collect();
        v.sort_by(|a, b| a.name.cmp(&b.name));
        v
    }

    /// 包状态查询。
    pub fn status(&self, name: &str, version: &str) -> Option<PackageStatus> {
        self.packages
            .get(&(name.to_string(), version.to_string()))
            .map(|(_, s)| *s)
    }
}

/// Ed25519 验签（hex 指纹 + hex 签名；与 a2ad 身份同算法，独立实现避免跨服务依赖）。
pub fn verify_ed25519(fingerprint: &str, payload: &[u8], signature_hex: &str) -> bool {
    fn hex_decode(s: &str) -> Option<Vec<u8>> {
        if !s.len().is_multiple_of(2) {
            return None;
        }
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok()).collect()
    }
    let pub_bytes = match hex_decode(fingerprint) {
        Some(b) if b.len() == 32 => b,
        _ => return false,
    };
    let sig_bytes = match hex_decode(signature_hex) {
        Some(b) if b.len() == 64 => b,
        _ => return false,
    };
    let key = match ed25519_dalek::VerifyingKey::from_bytes(&pub_bytes.try_into().expect("长度已校验")) {
        Ok(k) => k,
        Err(_) => return false,
    };
    let sig = match ed25519_dalek::Signature::from_slice(&sig_bytes) {
        Ok(s) => s,
        Err(_) => return false,
    };
    use ed25519_dalek::Verifier;
    key.verify(payload, &sig).is_ok()
}

/// 生成包签名（发布侧用；测试与将来打包工具用）。
pub fn sign_package(package: &Package, seed: [u8; 32]) -> String {
    use ed25519_dalek::Signer;
    let signing = ed25519_dalek::SigningKey::from_bytes(&seed);
    let payload = serde_json::to_string(package).expect("serialize");
    let sig = signing.sign(payload.as_bytes());
    let mut out = String::with_capacity(128);
    for b in sig.to_bytes() {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// 从 seed 导出公钥指纹（发布侧用）。
pub fn fingerprint_of(seed: [u8; 32]) -> String {
    let signing = ed25519_dalek::SigningKey::from_bytes(&seed);
    let mut out = String::with_capacity(64);
    for b in signing.verifying_key().as_bytes() {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEED: [u8; 32] = [9u8; 32];

    fn pkg(name: &str) -> Package {
        Package {
            name: name.into(),
            version: "1.0.0".into(),
            skills: vec!["server-ops".into()],
            tools: vec!["shell".into()],
            publisher_fingerprint: fingerprint_of(SEED),
        }
    }

    #[test]
    fn install_verifies_signature_and_requires_approval() {
        let mut r = PackageRegistry::new();
        r.trust_publisher(&fingerprint_of(SEED));

        let package = pkg("ops-pack");
        let sig = sign_package(&package, SEED);
        // 验签通过 → Pending（未批不启用）。
        assert_eq!(r.install(package.clone(), &sig), PackageStatus::Pending);
        assert_eq!(r.pending().len(), 1);
        assert!(r.active().is_empty());
        // 批准 → Active。
        assert_eq!(r.approve("ops-pack", "1.0.0"), PackageStatus::Active);
        assert_eq!(r.active().len(), 1);
        assert!(r.pending().is_empty());
    }

    #[test]
    fn tampered_package_is_rejected() {
        let mut r = PackageRegistry::new();
        r.trust_publisher(&fingerprint_of(SEED));

        let package = pkg("ops-pack");
        let sig = sign_package(&package, SEED);
        // 篡改包内容（换 tools）。
        let mut tampered = package.clone();
        tampered.tools = vec!["rm-rf".into()];
        assert_eq!(r.install(tampered, &sig), PackageStatus::Rejected, "篡改验签失败");
    }

    #[test]
    fn untrusted_publisher_is_rejected() {
        let mut r = PackageRegistry::new();
        // 未信任发布者。
        let package = pkg("ops-pack");
        let sig = sign_package(&package, SEED);
        assert_eq!(r.install(package, &sig), PackageStatus::Rejected);
    }

    #[test]
    fn rejected_cannot_be_approved() {
        let mut r = PackageRegistry::new();
        r.trust_publisher(&fingerprint_of(SEED));
        let package = pkg("ops-pack");
        let sig = sign_package(&package, SEED);
        r.install(package, &sig);
        assert_eq!(r.reject("ops-pack", "1.0.0"), PackageStatus::Rejected);
        assert_eq!(r.approve("ops-pack", "1.0.0"), PackageStatus::Rejected, "驳回后不可再批");
    }

    #[test]
    fn install_is_idempotent() {
        let mut r = PackageRegistry::new();
        r.trust_publisher(&fingerprint_of(SEED));
        let package = pkg("ops-pack");
        let sig = sign_package(&package, SEED);
        r.install(package.clone(), &sig);
        assert_eq!(r.install(package, &sig), PackageStatus::Pending, "重放返回既有状态");
        assert_eq!(r.pending().len(), 1);
    }
}