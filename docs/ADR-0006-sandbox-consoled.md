# ADR-0006 · 执行器隔离 + 桌面输入走安全授权桥

- 状态：**提议** · 日期：2026-12-24

## 决策
默认 `systemd-run` 瞬时沙箱（专用用户/组、只读根、PrivateTmp、NoNewPrivileges、SystemCallFilter、IPAddressDeny、cgroup 限额）；镜像化任务用 rootless 容器；桌面输入/截图不经 xdotool 旁路，走 `ais-consoled` 安全桥（合成器授权），评估 OpenShell（NVIDIA）作更强内核级策略候选。

## 验证
红队：访问控制面 socket、读宿主 home、`/etc/shadow`、绕白名单出网、改只读根、提权、旁路注入键鼠、跨 Run 访问。

## 安全不变量（`ais-consoled` 纯逻辑边界，M2 加固）

安全桥的授权层（`services/ais-consoled/src/lib.rs`）在尚未接入真实合成器/系统调用
前，必须独自守住以下**默认拒绝**不变量；任何一条被破坏都视为越界：

1. **原子化 nonce 消费**：授权判定与一次性销毁必须可由单步方法完成
   （`AuthorizationBroker::check_consume` / `check_consume_inject`）。单独 `check`
   后遗漏 `consume_nonce` 会留下可重放的窗口，因此高风险路径强制走原子接口。
2. **非空不变量**：空 nonce 与空能力集合一律拒绝签发（`issue` 返回 `Err`），杜绝
   可碰撞 nonce 与「零能力却看似已授权」的令牌。
3. **单调时钟下界**：过期判定不得因系统时钟早于 UNIX_EPOCH（时钟回拨/未同步）而
   使令牌「永不过期」；实现采用 `now_ms()` 的单调下界（`unwrap_or(1)` 而非 `0`）。
4. **能力枚举溢出防护**：能力位索引以 `Capability::ALL` 长度为基准，新增能力漏登记
   在编译期（`const` 断言）暴露，而非运行时 `panic` 造成拒绝服务面；能力总数受
   `u32` 掩码容量（≤32）约束。
5. **令牌轮换失效旧 nonce**：同一会话重新签发令牌时，旧 nonce 必须从其登记中移除，
   防止旧 nonce 在令牌轮换后仍被消费（重放）。
6. **nonce 全局唯一绑定（跨会话防串号）**：nonce 一经登记即绑定唯一会话；`issue` 撞上
   已登记给**其它**会话的同一 nonce 时必须返回错误，而非静默覆盖其登记。这延续了
   ADR-0009（R-14）「防重放必须以『谁』为维度」的结论，杜绝跨会话复用同一凭据使一次性
   语义弱化；同一会话以相同 nonce 轮换令牌仍被允许（非冲突）。
7. **TTL 有界**：令牌存活时长受 `MAX_TTL`（10 分钟）硬上限约束，`issue` 拒绝零 TTL
   与超上限 TTL（返回 `AuthError::InvalidTtl`）。审批矩阵（规划 7.2）要求高危操作受控，
   超长寿命令牌等价「绕过到期回收」；零 TTL 既冗余又易被误判为未过期。
8. **运行时路径无可 panic 的能力映射**：`Capability::bit_index` 由 `panic!` 改为返回
   `Option<usize>`，未登记进 `Capability::ALL` 的能力在 `has_capability`/`issue` 中被
   降级为「默认拒绝」而非崩溃。编译期 `const` 断言仍是主防线；此为纵深防御，消除
   `panic` 造成的拒绝服务面（对齐不变量 4 的「而非运行时 panic」承诺）。
9. **空会话/空凭据显式默认拒绝**：`check_inner`（`check`/`check_inject`/`check_consume`/
   `check_consume_inject` 的共享管线）与 `consume_nonce` 对空 `session_id` 显式返回
   `AuthError::UnknownSession`，不依赖 `HashMap` 对空键的查表结果，使「默认拒绝」语义
   对实现细节中立，并与 `issue` 的空会话校验对称（纵深防御）。
10. **跨会话消费可诊断**：`consume_nonce` 区分三种 nonce 状态——`some`（属于本会话，
    首次消费即销毁）、`some`（属**其它**会话 → `AuthError::NonceConflict`）、`none`
    （不存在/已消费 → `AuthError::InvalidNonce`）。这使「其它会话的凭据被拿来做一次性
    消费」被明确报为跨会话冲突，而非笼统重放失败，延续了不变量 6「防重放以『谁』为
    维度」的诊断能力。

## TODO（M2 后续，超出纯逻辑层）
- `consume_nonce` 目前是 `&mut self` 的内存内临界区；多线程/跨进程接入时需替换为
  真正的原子原语或单一控制面 socket 串行化。
- 真实合成器授权（如 OpenShell 内核级策略）接入后，`Capability` 需扩展
  `WindowFocus`、`ScreenshotRegion` 等更细粒度能力，届时同步更新 `Capability::ALL`
  及其编译期断言。
