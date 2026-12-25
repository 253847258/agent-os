// 用量遥测：上报轮次/token/耗时供预算闸门；执行器不读取控制接口。
import type { ExtensionAPI } from '@earendil-works/pi-coding-agent';

/** 单次用量记录：一次执行回合的累计资源消耗。 */
export interface UsageRecord {
  /** 回合唯一标识（由执行器签发，用于去重与关联）。 */
  runId: string;
  /** 已消耗的模型轮次（turn）数。 */
  turns: number;
  /** 累计输入 token 数。 */
  inputTokens: number;
  /** 累计输出 token 数。 */
  outputTokens: number;
  /** 累计墙钟耗时（毫秒）。 */
  wallMs: number;
  /** 累计失败次数。 */
  failures: number;
  /** 记录产生的时间戳（Unix 毫秒）。 */
  at: number;
}

/** 从空记录开始的零值工厂。 */
export function emptyUsage(runId: string): UsageRecord {
  return {
    runId,
    turns: 0,
    inputTokens: 0,
    outputTokens: 0,
    wallMs: 0,
    failures: 0,
    at: Date.now(),
  };
}

/** 一段增量用量（用于单次事件上抛后累加）。 */
export interface UsageDelta {
  turns?: number;
  inputTokens?: number;
  outputTokens?: number;
  wallMs?: number;
  failures?: number;
}

/**
 * 将一段增量累加进已有记录，返回新的累计记录（不可变，不修改入参）。
 *
 * @param acc 当前累计记录
 * @param delta 本次增量
 * @returns 累加后的新记录
 */
export function accumulate(acc: UsageRecord, delta: UsageDelta): UsageRecord {
  return {
    ...acc,
    turns: acc.turns + (delta.turns ?? 0),
    inputTokens: acc.inputTokens + (delta.inputTokens ?? 0),
    outputTokens: acc.outputTokens + (delta.outputTokens ?? 0),
    wallMs: acc.wallMs + (delta.wallMs ?? 0),
    failures: acc.failures + (delta.failures ?? 0),
    at: Date.now(),
  };
}

/** 求总 token（输入+输出）。 */
export function totalTokens(acc: UsageRecord): number {
  return acc.inputTokens + acc.outputTokens;
}

/**
 * 默认扩展入口：订阅用量类事件，把增量累加进内存表并上报遥测。
 * 说明：执行器不读取控制接口——这里的记录只用于「预算闸门」的只读判断与遥测上报。
 */
export default function (pi: ExtensionAPI) {
  // 以 runId 为键的内存累计表（仅演示逻辑，不接真实存储）。
  const table = new Map<string, UsageRecord>();

  pi.on('usage', async (event) => {
    const e = event as unknown as {
      runId?: string;
      usage?: UsageDelta;
    };
    const runId = e.runId ?? 'default';
    const acc = table.get(runId) ?? emptyUsage(runId);
    const next = accumulate(acc, e.usage ?? {});
    table.set(runId, next);

    // 上报遥测（真实实现会经由 pi 的遥测通道，这里只调用钩子）。
    await pi.telemetry?.('usage', { ...next, totalTokens: totalTokens(next) });
    void event;
    return undefined;
  });
  void pi;
}

// ========================= 单元测试 =========================
import { describe, it } from 'node:test';
import assert from 'node:assert/strict';

describe('usage accumulate', () => {
  it('空记录累加后字段正确', () => {
    const acc = emptyUsage('r1');
    const next = accumulate(acc, { turns: 2, inputTokens: 10, outputTokens: 5, wallMs: 120, failures: 0 });
    assert.equal(next.turns, 2);
    assert.equal(next.inputTokens, 10);
    assert.equal(next.outputTokens, 5);
    assert.equal(next.wallMs, 120);
    assert.equal(next.failures, 0);
  });
  it('累加不可变：不修改入参', () => {
    const acc = emptyUsage('r1');
    const original = { ...acc };
    accumulate(acc, { turns: 3 });
    assert.deepEqual(acc, original);
  });
  it('缺省增量按零处理', () => {
    const acc = emptyUsage('r1');
    const next = accumulate(acc, {});
    assert.equal(next.turns, 0);
    assert.equal(next.inputTokens, 0);
  });
  it('totalTokens 为输入输出之和', () => {
    const acc: UsageRecord = { ...emptyUsage('r1'), inputTokens: 7, outputTokens: 3 };
    assert.equal(totalTokens(acc), 10);
  });
});
