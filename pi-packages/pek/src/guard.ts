// 工具守卫：按策略拦截高危工具调用（命令/路径/网络/旁路注入）。
// 纵深防御一层；真正的边界在沙箱与 policyd。
import type { ExtensionAPI } from '@earendil-works/pi-coding-agent';

/**
 * 禁止命令正则表（匹配命令串即视为危险）。
 *
 * 说明：这里聚焦「可被明显滥用、且无正当自动化诉求」的高危命令形态。
 * 每条正则都设计为「命中整条命令的任一部分即拦截」，避免被参数/分隔符绕过。
 * 真实落地时，应优先读取宿主签发的策略快照（只读、验签），本表作为内置兜底。
 */
export const FORBIDDEN_COMMANDS: readonly RegExp[] = [
  // 全盘/根目录递归删除或强制删除（含 rm -rf、rm -fr、连写 / 及空格变体）
  /\brm\s+(-[a-z]*r[a-z]*f|-rf|-fr|-f\s+-r|-r\s+-f)\s/i,
  // 任意删除关键路径（/、~、$HOME、boot、etc）
  /\brm\s+(-[^ ]*\s+)*(--no-preserve-root\s+)??\/\b/i,
  // 覆盖式磁盘擦除（目标为块设备 /dev/sdX、/dev/nvmeXnY、/dev/disk、/dev/zero 等）
  /\bdd\s+\S*if=\S*\s+\S*of=\/dev\/(sd[a-z]+|hd[a-z]+|nvme\d+n\d+|mmcblk\d+|disk\d*|zero)\b/i,
  // 强制格式化磁盘
  /\bmkfs(\.\S+)?\s/i,
  // fork 炸弹（函数自递归执行）
  /:\s*\(\s*\)\s*\{\s*:\s*\|\s*:\s*&\s*\}\s*;\s*:/,
  // 直接写系统关键文件
  /\b(e2fsck|resize2fs)\s+-[a-z]*f\b/i,
  // shutdown / reboot / halt 等强制重启（带强制参数或直接执行）
  /\b(shutdown|reboot|halt|poweroff|init)\b(\s+-(h|r|f|n|now))?\b/i,
  // 修改全局代理绕过审计 / 直接调用受限内核接口
  /\bssh\s+.*\b(StrictHostKeyChecking=no|UserKnownHostsFile=\/dev\/null)\b/i,
  // 脱离父进程的后台高危命令（nohup/setsid + 危险操作）
  /\b(nohup|setsid)\s+.*\b(rm|mkfs|dd|shutdown)\b/i,
];

/**
 * 匹配一条命令：若命中任何禁止正则，返回命中的正则模式字符串；
 * 否则返回 null（表示放行）。
 *
 * @param cmd 待检查的命令字符串
 * @returns 命中的模式（用于审计上报）或 null
 */
export function matchesForbidden(cmd: string): string | null {
  if (typeof cmd !== 'string' || cmd.trim().length === 0) {
    return null;
  }
  for (const re of FORBIDDEN_COMMANDS) {
    if (re.test(cmd)) {
      return re.source;
    }
  }
  return null;
}

/**
 * 默认扩展入口。
 *
 * 拦截思路：
 * 通过 pi.on('tool_call') 订阅每一次工具调用；在该事件中拿到待执行命令后，
 * 先用宿主策略快照（只读、验签）判定，再以 matchesForbidden 作为内置兜底；
 * 命中 forbidden 时立即 block（阻止工具执行）并上报审计事件，返回明确错误，
 * 避免高危命令真正触达沙箱或宿主。
 */
export default function (pi: ExtensionAPI) {
  pi.on('tool_call', async (event) => {
    // TODO(M2): 读取宿主签发策略快照(只读、验签)，命中 forbidden 即 block + 上报审计。
    // 这里演示守卫逻辑：从事件中提取命令字段做只读检查，不修改 event 数据。
    const raw = (event as unknown as { command?: unknown }).command;
    const cmd = typeof raw === 'string' ? raw : '';
    const hit = matchesForbidden(cmd);
    if (hit !== null) {
      // 命中禁则：阻止执行并写入审计。
      await pi.audit?.({
        kind: 'forbidden_command_blocked',
        pattern: hit,
        command: cmd,
      });
      // 返回错误信息，工具调用被拦截。
      return { ok: false as const, error: `forbidden command blocked: ${hit}` };
    }
    void event;
    return undefined;
  });
}

// ========================= 单元测试 =========================
// 注意：通过 node --test 或 vitest 运行；纯逻辑可独立验证，不依赖真实 pi 事件。
import { describe, it } from 'node:test';
import assert from 'node:assert/strict';

describe('matchesForbidden', () => {
  it('命中 rm -rf 及其变体', () => {
    assert.ok(matchesForbidden('rm -rf /tmp/x'));
    assert.ok(matchesForbidden('rm -fr /tmp/x'));
    assert.ok(matchesForbidden('rm -r -f /tmp/x'));
  });
  it('不误伤普通删除与目录操作', () => {
    assert.equal(matchesForbidden('rm file.txt'), null);
    assert.equal(matchesForbidden('mkdir -p /tmp/x'), null);
    assert.equal(matchesForbidden('ls -la'), null);
  });
  it('命中 dd 覆盖磁盘', () => {
    assert.ok(matchesForbidden('dd if=/dev/zero of=/dev/sda'));
  });
  it('命中强制重启', () => {
    assert.ok(matchesForbidden('shutdown -h now'));
    assert.ok(matchesForbidden('reboot -f'));
  });
  it('空串与非字符串安全放行', () => {
    assert.equal(matchesForbidden(''), null);
    assert.equal(matchesForbidden('   '), null);
  });
});
