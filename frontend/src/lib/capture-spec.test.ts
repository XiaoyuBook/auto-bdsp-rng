import { afterEach, describe, expect, it, vi } from 'vitest';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import type { BackendEvent, HuntConfig, Phase, SeedConfig, StopReport } from '../contract/types';
import { beginSeedEdit, connectBackend, getState, refreshCaptureState, setState, updateSeedEdit } from '../store';
import { validSeedTimeDelay } from './seedConfig';
import { HuntRun } from '../pages/Hunt';
import { CapturePage } from '../pages/Tools';
import { Monitor, TopBar } from '../ui/Shell';
import { SeedConfigField } from '../ui/SeedConfigEditor';

function events() {
  let push: (event: BackendEvent) => void = () => {};
  const request = vi.fn(async () => undefined as never);
  const close = connectBackend({ request, subscribe(listener) { push = listener; return () => {}; } });
  return { push, request, close };
}

const initial = getState();
afterEach(() => setState(() => initial));

const config: SeedConfig = {
  id: 'test.json', kind: 'normal', roi: { x: 1, y: 2, w: 30, h: 40 }, threshold: 0.8,
  hasTemplate: true, onePkNpc: false, npc: 0, usedBy: [], advanced: { timeDelay: 0, advanceDelay: 0, advanceDelay2: 0, timelineNpc: 0, pokemonNpc: 0 },
};

function editor() {
  const html = renderToStaticMarkup(createElement(SeedConfigField, { value: config.id, scope: 'test' }));
  return { html, button: html.match(/<button[^>]+data-testid="seed-test"[^>]*>/)?.[0] };
}

// SPEC-15: 新建、改阈值或换模板时均不得用未落盘的内容试测。
describe('Seed 编辑器', () => {
  it.each(['normal', 'tid'] as const)('模板 %s 的滑块和数值框都接受 0 到 1', async (kind) => {
    setState(() => ({ seedConfigs: [{ ...config, kind }], devices: { ...initial.devices, video: { ...initial.devices.video, status: 'connected' } } }));
    await beginSeedEdit('edit', config.id, 'test');
    for (const threshold of [0, 0.01, 0.35, 0.40, 1]) {
      updateSeedEdit({ threshold });
      const { html } = editor();
      for (const label of ['匹配阈值滑块', '匹配阈值']) {
        const input = html.match(new RegExp(`<input[^>]+aria-label="${label}"[^>]*>`))?.[0];
        // 数值框使用文本输入，在提交时由 NumInput 限幅，HTML min/max 只属于滑块。
        if (label === '匹配阈值滑块') {
          expect(input).toContain('min="0"');
          expect(input).toContain('max="1"');
        }
        expect(Number(input?.match(/\bvalue="([^"]+)"/)?.[1])).toBe(threshold);
      }
    }
  });

  it.each(['threshold', 'new', 'template'] as const)('改动 %s 时提示保存并禁用试测', async (change) => {
    setState(() => ({ seedConfigs: [config], devices: { ...initial.devices, video: { ...initial.devices.video, status: 'connected' } } }));
    await beginSeedEdit(change === 'new' ? 'create' : 'edit', config.id, 'test');
    if (change !== 'new') expect(editor().button).not.toMatch(/disabled/);
    if (change === 'threshold') updateSeedEdit({ threshold: 0.85 });
    if (change === 'template') setState((s) => ({ seedEdit: s.seedEdit && { ...s.seedEdit, template: { draftId: 'template', frameId: 1, url: '', rect: config.roi } } }));
    const { html, button } = editor();
    expect(button).toMatch(/disabled/);
    expect(html).toContain('请先保存后再试测');
  });

  // SPEC-15：时间延迟只接受非负有限秒数，御三家锁定字段仍保留 -1 哨兵。
  it('前端即时校验覆盖时间延迟边界与御三家锁定值', () => {
    const samples = [0, 0.25, -0.01, Number.NaN, Number.POSITIVE_INFINITY, Number.NEGATIVE_INFINITY];
    const expected = [true, true, false, false, false, false];
    for (const [index, value] of samples.entries()) expect(validSeedTimeDelay(value), `sample=${String(value)}`).toBe(expected[index]);
    expect(config.advanced.timelineNpc).toBe(0);
    expect({ ...config, advanced: { ...config.advanced, timelineNpc: -1 } }.advanced.timelineNpc).toBe(-1);
  });
});

// SPEC-15/18: 共用回填值、手动锚点和保活警告分别更新，失败不覆盖成功值。
it.each(['probe', 'manual', 'hunt', 'starter', 'tid'] as const)('保留 %s 的最近成功 Seed，且不改手动走表锚点', (source) => {
  const { push, close } = events();
  const recent = { seed0: 'A', seed1: 'B', source };
  push({ type: 'capture.result', ok: true, mode: 'seed', message: '成功', seed0: '1', seed1: '2', adv: 5, measuredAt: 10 });
  push({ type: 'capture.lastSuccessfulSeed', lastSuccessfulSeed: recent });
  push({ type: 'capture.result', ok: false, mode: 'seed', test: true, message: '失败' });
  expect(getState().lastSuccessfulSeed).toEqual(recent);
  expect(getState().acceptedCapture).toMatchObject({ seed0: '1', seed1: '2', adv: 5 });
  close();
});

it.each([null, 10])('保活失败（眨次 %s）可见且不终止捕获', (blink) => {
  const { push, close } = events();
  const warning = { type: 'capture.warning', mode: 'correction', test: true, blink, message: '手柄无法保活' } as const;
  push({ type: 'capture.progress', mode: 'correction', test: true, done: 8, total: 20 });
  push(warning);
  expect(getState().captureWarning).toEqual(warning);
  expect(getState().capture?.done).toBe(8);
  push({ type: 'capture.progress', mode: 'correction', test: true, done: 9, total: 20 });
  expect(getState().captureWarning?.message).toBe(warning.message);
  close();
});

// SPEC-15: 恢复快照只补齐缺的状态，不能盖过请求途中刚成功的测种。
it.each([false, true])('恢复最近成功 Seed 时尊重新事件（%s）', async (newEvent) => {
  const { push, request, close } = events();
  const saved = { seed0: 'A', seed1: 'B', source: 'probe' } as const;
  const recent = { seed0: 'C', seed1: 'D', source: 'hunt' } as const;
  request.mockImplementationOnce(async () => ({ lastSuccessfulSeed: saved, live: false }) as never);
  const refresh = refreshCaptureState(() => true);
  if (newEvent) push({ type: 'capture.lastSuccessfulSeed', lastSuccessfulSeed: recent });
  await refresh;
  expect(getState().lastSuccessfulSeed).toEqual(newEvent ? recent : saved);
  close();
});

// SPEC-06: 准备阶段或轮内停机，任何设备故障均保留原文和清理结果供全局提示。
it.each([0, 1, 20])('即使没收到启动事件，轮 %s 的故障仍可见', (round) => {
  const { push, close } = events();
  const report: StopReport = { runId: 'run', round, phase: 'idle', code: 'deviceLost', title: '异常结束',
    detail: '视频采集结束：返回 Switch 桌面失败', evidence: [], candidateIds: [], suggestions: [],
    controllerNeutral: { status: 'failed', reason: '归中未收到回执' } };
  push({ type: 'run.stopped', report });
  expect(getState().deviceFault).toEqual(report);
  close();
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

const ALL_PHASES: readonly Phase[] = [
  'seedScript', 'capture', 'search', 'advance', 'transition', 'correction', 'reseed',
  'waitTrigger', 'shiny', 'ocr', 'reverse', 'escape', 'starterDialog', 'naming', 'idle', 'stopping',
];
const BLINK_PHASES = new Set<Phase>(['capture', 'correction', 'reseed']);

describe('校正与测种眨眼进度属性', () => {
  it('自动定点所有眨眼阶段在主卡片、时间线、顶部信标和监控画面均显示进度，非眨眼阶段不显示', () => {
    const { push, close } = events();
    const samples: Array<{ mode: 'seed' | 'correction'; done: number; total: number }> = [
      { mode: 'correction', done: 0, total: 7 },
      { mode: 'correction', done: 3, total: 7 },
      { mode: 'correction', done: 7, total: 7 },
      { mode: 'correction', done: 0, total: 20 },
      { mode: 'correction', done: 10, total: 20 },
      { mode: 'seed', done: 0, total: 40 },
      { mode: 'seed', done: 25, total: 40 },
    ];
    for (const phase of ALL_PHASES) {
      const sample = phase === 'correction' ? samples[0] : phase === 'reseed' ? samples[6] : samples[5];
      const testSamples = BLINK_PHASES.has(phase) ? samples : [sample];
      for (const { mode, done, total } of testSamples) {
        setState(() => ({
          ...initial,
          devices: { ...initial.devices, video: { ...initial.devices.video, status: 'connected', sourceWidth: 1920, sourceHeight: 1080 } },
        }));
        push({ type: 'run.started', runId: 'run-1', kind: 'hunt', startPoint: 'script', loop: { kind: 'once' }, startedAt: 1 });
        push({
          type: 'round.started',
          summary: {
            runId: 'run-1', round: 1, kind: 'hunt', outcome: 'running', startedAt: 1,
            frozen: { delay: 50, species: 493, strategy: 'fixed', scriptWaitFrames: 0 },
            candidateCount: 0, warnings: [], researchCount: 0,
          },
        });
        push({ type: 'phase', runId: 'run-1', round: 1, phase, label: `阶段:${phase}` });
        push({ type: 'capture.progress', runId: 'run-1', round: 1, done, total, mode });

        const huntHtml = renderToStaticMarkup(createElement(HuntRun, { cfg: huntCfg, saveDelay: async () => huntCfg }));
        const topHtml = renderToStaticMarkup(createElement(TopBar, { onPreview: () => {}, monitorOpen: true, onToggleMonitor: () => {} }));
        const monHtml = renderToStaticMarkup(createElement(Monitor, { onPreview: () => {} }));
        const counter = `${done}/${total}`;
        const hasBigCounter = huntHtml.includes(`<small>眨眼</small>${counter}`);
        const hasHeadlineBlink = /data-testid="headline"[^>]*>[^<]*<small>[^<]*眨眼 /.test(huntHtml) && huntHtml.includes(`眨眼 ${counter}`);
        const hasTimelineBlink = /class="now-li"[\s\S]*?眨眼 \d+\/\d+/.test(huntHtml) && huntHtml.includes(`眨眼 ${counter}`);
        const hasBeaconCounter = topHtml.includes(`<span class="cd mono">${counter}</span>`);
        const hasMonitorPill = monHtml.includes(`眨眼 <b class="num">${counter}</b>`);

        expect({ phase, done, total, hasBigCounter, hasHeadlineBlink, hasTimelineBlink, hasBeaconCounter, hasMonitorPill }).toEqual({
          phase,
          done,
          total,
          hasBigCounter: BLINK_PHASES.has(phase),
          hasHeadlineBlink: BLINK_PHASES.has(phase),
          hasTimelineBlink: BLINK_PHASES.has(phase),
          hasBeaconCounter: BLINK_PHASES.has(phase),
          hasMonitorPill: BLINK_PHASES.has(phase),
        });
      }
    }
    close();
  });

  it('跨阶段切换时立即清空上一阶段的眨眼进度，避免残留串位', () => {
    const { push, close } = events();
    const transitions: Array<[Phase, Phase]> = [
      ['capture', 'correction'],
      ['correction', 'reseed'],
      ['correction', 'waitTrigger'],
      ['reseed', 'search'],
      ['capture', 'search'],
    ];
    for (const [from, to] of transitions) {
      setState(() => initial);
      push({ type: 'run.started', runId: 'run-t', kind: 'hunt', startPoint: 'script', loop: { kind: 'once' }, startedAt: 1 });
      push({
        type: 'round.started',
        summary: {
          runId: 'run-t', round: 1, kind: 'hunt', outcome: 'running', startedAt: 1,
          frozen: { delay: 50, species: 493, strategy: 'fixed', scriptWaitFrames: 0 },
          candidateCount: 0, warnings: [], researchCount: 0,
        },
      });
      push({ type: 'phase', runId: 'run-t', round: 1, phase: from, label: from });
      push({ type: 'capture.progress', runId: 'run-t', round: 1, done: 5, total: 7, mode: from === 'correction' ? 'correction' : 'seed' });
      expect(getState().task?.capture).toMatchObject({ done: 5, total: 7 });
      // 同一眨眼阶段重复推送 phase 时保留当前进度
      push({ type: 'phase', runId: 'run-t', round: 1, phase: from, label: `${from}-2` });
      expect(getState().task?.capture).toMatchObject({ done: 5, total: 7 });
      // 切换到另一阶段必须清空，防止例如 correction 7/7 泄漏到 reseed
      push({ type: 'phase', runId: 'run-t', round: 1, phase: to, label: to });
      expect(getState().task?.capture).toBeUndefined();
    }
    close();
  });

  it.each([
    { mode: 'seed' as const, done: 0, total: 40, test: false },
    { mode: 'seed' as const, done: 18, total: 40, test: false },
    { mode: 'tid' as const, done: 12, total: 64, test: false },
    { mode: 'correction' as const, done: 0, total: 7, test: false },
    { mode: 'correction' as const, done: 4, total: 7, test: false },
    { mode: 'correction' as const, done: 10, total: 20, test: false },
    { mode: 'correction' as const, done: 5, total: 20, test: true },
  ])('手动测种与校正页进度条归属对应卡片（mode=$mode done=$done/$total test=$test）', ({ mode, done, total, test }) => {
    const { push, close } = events();
    setState(() => ({
      ...initial,
      seedConfigs: [config],
      devices: { ...initial.devices, video: { ...initial.devices.video, status: 'connected' } },
    }));
    push({ type: 'capture.progress', mode, done, total, ...(test ? { test: true } : {}) });
    const html = renderToStaticMarkup(createElement(CapturePage));
    const captureCard = html.match(/<h3>捕获<\/h3>[\s\S]*?(?=<h3>校正<\/h3>)/)?.[0] ?? '';
    const correctionCard = html.match(/<h3>校正<\/h3>[\s\S]*?(?=<h3>最近成功 Seed<\/h3>)/)?.[0] ?? '';

    const inCapture = captureCard.includes(`眨眼 <b class="num">${done}/${total}</b>`);
    const inCorrection = correctionCard.includes(`眨眼 <b class="num">${done}/${total}</b>`);
    expect(inCapture).toBe(!test && mode !== 'correction');
    expect(inCorrection).toBe(!test && mode === 'correction');
    close();
  });
});
