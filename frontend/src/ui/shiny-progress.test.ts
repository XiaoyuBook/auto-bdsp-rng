import { afterEach, describe, expect, it, vi } from 'vitest';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import type { BackendEvent, HuntConfig, Phase, Progress } from '../contract/types';
import { connectBackend, getState, pastTrigger, projectedAdv, setState, targetEtaNow, type TaskView } from '../store';
import { HuntRun } from '../pages/Hunt';
import { TopBar } from './Shell';
import { phaseProgress } from './run';
import { fmtInt } from '../lib/format';

// 可重放的伪随机数（mulberry32）。失败时按断言里打印的种子重放。
function rng(seed: number) {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

const initial = getState();
afterEach(() => {
  vi.useRealTimers();
  setState(() => initial);
});

const huntCfg: HuntConfig = {
  target: { species: 493, groups: [{ shiny: 'any' }] },
  seedConfigId: 'test.json',
  range: 100_000,
  maxWait: 200,
  start: 'script',
  loop: { kind: 'once' },
  delay: { strategy: 'fixed', base: 50, nextEstimate: 50, window: 5 },
  scripts: {},
  starterAuto: false,
  autoRecordOnShiny: false,
  shinyThresholdSec: 3,
  escapeContinue: false,
  correction: { maxAdv: 900_000, attempts: 2, onFail: 'reseed', reseedAttempts: 1 },
  transitionReserve: 0,
};

/** 后端到达触发帧后的事件序列：最后一份进度停在触发帧，随后进入给定阶段，不再采样。 */
function reachTrigger(phase: Phase, { trigger, target, targetEtaMs }: { trigger: number; target: number; targetEtaMs?: number }) {
  let push: (event: BackendEvent) => void = () => {};
  const close = connectBackend({ request: vi.fn(async () => undefined as never), subscribe(listener) { push = listener; return () => {}; } });
  push({ type: 'run.started', runId: 'run-1', kind: 'hunt', startPoint: 'script', loop: { kind: 'once' }, startedAt: 1 });
  push({ type: 'round.started', summary: {
    runId: 'run-1', round: 1, kind: 'hunt', outcome: 'running', startedAt: 1,
    frozen: { delay: target - trigger - 10, species: 493, strategy: 'fixed', scriptWaitFrames: 10 },
    candidateCount: 0, warnings: [], researchCount: 0,
  } });
  push({ type: 'phase', runId: 'run-1', round: 1, phase: 'waitTrigger', label: '等待撞闪触发帧' });
  push({ type: 'progress', progress: {
    runId: 'run-1', round: 1, at: Date.now(), currentAdv: trigger, baseAdv: 0, targetAdv: target, triggerAdv: trigger, etaMs: 0,
    ...(targetEtaMs !== undefined && { targetEtaMs }), advPerSec: 2,
  } });
  push({ type: 'phase', runId: 'run-1', round: 1, phase, label: phase === 'shiny' ? '运行撞闪脚本' : '读取撞闪结果' });
  return close;
}

const metric = (html: string, label: string) => html.match(new RegExp(`<dt>${label}(?:(?!</dt>).)*</dt><dd class="num[^"]*">([^<]*)`))?.[1];

describe('过了触发帧后继续显示距目标', () => {
  it('原始反例：撞闪脚本开始时，运行页仍显示当前 Adv、距目标帧数和距目标倒计时', () => {
    vi.useFakeTimers({ now: 1_000_000 });
    const close = reachTrigger('shiny', { trigger: 700, target: 760, targetEtaMs: 30_000 });
    const html = renderToStaticMarkup(createElement(HuntRun, { cfg: huntCfg, saveDelay: async () => huntCfg }));
    expect(metric(html, '当前 Adv')).toBe(fmtInt(700));
    expect(metric(html, '距目标')).toBe(fmtInt(60));
    expect(html).not.toContain('<dt>距触发</dt>');
    expect(html).toMatch(/data-testid="countdown"><small>距目标 · 预计<\/small>00:(29\.\d|30\.0)</);
    const top = renderToStaticMarkup(createElement(TopBar, { onPreview: () => {}, monitorOpen: false, onToggleMonitor: () => {} }));
    expect(top).toMatch(/<span class="cd mono">00:(29\.\d|30\.0)</);
    close();
  });

  it('后端未给距目标时间时保持原样：仍是距触发，不推算 Adv', () => {
    vi.useFakeTimers({ now: 1_000_000 });
    const close = reachTrigger('shiny', { trigger: 700, target: 760 });
    expect(pastTrigger(getState().task!)).toBe(false);
    const html = renderToStaticMarkup(createElement(HuntRun, { cfg: huntCfg, saveDelay: async () => huntCfg }));
    expect(html).toContain('<dt>距触发</dt>');
    close();
  });

  it('属性：撞闪与判闪期间推算的当前 Adv 在 [触发帧, 目标] 内随时间不减，剩余时间归零时恰好到目标', () => {
    for (let seed = 1; seed <= 400; seed++) {
      const r = rng(seed);
      const ctx = `seed ${seed}`;
      const trigger = Math.floor(r() * 1_000_000);
      const span = Math.floor(r() * 400);
      const target = trigger + span;
      const targetEtaMs = r() < 0.05 ? 0 : 1 + r() * 300_000;
      const at = 1_700_000_000_000;
      const age = r() < 0.3 ? 0 : r() * 2_000;
      const p = {
        runId: 'r', round: 1, at, currentAdv: trigger, baseAdv: 0, targetAdv: target, triggerAdv: trigger, etaMs: 0, targetEtaMs,
        receivedAt: at + age, waitStartAdv: trigger,
      } satisfies Progress & TaskView['progress'];
      const phase: Phase = r() < 0.5 ? 'shiny' : 'ocr';
      expect(pastTrigger({ phase, progress: p }), ctx).toBe(true);
      expect(pastTrigger({ phase: 'waitTrigger', progress: p }), ctx).toBe(false);
      let prev = -Infinity;
      let prevEta = Infinity;
      for (let i = 0; i <= 20; i++) {
        const now = at + age + (targetEtaMs + 1_000) * (i / 20);
        const adv = projectedAdv(p, now);
        const eta = targetEtaNow(p, now);
        expect(Number.isInteger(adv), ctx).toBe(true);
        expect(adv, ctx).toBeGreaterThanOrEqual(trigger);
        expect(adv, ctx).toBeLessThanOrEqual(target);
        expect(adv, ctx).toBeGreaterThanOrEqual(prev);
        expect(eta, ctx).toBeLessThanOrEqual(prevEta);
        expect(eta, ctx).toBeGreaterThanOrEqual(0);
        // 剩余时间未归零时不提前宣称到达目标；归零后停在目标。
        expect(adv === target, `${ctx} i=${i}`).toBe(span === 0 || eta === 0);
        const ring = phaseProgress({ phase: 'shiny', progress: p }, now)!;
        expect(ring, ctx).toBeGreaterThanOrEqual(0);
        expect(ring, ctx).toBeLessThanOrEqual(1);
        prev = adv;
        prevEta = eta;
      }
      // 刚收到采样、未经过时间时就是采样帧本身。
      if (targetEtaMs > 0 && age === 0) expect(projectedAdv(p, at), ctx).toBe(trigger);
    }
  });

  it('属性：判闪阶段同样显示距目标，到达目标后为 0 帧', () => {
    for (const [elapsed, left] of [[0, 60], [15_000, 30], [30_000, 0], [45_000, 0]] as const) {
      vi.useFakeTimers({ now: 1_000_000 });
      const close = reachTrigger('ocr', { trigger: 700, target: 760, targetEtaMs: 30_000 });
      vi.setSystemTime(1_000_000 + elapsed);
      // 页面单调时钟与系统时钟同步前进。
      vi.spyOn(performance, 'now').mockReturnValue((getState().task!.progress!.receivedMonoMs ?? 0) + elapsed);
      const html = renderToStaticMarkup(createElement(HuntRun, { cfg: huntCfg, saveDelay: async () => huntCfg }));
      expect(metric(html, '距目标'), `elapsed ${elapsed}`).toBe(fmtInt(left));
      expect(metric(html, '当前 Adv'), `elapsed ${elapsed}`).toBe(fmtInt(760 - left));
      vi.restoreAllMocks();
      close();
      setState(() => initial);
    }
  });
});
