import { afterEach, describe, expect, it, vi } from 'vitest';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import type { BackendEvent, SeedConfig, StopReport } from '../contract/types';
import { beginSeedEdit, connectBackend, getState, refreshCaptureState, setState, updateSeedEdit } from '../store';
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
