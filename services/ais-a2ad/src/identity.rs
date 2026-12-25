//! Ed25519 群成员身份：签名 / 验签 / 公钥指纹（A2A 聚群 P2 安全核心）。
//!
//! 对齐规划书《PI BOT 调研与适配度规划书》§4.2「agent 身份」：
//! - 群成员以 Ed25519 密钥对标识；
//! - AgentCard 绑定公钥指纹（hex，64 字符，即完整公钥编码——无哈希碰撞顾虑）；
//! - 入站/出站写请求必须携带对 canonical payload 的签名，验签失败一律拒绝
//!   （身份冒充防护，即使成员在信任表内）。
//!
//! 指纹 = hex(32 字节公钥)；签名 = hex(64 字节 Ed25519 签名)。

use ed25519_dalek::{Signer, SigningKey, Verifier, VerifyingKey};
use rand_core::OsRng;

/// 本机 agent 身份：Ed25519 签名密钥。
pub struct AgentIdentity {
    signing_key: SigningKey,
}

impl std::fmt::Debug for AgentIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // SigningKey 无 Debug；只打印指纹（不含私钥）。
        f.debug_struct("AgentIdentity").field("fingerprint", &self.fingerprint()).finish()
    }
}

impl AgentIdentity {
    /// 从系统熵源生成新身份（首次启动时生成并持久化；本阶段仅内存）。
    pub fn generate() -> Self {
        AgentIdentity { signing_key: SigningKey::generate(&mut OsRng) }
    }

    /// 从 32 字节种子重建（测试 / 持久化恢复用）。
    pub fn from_seed(seed: [u8; 32]) -> Self {
        AgentIdentity { signing_key: SigningKey::from_bytes(&seed) }
    }

    /// 公钥指纹：hex(公钥)，64 个小写 hex 字符。写入 AgentCard 供对端验签。
    pub fn fingerprint(&self) -> String {
        hex_encode(self.signing_key.verifying_key().as_bytes())
    }

    /// 对 payload 签名，返回 hex(签名)。
    pub fn sign(&self, payload: &[u8]) -> String {
        let sig = self.signing_key.sign(payload);
        hex_encode(&sig.to_bytes())
    }

    /// 验签：`fingerprint`（hex 公钥）+ `payload` + `signature`（hex 签名）。
    ///
    /// 任一格式错误或签名不匹配均返回 false（fail-closed）。
    pub fn verify(fingerprint: &str, payload: &[u8], signature: &str) -> bool {
        let pub_bytes = match hex_decode(fingerprint) {
            Some(b) if b.len() == 32 => b,
            _ => return false,
        };
        let sig_bytes = match hex_decode(signature) {
            Some(b) if b.len() == 64 => b,
            _ => return false,
        };
        let key = match VerifyingKey::from_bytes(&pub_bytes.try_into().expect("长度已校验")) {
            Ok(k) => k,
            Err(_) => return false,
        };
        let sig = match ed25519_dalek::Signature::from_slice(&sig_bytes) {
            Ok(s) => s,
            Err(_) => return false,
        };
        key.verify(payload, &sig).is_ok()
    }

    /// 导出种子（32 字节）供持久化（P2 落盘到 /var/lib/ais/a2ad-identity）。
    pub fn seed(&self) -> [u8; 32] {
        self.signing_key.to_bytes()
    }

    /// 从持久化文件加载身份；不存在则生成并写入（重启指纹稳定）。
    ///
    /// 文件格式：64 个小写 hex 字符（32 字节种子）+ 可选换行，权限 0600。
    /// 任何读取/解析失败（损坏、权限）返回 `Ok(None)` 让调用方决定降级策略
    /// （内存身份可跑，但重启指纹会变——降级时调用方应显式告警）。
    pub fn load_or_create(path: &std::path::Path) -> Result<Self, String> {
        use std::io::Write;
        match std::fs::read_to_string(path) {
            Ok(text) => {
                let seed = hex_decode(text.trim())
                    .filter(|b| b.len() == 32)
                    .map(|b| b.try_into().expect("长度已校验"))
                    .ok_or_else(|| format!("身份文件损坏（非 32 字节 hex 种子）：{}", path.display()))?;
                Ok(AgentIdentity::from_seed(seed))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let id = AgentIdentity::generate();
                let mut f = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(path)
                    .map_err(|e| format!("写身份文件失败 {}: {e}", path.display()))?;
                use std::os::unix::fs::PermissionsExt;
                let _ = f.set_permissions(std::fs::Permissions::from_mode(0o600));
                f.write_all(hex_encode(&id.seed()).as_bytes())
                    .map_err(|e| format!("写身份文件失败 {}: {e}", path.display()))?;
                let _ = f.flush();
                Ok(id)
            }
            Err(e) => Err(format!("读身份文件失败 {}: {e}", path.display())),
        }
    }
}

/// 小写 hex 编码。
fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

/// 小写 hex 解码；非法字符或奇数长度返回 None。
fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_verify_roundtrip() {
        let id = AgentIdentity::generate();
        let fp = id.fingerprint();
        assert_eq!(fp.len(), 64, "指纹应为 64 hex 字符");
        let sig = id.sign(b"hello a2a");
        assert!(AgentIdentity::verify(&fp, b"hello a2a", &sig));
    }

    #[test]
    fn tampered_payload_fails() {
        let id = AgentIdentity::generate();
        let fp = id.fingerprint();
        let sig = id.sign(b"hello a2a");
        assert!(!AgentIdentity::verify(&fp, b"hello a2b", &sig));
    }

    #[test]
    fn wrong_public_key_fails() {
        let a = AgentIdentity::generate();
        let b = AgentIdentity::generate();
        let sig = a.sign(b"payload");
        // 用 b 的公钥验证 a 的签名 → 失败。
        assert!(!AgentIdentity::verify(&b.fingerprint(), b"payload", &sig));
    }

    #[test]
    fn malformed_hex_fails_closed() {
        assert!(!AgentIdentity::verify("zz", b"p", "00"));
        assert!(!AgentIdentity::verify(&"0".repeat(64), b"p", "00"));
        assert!(!AgentIdentity::verify(&"0".repeat(63), b"p", &"0".repeat(64)));
    }

    #[test]
    fn seed_roundtrip_stable_fingerprint() {
        let seed = [7u8; 32];
        let a = AgentIdentity::from_seed(seed);
        let b = AgentIdentity::from_seed(seed);
        assert_eq!(a.fingerprint(), b.fingerprint());
        let sig = a.sign(b"x");
        assert!(AgentIdentity::verify(&b.fingerprint(), b"x", &sig));
    }

    #[test]
    fn distinct_identities_have_distinct_fingerprints() {
        let a = AgentIdentity::generate();
        let b = AgentIdentity::generate();
        assert_ne!(a.fingerprint(), b.fingerprint());
    }

    #[test]
    fn load_or_create_persists_fingerprint_across_restart() {
        let dir = std::env::temp_dir().join(format!("ais-a2ad-id-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("identity");

        // 首次：生成并写文件。
        let a = AgentIdentity::load_or_create(&path).unwrap();
        let fp = a.fingerprint();
        // 文件存在且是 64 hex。
        let content = std::fs::read_to_string(&path).unwrap();
        assert_eq!(content.trim().len(), 64);

        // 重启：从文件加载 → 指纹一致。
        let b = AgentIdentity::load_or_create(&path).unwrap();
        assert_eq!(b.fingerprint(), fp);

        // 新身份签名可用旧指纹验签（密钥真的持久了）。
        let sig = b.sign(b"payload");
        assert!(AgentIdentity::verify(&fp, b"payload", &sig));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_or_create_rejects_corrupt_file() {
        let dir = std::env::temp_dir().join(format!("ais-a2ad-idcorrupt-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("identity");
        std::fs::write(&path, "not-a-hex-seed").unwrap();
        let err = AgentIdentity::load_or_create(&path).unwrap_err();
        assert!(err.contains("损坏"), "实际: {err}");
        let _ = std::fs::remove_dir_all(&dir);
    }
}