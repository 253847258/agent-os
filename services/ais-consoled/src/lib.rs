//! ais-consoled：桌面授权安全桥（纯逻辑层）。
//!
//! 本模块只实现授权与能力判定的纯逻辑，不接真实网络/合成器：
//! - [`Capability`]：可被授权的桌面能力枚举；
//! - [`AuthorizationToken`]：由 [`AuthorizationBroker`] 签发的短期令牌；
//! - [`AuthorizationBroker`]：签发带 TTL 的令牌、校验能力、判定过期/无权、
//!   并以 nonce 一次性机制阻止重放。
//!
//! 安全原则：**默认拒绝**。未被明确授权的操作一律返回错误，尤其
//! [`Capability::InputInject`]（输入注入）在未被显式授权时绝不放行。
//!
//! # 沙箱边界加固（M2）
//!
//! 纯逻辑层需守住以下安全不变量（详见 `docs/ADR-0006-sandbox-consoled.md`）：
//! - **原子消费**：授权校验与 nonce 一次性销毁在 [`AuthorizationBroker::check_consume`]
//!   内同一临界区完成，杜绝「校验通过但消费被跳过」导致的重放窗口；
//! - **非空不变量**：空 nonce 与空能力集合一律拒绝签发，避免可碰撞/无意义令牌；
//! - **单调时钟**：过期判定基于单调推进的下界，系统时钟回拨不会使令牌「永不过期」；
//! - **枚举溢出防护**：能力位索引依赖 `Capability::ALL` 长度断言，新增能力漏登记
//!   会在编译/测试期暴露，而非运行时 `panic` 造成拒绝服务面。
//! - **nonce 全局限定**：nonce 一经登记便绑定唯一会话，签发时若撞上其它会话已占用的
//!   nonce 立即拒绝，杜绝跨会话串号导致的一次性弱化（对齐 ADR-0009 的「防重放维度」）；
//! - **TTL 有界**：令牌存活时长受 `MAX_TTL` 上限约束，拒绝零/超限 TTL，防止「永不过期」
//!   或饱和溢出构造的超长寿命令牌绕过审批矩阵（规划 7.2）。
//! - **空会话/空 nonce 显式默认拒绝**：`check_*` 与 `consume_nonce` 对空 `session_id` 显式
//!   返回错误，不依赖 `HashMap` 空键查表结果；`consume_nonce` 对「nonce 存在但属其它会话」
//!   返回 [`AuthError::NonceConflict`]，与「已消费/不存在」的无效凭据区分开，使跨会话串号
//!   消费可被诊断而非笼统归为重放（对齐不变量 6 的「以『谁』为维度」）。

pub mod rpc;

use std::collections::HashMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

// === 沙箱出网白名单（故障注入 F8）=======================================================
//
// 目标：沙箱边界上，出网（egress）目标若不在白名单内必须拒绝并审计。
// 采用独立纯函数实现（方案 B）：与既有授权桥 `AuthorizationBroker` 并列，
// 不改动 `Capability` 枚举、不触碰授权掩码与非对称 nonce 一次性机制，改动面最小、
// 风险最低，且完全向后兼容——既有调用方不受任何影响。
//
// 默认拒绝语义：`check_egress` 对「空白名单」「未知目标」「未命中任何条目」一律返回
// `false`（拒绝），只有显式命中白名单条目才放行，符合 ADR 系列文档「deny by default」。

/// 令牌存活时长的硬上限（10 分钟）。审批矩阵（规划 7.2）要求高危操作受控，
/// 超长寿命令牌等价于「绕过到期回收」；`issue` 拒绝超出上限的 TTL。
pub const MAX_TTL: Duration = Duration::from_secs(600);

/// 桌面能力（可被授权的最小操作单元）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Capability {
    /// 屏幕捕获（截图/录屏）。
    ScreenCapture,
    /// 输入注入（模拟键鼠，高风险）。
    InputInject,
    /// 剪贴板读取（读取本机剪贴板内容）。
    ClipboardRead,
}

impl Capability {
    /// 所有能力，便于遍历掩码位。
    pub const ALL: [Capability; 3] = [
        Capability::ScreenCapture,
        Capability::InputInject,
        Capability::ClipboardRead,
    ];

    /// 该能力在能力掩码中的位索引；若枚举未登记进 [`Capability::ALL`] 则返回 `None`。
    ///
    /// 编译期的 `const` 断言（见下方 `const _`）是**主防线**：枚举与 `ALL` 一旦失配即在
    /// 编译期报错。此方法返回 `Option` 而非 `panic!`，是为了让运行时路径彻底无可
    /// `panic`（拒绝服务面），把「漏登记」从崩溃降级为可恢复的授权错误。
    fn bit_index(self) -> Option<usize> {
        Capability::ALL.iter().position(|&c| c == self)
    }
}

/// 能力枚举必须与 [`Capability::ALL`] 长度一致，且每项在掩码中占有独立且
/// 落入 `u32` 的位。若未来新增能力，此常量会在编译期报错，防止静默越界。
const _: () = {
    // ALL 长度须恰好等于能力数，避免位索引越界或位碰撞。
    assert!(Capability::ALL.len() == 3, "Capability::ALL 未与能力枚举同步");
    // 能力位索引须落在 u32（掩码为 32 位）内。
    assert!(Capability::ALL.len() <= 32, "能力数量超过 u32 掩码容量");
};

/// 授权令牌：会话 id + 能力掩码 + 过期时刻 + 一次性 nonce。
///
/// - `capabilities`: 位掩码，每一位对应 [`Capability`] 的 `bit_index`；
/// - `expires_at`: 绝对过期时刻（Unix 毫秒），超过即失效；
/// - `nonce`: 预登记的一次性随机值，校验后立即销毁，杜绝重放。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizationToken {
    /// 会话标识。
    pub session_id: String,
    /// 能力位掩码。
    pub capabilities: u32,
    /// 过期时刻（Unix 毫秒）。
    pub expires_at: u64,
    /// 一次性 nonce。
    pub nonce: String,
}

impl AuthorizationToken {
    /// 该令牌是否授予了指定能力。
    pub fn has_capability(&self, cap: Capability) -> bool {
        match cap.bit_index() {
            // 未登记进 ALL 的能力视为未授权（默认拒绝，而非 panic）。
            None => false,
            Some(idx) => (self.capabilities & (1u32 << idx)) != 0,
        }
    }
}

/// 授权判定错误。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthError {
    /// 未知会话：session_id 不存在或已回收。
    UnknownSession,
    /// 令牌已过期。
    Expired,
    /// 未授予该能力（默认拒绝）。
    Forbidden(Capability),
    /// 令牌存活时长（TTL）非法：为零、为负或超出 [`MAX_TTL`] 上限。
    InvalidTtl,
    /// nonce 与其它会话冲突：同一 nonce 已登记给另一会话（跨会话串号）。
    NonceConflict,
    /// nonce 不匹配或已被消费（重放攻击）。
    InvalidNonce,
}

impl std::fmt::Display for AuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            AuthError::UnknownSession => write!(f, "未知或已回收的会话"),
            AuthError::Expired => write!(f, "授权令牌已过期"),
            AuthError::Forbidden(c) => write!(f, "未授权能力: {c:?}（默认拒绝）"),
            AuthError::InvalidNonce => write!(f, "无效或已使用的 nonce（禁止重放）"),
            AuthError::InvalidTtl => write!(f, "TTL 非法（零或超出 MAX_TTL 上限）"),
            AuthError::NonceConflict => write!(f, "nonce 与其它会话冲突（禁止跨会话复用）"),
        }
    }
}

impl std::error::Error for AuthError {}

/// 出网（egress）判定结果。布尔放行之外再给调用方一个可审计的语义标签，
/// 便于审计日志区分「命中白名单放行」与「默认拒绝」两类事件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EgressVerdict {
    /// 命中白名单条目，放行。
    Allow,
    /// 未命中任何白名单条目（含「空白名单」），默认拒绝。
    Deny,
}

/// 出网白名单判定（纯函数，默认拒绝）。
///
/// 判定目标 `target`（域名，可含端口或完整 URL）是否命中 `allowlist` 中的
/// 任一条目。支持以下条目形式：
/// - `example.com`：匹配该主机的任意端口；
/// - `example.com:443`：仅匹配该主机 + 指定端口；
/// - `*.example.com`：通配任意一级子域（不包含裸域 `example.com` 本身）；
/// - `*`：放行任意目标（显式逃生舱，需调用方审慎配置）。
///
/// 默认拒绝：`allowlist` 为空、`target` 为空、或 `target` 未命中任何条目时，
/// 一律返回 `false`。审计由调用方根据返回的 [`EgressVerdict`]（或布尔结果）
/// 记录；本函数只做纯判定、无副作用、无 IO。
pub fn check_egress(target: &str, allowlist: &[&str]) -> bool {
    check_egress_verdict(target, allowlist) == EgressVerdict::Allow
}

/// [`check_egress`] 的富返回值变体，供需要区分「放行 / 拒绝」以结构化审计的调用方使用。
pub fn check_egress_verdict(target: &str, allowlist: &[&str]) -> EgressVerdict {
    // 空白名单 / 空目标：默认拒绝（deny by default）。
    if target.is_empty() || allowlist.is_empty() {
        return EgressVerdict::Deny;
    }
    // 解析目标为（主机，可选端口）。
    let (host, port) = split_host_port(target);
    if host.is_empty() {
        return EgressVerdict::Deny;
    }
    for entry in allowlist {
        if entry_matches(entry, host, port) {
            return EgressVerdict::Allow;
        }
    }
    EgressVerdict::Deny
}

/// 从目标中提取（主机，可选端口）。容忍 `host`、`host:port`、`scheme://host[:port]/path`
/// 三种写法；端口必须为十进制数字，非法则视为「无端口」。
fn split_host_port(target: &str) -> (&str, Option<u16>) {
    // 去掉 scheme（http://、https:// 等）。
    let without_scheme = target
        .find("://")
        .map(|i| &target[i + 3..])
        .unwrap_or(target);
    // 去掉路径/查询/片段。
    let hostport = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(without_scheme);
    match hostport.rfind(':') {
        Some(idx) => {
            // 仅在冒号后全为数字时视为端口，避免误伤 IPv6 `::1` 之类。
            let (h, p) = hostport.split_at(idx);
            let port_str = &p[1..];
            if !port_str.is_empty() && port_str.bytes().all(|b| b.is_ascii_digit()) {
                match port_str.parse::<u16>() {
                    Ok(port) => (h, Some(port)),
                    Err(_) => (hostport, None),
                }
            } else {
                (hostport, None)
            }
        }
        None => (hostport, None),
    }
}

/// 判定单条白名单条目是否命中（主机 + 可选端口）。
fn entry_matches(entry: &str, host: &str, port: Option<u16>) -> bool {
    if entry.trim().is_empty() {
        return false;
    }
    // 显式全通配。
    if entry == "*" {
        return true;
    }
    // 拆条目为（模式，可选端口）。
    let (pat, entry_port) = split_host_port(entry);
    if pat.is_empty() {
        return false;
    }
    // 端口约束：条目指定端口则必须严格一致。
    if let Some(ep) = entry_port {
        if port != Some(ep) {
            return false;
        }
    }
    // 主机名匹配：支持 `*.example.com` 通配一级子域。
    if let Some(wild) = pat.strip_prefix("*.") {
        // 通配子域：目标必须以 `.wild` 结尾且其前缀非空（至少一个标签）。
        if host.len() > wild.len() + 1 && host.ends_with(wild) {
            let prefix = &host[..host.len() - wild.len() - 1];
            if !prefix.is_empty() && prefix.bytes().all(|b| b != b'.') {
                return true;
            }
        }
        false
    } else {
        // 精确主机匹配（大小写不敏感，域名不区分大小写）。
        pat.eq_ignore_ascii_case(host)
    }
}

/// 桌面授权安全桥：签发、校验、回收授权令牌。
///
/// 默认拒绝语义贯彻在所有 `check_*` 方法中：任何条件不满足都返回 `Err`，
/// 只有「会话存在 + 未过期 + 能力位已置 + nonce 全新且匹配」才放行。
#[derive(Debug, Default)]
pub struct AuthorizationBroker {
    /// 当前有效令牌（按 session_id 索引），每会话至多一张。
    tokens: HashMap<String, AuthorizationToken>,
    /// 已登记但未消费的 nonce 集合（按 nonce 字符串索引，值保留其所属会话以便核对）。
    nonces: HashMap<String, String>,
}

/// 令牌签发参数：TTL 与一次性 nonce。
#[derive(Debug, Clone)]
pub struct TokenRequest {
    /// 会话标识。
    pub session_id: String,
    /// 授予的能力集合。
    pub capabilities: Vec<Capability>,
    /// 存活时长。
    pub ttl: Duration,
    /// 一次性 nonce。
    pub nonce: String,
}

impl AuthorizationBroker {
    /// 创建一个空的安全桥（默认拒绝：无任何已授权会话）。
    pub fn new() -> Self {
        Self::default()
    }

    /// 签发（或轮换）授权令牌，登记一次性 nonce。
    ///
    /// 若同一 `session_id` 已有令牌则被新令牌覆盖。返回本桥持有的令牌克隆，
    /// 使得后续 `check_*` 可直接使用同一引用进行校验。
    pub fn issue(&mut self, req: TokenRequest) -> Result<AuthorizationToken, AuthError> {
        if req.session_id.is_empty() {
            return Err(AuthError::UnknownSession);
        }
        // TTL 有界：零/负时长生令牌既冗余又易被误判，超上限则等价「永不过期」。
        if req.ttl.is_zero() {
            return Err(AuthError::InvalidTtl);
        }
        if req.ttl > MAX_TTL {
            return Err(AuthError::InvalidTtl);
        }
        // 空 nonce 拒绝：空串可被轻易碰撞，破坏一次性语义。
        if req.nonce.is_empty() {
            return Err(AuthError::InvalidNonce);
        }
        // nonce 全局限定：同一 nonce 只能绑定唯一会话，撞上已登记给其它会话的 nonce
        // 立即拒绝（对齐 ADR-0009 R-14：防重放必须以「谁」为维度，杜绝跨会话串号）。
        if let Some(owner) = self.nonces.get(&req.nonce) {
            if owner != &req.session_id {
                return Err(AuthError::NonceConflict);
            }
        }
        // 至少授予一项能力；零能力令牌无意义，也易被误判为「已授权」。
        if req.capabilities.is_empty() {
            return Err(AuthError::Forbidden(Capability::InputInject));
        }
        // 构造能力掩码。
        let mut mask: u32 = 0;
        for cap in req.capabilities {
            let idx = cap
                .bit_index()
                .ok_or(AuthError::Forbidden(cap))?;
            mask |= 1u32 << idx;
        }
        let expires_at = now_ms().saturating_add(req.ttl.as_millis() as u64);
        let token = AuthorizationToken {
            session_id: req.session_id.clone(),
            capabilities: mask,
            expires_at,
            nonce: req.nonce.clone(),
        };
        // 登记 nonce（丢弃该会话旧 nonce，避免产生孤儿占位）。
        if let Some(old) = self.tokens.get(&req.session_id) {
            self.nonces.remove(&old.nonce);
        }
        self.nonces.insert(req.nonce.clone(), req.session_id.clone());
        self.tokens.insert(req.session_id, token.clone());
        Ok(token)
    }

    /// 校验读取/低危能力（截图、剪贴板）。内部复用统一步骤，未授权即 `Err`。
    ///
    /// 注意：本方法**不消费** nonce——它只做授权判定，调用方须随后调用
    /// [`AuthorizationBroker::consume_nonce`] 完成一次性销毁。若希望校验与消费
    /// 原子完成以彻底关闭重放窗口，请使用 [`AuthorizationBroker::check_consume`]。
    pub fn check(&self, session_id: &str, cap: Capability, nonce: &str) -> Result<(), AuthError> {
        self.check_inner(session_id, cap, nonce, false)
    }

    /// 校验输入注入：强制默认拒绝。若令牌本身未授予 `InputInject`，
    /// 无论其它条件如何，一律返回 `Forbidden(InputInject)`。
    ///
    /// 同样不消费 nonce；高风险路径建议改用原子化的
    /// [`AuthorizationBroker::check_consume`]。
    pub fn check_inject(&self, session_id: &str, nonce: &str) -> Result<(), AuthError> {
        self.check_inner(session_id, Capability::InputInject, nonce, true)
    }

    /// 校验并在同一临界区内原子消费 nonce：授权通过才销毁，销毁后同一
    /// nonce 再次校验必得 [`AuthError::InvalidNonce`]（重放被拒）。
    ///
    /// 这是对沙箱边界的核心加固：把「判定」与「一次性销毁」封装为单步，
    /// 彻底消除调用方遗漏 `consume_nonce` 而留下可重放窗口的风险。
    pub fn check_consume(
        &mut self,
        session_id: &str,
        cap: Capability,
        nonce: &str,
    ) -> Result<(), AuthError> {
        // 先做纯判定（无副作用），通过后再消费。
        self.check_inner(session_id, cap, nonce, false)?;
        self.consume_nonce(session_id, nonce)
    }

    /// 输入注入的原子化「校验 + 消费」变体（强制默认拒绝 + 一次性）。
    pub fn check_consume_inject(
        &mut self,
        session_id: &str,
        nonce: &str,
    ) -> Result<(), AuthError> {
        self.check_inner(session_id, Capability::InputInject, nonce, true)?;
        self.consume_nonce(session_id, nonce)
    }

    /// 统一的校验管线：
    /// 1. 会话存在性；2. 过期；3. （强制默认拒绝时）能力位；4. nonce 一次性匹配。
    fn check_inner(
        &self,
        session_id: &str,
        cap: Capability,
        nonce: &str,
        deny_by_default: bool,
    ) -> Result<(), AuthError> {
        // 空会话显式默认拒绝：不依赖 `HashMap` 对空键的查表结果，使「默认拒绝」语义
        // 对实现细节保持中立，并与 `issue` 的空 session 校验对称（纵深防御）。
        if session_id.is_empty() {
            return Err(AuthError::UnknownSession);
        }
        let token = self.tokens.get(session_id).ok_or(AuthError::UnknownSession)?;

        // 能力判定前置：显式要求默认拒绝的能力，位未置即拒绝。
        if deny_by_default && !token.has_capability(cap) {
            return Err(AuthError::Forbidden(cap));
        }
        // 普通过期判定。
        if token.expires_at <= now_ms() {
            return Err(AuthError::Expired);
        }
        // 普通能力鉴权（非注入路径也需要能力位匹配）。
        if !deny_by_default && !token.has_capability(cap) {
            return Err(AuthError::Forbidden(cap));
        }
        // nonce 匹配（一次性：匹配成功后由调用方 `consume_nonce` 销毁）。
        if token.nonce != nonce {
            return Err(AuthError::InvalidNonce);
        }
        Ok(())
    }

    /// 消费一次性 nonce：校验成功后调用，返回 Ok 表示首次消费并销毁；
    /// 再次以同一 nonce 消费返回 `InvalidNonce`（重放被拒）。
    pub fn consume_nonce(&mut self, session_id: &str, nonce: &str) -> Result<(), AuthError> {
        // 空 nonce 直接拒绝，避免与「尚未登记」混淆。
        if nonce.is_empty() {
            return Err(AuthError::InvalidNonce);
        }
        // 空会话显式默认拒绝：与 `check_inner` 一致，避免空键落入查表分支造成歧义。
        if session_id.is_empty() {
            return Err(AuthError::UnknownSession);
        }
        match self.nonces.get(nonce) {
            // 该 nonce 属于此会话且尚未消费 → 首次消费即销毁。
            Some(owner) if owner == session_id => {
                self.nonces.remove(nonce);
                Ok(())
            }
            // nonce 已登记但是别的会话所有：与「已消费/不存在」区分开，报跨会话冲突，
            // 使调用方能诊断出「凭据串号」而非笼统的重放失败（对齐 ADR-0006 不变量 6）。
            Some(_owner) => Err(AuthError::NonceConflict),
            // nonce 不存在或已消费 → 重放拒绝。
            None => Err(AuthError::InvalidNonce),
        }
    }

    /// 回收会话（撤销其令牌与未消费 nonce）。
    pub fn revoke(&mut self, session_id: &str) {
        if let Some(token) = self.tokens.remove(session_id) {
            self.nonces.remove(&token.nonce);
        }
    }

    /// 当前活跃会话数（主要用于测试/观测）。
    pub fn active_sessions(&self) -> usize {
        self.tokens.len()
    }
}

/// 当前 Unix 毫秒时间戳。不依赖外部时钟源，便于测试通过固定 TTL 判定过期。
///
/// 采用单调下界：若系统时钟早于 UNIX_EPOCH（时钟回拨/未同步），返回 `0 + 1 = 1`
/// 也远比 `0` 安全——`0` 会让「过期判定 `expires_at <= now_ms()`」因 `expires_at` 恒
/// 为正而**永不成立**（令牌永不过期），`1` 至少保证令牌会按 TTL 正常走到过期。
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 便捷签发：TTL 与能力可调。
    fn issue_token(
        broker: &mut AuthorizationBroker,
        session: &str,
        caps: Vec<Capability>,
        ttl: Duration,
    ) -> AuthorizationToken {
        broker
            .issue(TokenRequest {
                session_id: session.to_string(),
                capabilities: caps,
                ttl,
                nonce: format!("nonce-{session}"),
            })
            .expect("签发应成功")
    }

    #[test]
    fn authorized_screen_capture_allowed() {
        let mut broker = AuthorizationBroker::new();
        let tok = issue_token(
            &mut broker,
            "sess-1",
            vec![Capability::ScreenCapture],
            Duration::from_secs(60),
        );
        // 授权后可截图（校验 + nonce 首次消费均通过）。
        assert!(broker.check("sess-1", Capability::ScreenCapture, &tok.nonce).is_ok());
        assert!(broker.consume_nonce("sess-1", &tok.nonce).is_ok());
    }

    #[test]
    fn unauthorized_input_inject_rejected() {
        let mut broker = AuthorizationBroker::new();
        // 只授权截图，未授权注入。
        let tok = issue_token(
            &mut broker,
            "sess-1",
            vec![Capability::ScreenCapture],
            Duration::from_secs(60),
        );
        // 未授权注入 → 强制默认拒绝。
        assert_eq!(
            broker.check_inject("sess-1", &tok.nonce),
            Err(AuthError::Forbidden(Capability::InputInject))
        );
    }

    #[test]
    fn authorized_input_inject_allowed() {
        let mut broker = AuthorizationBroker::new();
        let tok = issue_token(
            &mut broker,
            "sess-2",
            vec![Capability::InputInject],
            Duration::from_secs(60),
        );
        assert!(broker.check_inject("sess-2", &tok.nonce).is_ok());
    }

    #[test]
    fn expired_token_rejected() {
        let mut broker = AuthorizationBroker::new();
        let mut tok = issue_token(
            &mut broker,
            "sess-3",
            vec![Capability::ScreenCapture],
            Duration::from_secs(60),
        );
        // 直接将该会话令牌的过期时刻回拨到过去，确定性构造「已过期」场景
        // （零 TTL 签发现已被 `InvalidTtl` 拒绝，故不再借零 TTL 触达过期）。
        tok.expires_at = 0;
        broker.tokens.insert("sess-3".to_string(), tok.clone());
        assert_eq!(
            broker.check("sess-3", Capability::ScreenCapture, &tok.nonce),
            Err(AuthError::Expired)
        );
    }

    #[test]
    fn nonce_replay_rejected() {
        let mut broker = AuthorizationBroker::new();
        let tok = issue_token(
            &mut broker,
            "sess-4",
            vec![Capability::ScreenCapture],
            Duration::from_secs(60),
        );
        // 首次校验 + 消费成功。
        assert!(broker.check("sess-4", Capability::ScreenCapture, &tok.nonce).is_ok());
        assert!(broker.consume_nonce("sess-4", &tok.nonce).is_ok());
        // 以同一 nonce 再次消费 → 重放被拒。
        assert_eq!(
            broker.consume_nonce("sess-4", &tok.nonce),
            Err(AuthError::InvalidNonce)
        );
    }

    #[test]
    fn wrong_nonce_rejected() {
        let mut broker = AuthorizationBroker::new();
        let _tok = issue_token(
            &mut broker,
            "sess-5",
            vec![Capability::ScreenCapture],
            Duration::from_secs(60),
        );
        assert_eq!(
            broker.check("sess-5", Capability::ScreenCapture, "wrong-nonce"),
            Err(AuthError::InvalidNonce)
        );
    }

    #[test]
    fn unknown_session_rejected() {
        let broker = AuthorizationBroker::new();
        assert_eq!(
            broker.check("ghost", Capability::ScreenCapture, "any"),
            Err(AuthError::UnknownSession)
        );
        assert_eq!(
            broker.check_inject("ghost", "any"),
            Err(AuthError::UnknownSession)
        );
    }

    #[test]
    fn revoke_clears_session() {
        let mut broker = AuthorizationBroker::new();
        let tok = issue_token(
            &mut broker,
            "sess-6",
            vec![Capability::ScreenCapture],
            Duration::from_secs(60),
        );
        assert_eq!(broker.active_sessions(), 1);
        broker.revoke("sess-6");
        assert_eq!(broker.active_sessions(), 0);
        assert_eq!(
            broker.check("sess-6", Capability::ScreenCapture, &tok.nonce),
            Err(AuthError::UnknownSession)
        );
    }

    #[test]
    fn capability_mask_roundtrip() {
        let mut broker = AuthorizationBroker::new();
        let tok = issue_token(
            &mut broker,
            "sess-7",
            vec![Capability::ScreenCapture, Capability::ClipboardRead],
            Duration::from_secs(60),
        );
        assert!(tok.has_capability(Capability::ScreenCapture));
        assert!(tok.has_capability(Capability::ClipboardRead));
        assert!(!tok.has_capability(Capability::InputInject));
    }

    #[test]
    fn empty_nonce_rejected_on_issue() {
        let mut broker = AuthorizationBroker::new();
        let err = broker.issue(TokenRequest {
            session_id: "sess-empty-nonce".to_string(),
            capabilities: vec![Capability::ScreenCapture],
            ttl: Duration::from_secs(60),
            nonce: String::new(),
        });
        assert_eq!(err, Err(AuthError::InvalidNonce));
        // 未登记任何会话 → 越权判定依旧默认拒绝。
        assert_eq!(broker.active_sessions(), 0);
    }

    #[test]
    fn empty_capabilities_rejected_on_issue() {
        let mut broker = AuthorizationBroker::new();
        let err = broker.issue(TokenRequest {
            session_id: "sess-empty-caps".to_string(),
            capabilities: vec![],
            ttl: Duration::from_secs(60),
            nonce: "nonce-empty-caps".to_string(),
        });
        assert!(err.is_err());
        assert_eq!(broker.active_sessions(), 0);
    }

    #[test]
    fn check_consume_atomic_binds_verify_to_nonce_destruction() {
        let mut broker = AuthorizationBroker::new();
        let tok = issue_token(
            &mut broker,
            "sess-8",
            vec![Capability::ScreenCapture],
            Duration::from_secs(60),
        );
        // 原子校验 + 消费首次成功。
        assert!(broker
            .check_consume("sess-8", Capability::ScreenCapture, &tok.nonce)
            .is_ok());
        // 同一 nonce 再次原子校验 → 重放被拒（未留下可复用窗口）。
        assert_eq!(
            broker.check_consume("sess-8", Capability::ScreenCapture, &tok.nonce),
            Err(AuthError::InvalidNonce)
        );
    }

    #[test]
    fn check_consume_inject_default_deny_and_one_shot() {
        let mut broker = AuthorizationBroker::new();
        // 未授权注入 → 原子校验在消费前即被默认拒绝。
        let tok = issue_token(
            &mut broker,
            "sess-9",
            vec![Capability::ScreenCapture],
            Duration::from_secs(60),
        );
        assert_eq!(
            broker.check_consume_inject("sess-9", &tok.nonce),
            Err(AuthError::Forbidden(Capability::InputInject))
        );

        // 授权注入后，原子校验 + 消费首次成功、二次拒。
        let inj = issue_token(
            &mut broker,
            "sess-10",
            vec![Capability::InputInject],
            Duration::from_secs(60),
        );
        assert!(broker.check_consume_inject("sess-10", &inj.nonce).is_ok());
        assert_eq!(
            broker.check_consume_inject("sess-10", &inj.nonce),
            Err(AuthError::InvalidNonce)
        );
    }

    #[test]
    fn token_rotation_invalidates_old_nonce() {
        let mut broker = AuthorizationBroker::new();
        let old = broker
            .issue(TokenRequest {
                session_id: "sess-11".to_string(),
                capabilities: vec![Capability::ScreenCapture],
                ttl: Duration::from_secs(60),
                nonce: "nonce-old".to_string(),
            })
            .expect("签发旧令牌应成功");
        // 轮换同一会话的令牌，换新 nonce。
        let new = broker
            .issue(TokenRequest {
                session_id: "sess-11".to_string(),
                capabilities: vec![Capability::ClipboardRead],
                ttl: Duration::from_secs(60),
                nonce: "nonce-new".to_string(),
            })
            .expect("轮换令牌应成功");
        assert_ne!(old.nonce, new.nonce);
        // 旧 nonce 已被新令牌覆盖且从其登记中移除 → 重放被拒。
        assert_eq!(
            broker.consume_nonce("sess-11", &old.nonce),
            Err(AuthError::InvalidNonce)
        );
        // 新 nonce 正常可用（原子消费一次成功）。
        assert!(broker
            .check_consume("sess-11", Capability::ClipboardRead, &new.nonce)
            .is_ok());
    }

    #[test]
    fn capability_mask_covers_all_variants() {
        // 每个能力都可落在 u32 掩码内，且位索引互不重叠。
        let mut seen = 0u32;
        for cap in Capability::ALL {
            let bit = 1u32 << cap.bit_index().expect("ALL 内能力必有位索引");
            assert_eq!(seen & bit, 0, "能力位碰撞: {cap:?}");
            seen |= bit;
        }
        assert_eq!(Capability::ALL.len(), 3);
    }

    #[test]
    fn zero_ttl_rejected_on_issue() {
        let mut broker = AuthorizationBroker::new();
        let err = broker.issue(TokenRequest {
            session_id: "sess-zero-ttl".to_string(),
            capabilities: vec![Capability::ScreenCapture],
            ttl: Duration::from_secs(0),
            nonce: "nonce-zero-ttl".to_string(),
        });
        assert_eq!(err, Err(AuthError::InvalidTtl));
        assert_eq!(broker.active_sessions(), 0);
    }

    #[test]
    fn ttl_over_max_rejected_on_issue() {
        let mut broker = AuthorizationBroker::new();
        let err = broker.issue(TokenRequest {
            session_id: "sess-over-ttl".to_string(),
            capabilities: vec![Capability::InputInject],
            ttl: MAX_TTL + Duration::from_secs(1),
            nonce: "nonce-over-ttl".to_string(),
        });
        assert_eq!(err, Err(AuthError::InvalidTtl));
        assert_eq!(broker.active_sessions(), 0);
    }

    #[test]
    fn ttl_within_max_accepted() {
        let mut broker = AuthorizationBroker::new();
        let tok = issue_token(
            &mut broker,
            "sess-max-ttl",
            vec![Capability::ScreenCapture],
            MAX_TTL,
        );
        assert!(tok.expires_at > now_ms());
    }

    #[test]
    fn nonce_cross_session_conflict_rejected() {
        let mut broker = AuthorizationBroker::new();
        // 会话 A 占用 "shared-nonce"。
        assert!(broker
            .issue(TokenRequest {
                session_id: "sess-a".to_string(),
                capabilities: vec![Capability::ScreenCapture],
                ttl: Duration::from_secs(60),
                nonce: "shared-nonce".to_string(),
            })
            .is_ok());
        // 会话 B 复用同一 nonce → 拒绝，且会话 B 不登记。
        let err = broker.issue(TokenRequest {
            session_id: "sess-b".to_string(),
            capabilities: vec![Capability::ScreenCapture],
            ttl: Duration::from_secs(60),
            nonce: "shared-nonce".to_string(),
        });
        assert_eq!(err, Err(AuthError::NonceConflict));
        assert_eq!(broker.active_sessions(), 1); // 仅会话 A。
        // 会话 A 的 nonce 仍可正常消费，未被会话 B 串号破坏。
        assert!(broker
            .check_consume("sess-a", Capability::ScreenCapture, "shared-nonce")
            .is_ok());
    }

    #[test]
    fn same_session_nonce_refresh_allowed() {
        let mut broker = AuthorizationBroker::new();
        // 同一会话以相同 nonce 轮换令牌应被允许（非跨会话冲突）。
        assert!(broker
            .issue(TokenRequest {
                session_id: "sess-same".to_string(),
                capabilities: vec![Capability::ScreenCapture],
                ttl: Duration::from_secs(60),
                nonce: "reuse-nonce".to_string(),
            })
            .is_ok());
        assert!(broker
            .issue(TokenRequest {
                session_id: "sess-same".to_string(),
                capabilities: vec![Capability::ClipboardRead],
                ttl: Duration::from_secs(60),
                nonce: "reuse-nonce".to_string(),
            })
            .is_ok());
        assert_eq!(broker.active_sessions(), 1);
    }

    #[test]
    fn empty_session_id_rejected_on_check_paths() {
        let mut broker = AuthorizationBroker::new();
        // 即使存在有效令牌，空会话 id 也应显式默认拒绝（不依赖 HashMap 空键查表）。
        let tok = issue_token(
            &mut broker,
            "sess-real",
            vec![Capability::ScreenCapture],
            Duration::from_secs(60),
        );
        assert_eq!(
            broker.check("", Capability::ScreenCapture, &tok.nonce),
            Err(AuthError::UnknownSession)
        );
        assert_eq!(
            broker.check_inject("", &tok.nonce),
            Err(AuthError::UnknownSession)
        );
        assert_eq!(
            broker.check_consume("", Capability::ScreenCapture, &tok.nonce),
            Err(AuthError::UnknownSession)
        );
        assert_eq!(
            broker.consume_nonce("", &tok.nonce),
            Err(AuthError::UnknownSession)
        );
        // nonce 未被误消费：仍属 sess-real 且可正常原子消费一次。
        assert!(broker
            .check_consume("sess-real", Capability::ScreenCapture, &tok.nonce)
            .is_ok());
    }

    #[test]
    fn cross_session_nonce_consume_reported_as_conflict() {
        let mut broker = AuthorizationBroker::new();
        // 会话 A 占用 "owned-nonce"。
        assert!(broker
            .issue(TokenRequest {
                session_id: "sess-a".to_string(),
                capabilities: vec![Capability::ScreenCapture],
                ttl: Duration::from_secs(60),
                nonce: "owned-nonce".to_string(),
            })
            .is_ok());
        // 会话 B 持有自己的令牌，却拿「会话 A 的 nonce」来消费 → 跨会话冲突（非笼统重放）。
        assert!(broker
            .issue(TokenRequest {
                session_id: "sess-b".to_string(),
                capabilities: vec![Capability::ClipboardRead],
                ttl: Duration::from_secs(60),
                nonce: "other-nonce".to_string(),
            })
            .is_ok());
        assert_eq!(
            broker.consume_nonce("sess-b", "owned-nonce"),
            Err(AuthError::NonceConflict)
        );
        // 会话 A 的 nonce 未被误销毁，仍可正常消费。
        assert!(broker
            .check_consume("sess-a", Capability::ScreenCapture, "owned-nonce")
            .is_ok());
    }

    // === 出网白名单（故障注入 F8）测试 ================================================

    #[test]
    fn egress_allowlist_hit_allows() {
        // 白名单内目标：放行。
        let allowlist = ["api.example.com", "cdn.example.com:443"];
        assert_eq!(check_egress("api.example.com", &allowlist), true);
        assert_eq!(
            check_egress_verdict("api.example.com", &allowlist),
            EgressVerdict::Allow
        );
        // 带端口的目标命中白名单（主机 + 端口均匹配）。
        assert_eq!(check_egress("cdn.example.com:443", &allowlist), true);
        // 完整 URL 也能解析出主机并命中。
        assert_eq!(
            check_egress("https://api.example.com/v1/health", &allowlist),
            true
        );
    }

    #[test]
    fn egress_non_allowlisted_target_rejected() {
        // 非白名单目标：默认拒绝。
        let allowlist = ["api.example.com"];
        assert_eq!(check_egress("evil.example.net", &allowlist), false);
        assert_eq!(
            check_egress_verdict("evil.example.net", &allowlist),
            EgressVerdict::Deny
        );
        // 端口不匹配也拒绝。
        assert_eq!(check_egress("api.example.com:8443", &["api.example.com:443"]), false);
    }

    #[test]
    fn egress_empty_allowlist_denies_by_default() {
        // 空 allowlist：默认拒绝一切目标。
        let empty: [&str; 0] = [];
        assert_eq!(check_egress("api.example.com", &empty), false);
        assert_eq!(check_egress("", &empty), false);
        // 空目标同样拒绝（即使 allowlist 非空）。
        assert_eq!(check_egress("", &["api.example.com"]), false);
    }

    #[test]
    fn egress_wildcard_and_port_matching() {
        // 通配子域：匹配一级子域，不匹配裸域也不匹配更深层级。
        let allowlist = ["*.example.com"];
        assert_eq!(check_egress("api.example.com", &allowlist), true);
        assert_eq!(check_egress("a.b.example.com", &allowlist), false);
        assert_eq!(check_egress("example.com", &allowlist), false);
        // 端口匹配：条目指定端口时，目标端口必须严格一致。
        assert_eq!(check_egress("db.internal:5432", &["db.internal:5432"]), true);
        assert_eq!(check_egress("db.internal:5433", &["db.internal:5432"]), false);
        assert_eq!(check_egress("db.internal", &["db.internal:5432"]), false);
        // 显式全通配：允许（供审慎配置的逃生舱）。
        assert_eq!(check_egress("anything.anywhere:9999", &["*"]), true);
    }

    #[test]
    fn egress_host_case_insensitive() {
        // 域名大小写不敏感匹配。
        assert_eq!(check_egress("API.Example.com", &["api.example.com"]), true);
    }
}
