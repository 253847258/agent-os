// 输出脱敏：过滤进入模型的密钥/令牌/剪贴板明文。
import type { ExtensionAPI } from '@earendil-works/pi-coding-agent';

/**
 * 需要打码的敏感模式表。
 * 每条正则用一个捕获组保护「需要替换的核心内容」，配合 replace 逻辑打码。
 * 覆盖：PEM 私钥块（-----BEGIN ... KEY-----）、bearer/token= 形式的令牌、
 * OpenAI 风格 sk- 密钥、AWS AKIA 访问密钥。
 */
const SECRET_PATTERNS: readonly { name: string; re: RegExp }[] = [
  {
    name: 'pem_private_key',
    // 匹配 -----BEGIN * KEY----- ... -----END * KEY----- 整块（含可能的标签）
    re: /-----BEGIN\s+[A-Z0-9 ]*\bPRIVATE\s+KEY\s*-----[\s\S]*?-----END\s+[A-Z0-9 ]*\bPRIVATE\s+KEY\s*-----/g,
  },
  {
    name: 'bearer_token',
    // bearer 后跟 token（大小写不敏感，允许下划线/连字符，等号可选）。
    // 只打码 token 本身，保留前面的 "bearer " 标签以便定位。
    re: /(?<=bearer\s+)[a-z0-9._~+/=-]{8,}/gi,
  },
  {
    name: 'token_kv',
    // token= 形式（含 access_token、api_token 等前缀，避免误伤普通数字）
    re: /\b([a-z_]*token[a-z_]*)\s*=\s*["']?[a-z0-9._~+/=-]{8,}["']?/gi,
  },
  {
    name: 'openai_sk',
    // OpenAI/类 OpenAI 的 sk- 密钥（以及 sk-proj- 项目密钥）
    re: /\bsk-(?:proj-)?[A-Za-z0-9_-]{12,}\b/g,
  },
  {
    name: 'aws_akia',
    // AWS 访问密钥 ID：AKIA/ASIA 前缀 + 16 位大写字母数字
    re: /\b(?:AKIA|ASIA)[A-Z0-9]{16}\b/g,
  },
];

/** 打码占位符（避免泄露长度/首尾等可推测信息）。 */
const MASK = '[REDACTED]';

/**
 * 对文本中的密钥/令牌进行打码。
 * 按模式顺序依次匹配并替换为 [REDACTED]，保证同一文本多处命中都被处理。
 *
 * @param text 待脱敏的原始文本
 * @returns 打码后的文本；输入为空时原样返回
 */
export function redactSecrets(text: string): string {
  if (typeof text !== 'string' || text.length === 0) {
    return text;
  }
  let out = text;
  for (const { re } of SECRET_PATTERNS) {
    out = out.replace(re, MASK);
  }
  return out;
}

/**
 * 默认扩展入口。
 *
 * 思路：订阅 tool_result 事件，在工具结果进入模型上下文前对其中的文本字段
 * 做 redactSecrets 打码，避免密钥/令牌明文回传模型或被下游记录。
 */
export default function (pi: ExtensionAPI) {
  pi.on('tool_result', async (event) => {
    // 只读脱敏：对结果中的文本内容做打码，不破坏事件结构其它字段。
    const e = event as unknown as {
      content?: unknown;
      result?: { content?: unknown };
    };
    const c = e.content ?? e.result?.content;
    if (typeof c === 'string') {
      (e as { content?: string }).content = redactSecrets(c);
    }
    void event;
    return undefined;
  });
}

// ========================= 单元测试 =========================
import { describe, it } from 'node:test';
import assert from 'node:assert/strict';

describe('redactSecrets', () => {
  it('打码 PEM 私钥块', () => {
    const input = `x\n-----BEGIN RSA PRIVATE KEY-----\nMIIEowIBAAKCAQEA...\n-----END RSA PRIVATE KEY-----\ny`;
    const got = redactSecrets(input);
    assert.ok(!got.includes('BEGIN RSA PRIVATE KEY'));
    assert.ok(got.includes('[REDACTED]'));
  });
  it('打码 bearer 令牌', () => {
    const out = redactSecrets('Authorization: Bearer abcDEF123.xyz-987');
    assert.ok(!out.includes('abcDEF123.xyz-987'));
    assert.ok(out.includes('[REDACTED]'));
    assert.ok(out.includes('Bearer'));
  });
  it('打码 token= 形式', () => {
    assert.ok(redactSecrets('access_token=abcDEF12345678').includes('[REDACTED]'));
  });
  it('打码 sk- 密钥', () => {
    const out = redactSecrets('key sk-abcDEF1234567890xyz done');
    assert.ok(!out.includes('sk-abcDEF'));
    assert.ok(out.includes('[REDACTED]'));
  });
  it('打码 AKIA 密钥', () => {
    const key = 'AKIAIOSFODNN7EXAMPLE';
    assert.ok(redactSecrets(`cred ${key} end`).includes('[REDACTED]'));
    assert.ok(!redactSecrets(`cred ${key} end`).includes('AKIA'));
  });
  it('普通文本保持不变', () => {
    assert.equal(redactSecrets('hello world 123'), 'hello world 123');
    assert.equal(redactSecrets(''), '');
  });
});
