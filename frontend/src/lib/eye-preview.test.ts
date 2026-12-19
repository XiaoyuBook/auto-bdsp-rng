import { afterEach, expect, it } from 'vitest';
import type { SeedConfig } from '../contract/types';
import { clearEyeSeed, eyePreviewTarget, getState, setEyeSeed, setState, type AppState } from '../store';

const initial = getState();
afterEach(() => setState(() => initial));

const cfg = (id: string, x: number): SeedConfig => ({ ...initial.seedConfigs[0], id, kind: 'normal', roi: { x, y: 10, w: 40, h: 30 }, threshold: 0.7 } as SeedConfig);
const CONFIGS = [cfg('a.json', 1), cfg('b.json', 2)];

// 眼睛按钮只在所有条件都满足时发起预览；编辑卡、画布或运行中的任务任一存在都不能抢占预览通道。
it('眼睛预览目标穷举：只有开眼、已连接、空闲且本页有已知配置时才预览该配置', () => {
  const flags = ['eye', 'connected', 'video', 'seedEdit', 'framing', 'running', 'eyeSeed', 'known'] as const;
  for (let mask = 0; mask < 1 << flags.length; mask++) {
    const on = Object.fromEntries(flags.map((f, i) => [f, !!(mask & (1 << i))])) as Record<(typeof flags)[number], boolean>;
    const s = {
      ui: { ...initial.ui, eyeInfo: on.eye },
      connected: on.connected,
      devices: { ...initial.devices, video: { status: on.video ? 'connected' : 'disconnected' } },
      seedEdit: on.seedEdit ? ({ scope: 'hunt.seed' } as AppState['seedEdit']) : null,
      framing: on.framing ? ({} as AppState['framing']) : null,
      task: on.running ? ({ status: 'running' } as AppState['task']) : null,
      eyeSeed: on.eyeSeed ? { scope: 'hunt.seed', id: on.known ? 'b.json' : 'missing.json' } : null,
      seedConfigs: CONFIGS,
    } as Pick<AppState, 'ui' | 'connected' | 'devices' | 'seedEdit' | 'framing' | 'task' | 'eyeSeed' | 'seedConfigs'>;
    const expected = on.eye && on.connected && on.video && !on.seedEdit && !on.framing && !on.running && on.eyeSeed && on.known;
    const target = eyePreviewTarget(s);
    expect(target, JSON.stringify(on)).toEqual(expected ? { configId: 'b.json', roi: CONFIGS[1].roi, threshold: 0.7 } : null);
  }
});

// 页面切换时新选择器先挂载、旧选择器后卸载，旧的撤销不能抹掉新页面的登记。
it('选择器登记按 scope 归属：卸载只撤销自己的登记，改选覆盖为最新配置', () => {
  setEyeSeed('hunt.seed', 'a.json');
  setEyeSeed('tid.seed', 'b.json');
  clearEyeSeed('hunt.seed');
  expect(getState().eyeSeed).toEqual({ scope: 'tid.seed', id: 'b.json' });
  setEyeSeed('tid.seed', 'a.json');
  expect(getState().eyeSeed).toEqual({ scope: 'tid.seed', id: 'a.json' });
  const before = getState();
  setEyeSeed('tid.seed', 'a.json');
  expect(getState()).toBe(before);
  clearEyeSeed('tid.seed');
  expect(getState().eyeSeed).toBeNull();
});

// 原反例风险：眼睛预览与编辑卡共用 config.previewRoi，若撤下时不看编辑卡，会抹掉编辑卡刚发出的草稿预览；
// 目标不变时重复请求会让后端反复重选配置。用随机状态序列驱动真实 hook 检查三条不变量。
it.each([7, 20261219])('眼睛预览 hook：目标变化先撤后发，编辑卡或画布在场时绝不清除，目标不变不重发（种子 %i）', async (seed) => {
  const { act, createElement } = await import('react');
  const { mountSurface } = await import('../desktop/tests/surface');
  const { connectBackend, useEyePreview } = await import('../store');
  let x = seed >>> 0;
  const next = (n: number) => Math.floor(((x = (Math.imul(x, 1664525) + 1013904223) >>> 0) / 2 ** 32) * n);
  const { root } = mountSurface();
  const sent: unknown[] = [];
  const off = connectBackend({
    request: (async (cmd: string, payload: unknown) => { if (cmd === 'config.previewRoi') sent.push(payload); return null; }) as never,
    subscribe: () => () => {},
  });
  setState(() => ({ connected: true, devices: { ...initial.devices, video: { status: 'connected' } }, seedConfigs: CONFIGS, ui: { ...initial.ui, eyeInfo: true } }));
  const Probe = ({ enabled }: { enabled: boolean }) => { useEyePreview(enabled); return null; };
  let enabled = true;
  let previous = enabled ? eyePreviewTarget(getState()) : null;
  await act(async () => root.render(createElement(Probe, { enabled })));
  for (let step = 0; step < 400; step++) {
    const before = sent.length;
    const kind = next(7);
    await act(async () => {
      if (kind === 0) setState((s) => ({ ui: { ...s.ui, eyeInfo: !s.ui.eyeInfo } }));
      else if (kind === 1) setState((s) => ({ seedEdit: s.seedEdit ? null : ({ scope: 'hunt.seed' } as AppState['seedEdit']) }));
      else if (kind === 2) setState((s) => ({ framing: s.framing ? null : ({} as AppState['framing']) }));
      else if (kind === 3) setState((s) => ({ task: s.task ? null : ({ status: 'running' } as AppState['task']) }));
      else if (kind === 4) { if (next(3)) setEyeSeed('hunt.seed', CONFIGS[next(2)].id); else clearEyeSeed('hunt.seed'); }
      else if (kind === 5) { enabled = !enabled; root.render(createElement(Probe, { enabled })); }
      else setState((s) => ({ devices: { ...s.devices, video: { status: s.devices.video.status === 'connected' ? 'disconnected' : 'connected' } } }));
    });
    const now = getState();
    const target = enabled ? eyePreviewTarget(now) : null;
    const step_ = sent.slice(before);
    const label = JSON.stringify({ step, kind, previous, target, step_ });
    if (JSON.stringify(target) === JSON.stringify(previous)) {
      expect(step_, label).toEqual([]);
    } else {
      const owned = !!now.seedEdit || !!now.framing;
      const expected = [
        ...(previous && !owned ? [{ clear: true, keepDrafts: true }] : []),
        ...(target ? [target] : []),
      ];
      expect(step_, label).toEqual(expected);
    }
    if (now.seedEdit || now.framing) expect(step_.some((p) => (p as { clear?: boolean }).clear), label).toBe(false);
    previous = target;
  }
  await act(async () => root.unmount());
  off();
});

// 合并主线后：眼睛预览与存档只属于珍钻复刻。切到火红叶绿时撤下 Seed 配置并关闭存档窗，预览目标恒为空。
it('切换到火红叶绿时撤下眼睛预览与存档弹窗，切回珍钻复刻不受影响', async () => {
  const { switchGame } = await import('../store');
  setState((s) => ({
    connected: true,
    devices: { ...s.devices, video: { status: 'connected' } },
    seedConfigs: CONFIGS,
    eyeSeed: { scope: 'hunt.seed', id: 'a.json' },
    ui: { ...s.ui, eyeInfo: true, modal: 'saves', game: 'bdsp' },
  }));
  expect(eyePreviewTarget(getState())).not.toBeNull();
  // 即使残留了选中配置，非珍钻复刻也不预览。
  expect(eyePreviewTarget({ ...getState(), ui: { ...getState().ui, game: 'frlg' } })).toBeNull();
  switchGame('frlg', 'frlg');
  expect(getState().eyeSeed).toBeNull();
  expect(getState().ui.modal).toBeNull();
  expect(getState().ui.game).toBe('frlg');
  setState((s) => ({ ui: { ...s.ui, modal: 'log' } }));
  switchGame('bdsp', 'hunt');
  expect(getState().ui.modal).toBe('log');
});
