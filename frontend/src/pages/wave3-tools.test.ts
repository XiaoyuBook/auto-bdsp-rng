import { Children, isValidElement, type ReactElement, type ReactNode } from 'react';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { OcrRegion, RoundSummary, TidConfig } from '../contract/types';
import { getState, type AppState } from '../store';
import { RecordsPage } from './Records';
import { TidPage } from './Tid';
import { TidIdTable } from './TidIdTable';
import { OcrPage, ScriptPage } from './Tools';
import calibrationCases from '../../../crates/core_scenarios/tests/fixtures/shiny-calibration.json';

type Slot = { value: unknown; deps?: readonly unknown[]; cleanup?: void | (() => void) };
const hooks = vi.hoisted(() => ({ index: 0, slots: [] as Slot[], effects: [] as Array<() => void> }));
const wire = vi.hoisted(() => ({ request: vi.fn(), state: undefined as unknown as AppState }));

// 用与虚拟手柄测试相同的轻量 Hook 替身驱动页面事件，保留真实 JSX 和请求参数。
vi.mock('react', async (load) => ({
  ...await load<typeof import('react')>(),
  useState: (initial: unknown) => {
    const slot = hooks.slots[hooks.index++] ??= { value: typeof initial === 'function' ? initial() : initial };
    return [slot.value, (next: unknown) => { slot.value = typeof next === 'function' ? next(slot.value) : next; }];
  },
  useRef: (current: unknown) => (hooks.slots[hooks.index++] ??= { value: { current } }).value,
  useEffect: (effect: () => void | (() => void), deps?: readonly unknown[]) => {
    const slot = hooks.slots[hooks.index++] ??= { value: null };
    if (deps && slot.deps && deps.length === slot.deps.length && deps.every((dep, i) => Object.is(dep, slot.deps?.[i]))) return;
    slot.deps = deps;
    hooks.effects.push(() => { slot.cleanup?.(); slot.cleanup = effect(); });
  },
}));
vi.mock('../store', async (load) => {
  const actual = await load<typeof import('../store')>();
  return {
    ...actual,
    getState: () => wire.state ?? actual.getState(),
    api: () => ({ request: wire.request }),
    useStore: (select: (state: AppState) => unknown) => select(wire.state),
  };
});
vi.mock('../desktop/backend', () => ({ isTauri: true }));

function mount<T>(component: () => T) {
  const slots: Slot[] = [];
  return (runEffects = true) => {
    hooks.index = 0;
    hooks.slots = slots;
    hooks.effects = [];
    const tree = component();
    if (runEffects) hooks.effects.forEach((effect) => effect());
    return tree;
  };
}

type Element = ReactElement<Record<string, any>>;
function nodes(node: ReactNode): Element[] {
  if (!isValidElement<Record<string, any>>(node)) return [];
  return [node, ...Children.toArray(node.props.children).flatMap(nodes)];
}
function text(node: ReactNode): string {
  return Children.toArray(node).map((child) => isValidElement<{ children?: ReactNode }>(child) ? text(child.props.children) : String(child)).join('');
}
const button = (tree: ReactNode, label: string) => nodes(tree).find((node) => node.type === 'button' && text(node.props.children) === label);
const flush = async () => { await Promise.resolve(); await Promise.resolve(); };
const frame = { frameId: 3, sourceId: '1', ts: 0, url: '', sourceWidth: 1920, sourceHeight: 1080 };
const defaultState = getState();
const tidConfig: TidConfig = { targets: [42, 123456], delay: 8, range: 1_000_000, seedConfigId: 'id.json', start: 'capture', scripts: { naming: 'name.txt' }, loop: { kind: 'once' } };

beforeEach(() => {
  wire.request.mockReset();
  wire.state = { ...defaultState, connected: true, frame };
});

function region(id: string, isDefault = false, width = 1): OcrRegion {
  return { id, group: 'pokemon', label: id, isDefault, rect: { x: 0, y: 0, w: width, h: 1 } };
}

it.each(['off', 'paused'] as const)('SPEC-LOCK/29 自动任务预留期间不允许从 %s 开始或继续录制', async (recording) => {
  // 活动、任务和设备状态可能分批抵达。各自已知占用时都应禁用录制，静态查询仍可并行。
  wire.request.mockImplementation(async (command) => command === 'scripts.list' ? [{ path: 'test.ecs' }] : { text: 'A 100' });
  const base: AppState = { ...wire.state, script: { ...wire.state.script, recording },
    devices: { ...wire.state.devices, easycon: { status: 'connected', port: 'VIRTUAL-EASYCON' } } };
  wire.state = base;
  const render = mount(ScriptPage);
  render();
  await flush();
  render();
  await flush();
  const check = (blocked: boolean) => {
    const tree = render();
    expect(button(tree, recording === 'off' ? '开始录制' : '继续录制')?.props.disabled).toBe(blocked);
    if (recording === 'paused') expect(button(tree, '停止录制')?.props.disabled).toBe(false);
  };
  check(false);
  for (const kind of ['hunt', 'starter', 'tid'] as const) {
    for (const status of ['preparing', 'running', 'cancelling', 'releasing', 'stopped'] as const) {
      wire.state = { ...base, task: { kind, status } as AppState['task'] };
      check(status !== 'stopped');
    }
  }
  for (const busyBy of ['hunt', 'tid', 'editor', 'ocr'] as const) {
    wire.state = { ...base, devices: { ...base.devices, easycon: { ...base.devices.easycon, busyBy } } };
    check(true);
  }
  for (const kind of ['prepare', 'run', 'staticQuery'] as const) {
    wire.state = { ...base, activity: { busy: true, mode: 'normal', blockers: [
      { id: kind, label: kind, kind, stage: 'saving', cancellable: false },
    ] } };
    check(kind !== 'staticQuery');
  }
  wire.state = base;
  check(false);
});

async function ocrPage(regions: OcrRegion[], {
  species = 25, controller = false, intervalMs = 4000,
  starterAuto = false, before = calibrationCases[0].before,
} = {}) {
  const initialHunt = { target: { species }, starterAuto: !starterAuto, ...before, seedConfigId: 'old.json' };
  const currentHunt = { ...initialHunt, starterAuto, seedConfigId: 'new.json' };
  let hunt = initialHunt;
  wire.state = { ...wire.state, devices: { ...wire.state.devices, easycon: { status: controller ? 'connected' : 'disconnected' } } };
  wire.request.mockImplementation(async (command, payload) => {
    if (command === 'ocr.regions') return regions;
    if (command === 'hunt.getConfig') return hunt;
    if (command === 'ocr.calibrateShiny') return { intervalMs, suggestedThresholdSec: intervalMs / 1000 * 1.2, mode: payload.starter ? 'starter' : 'normal' };
    if (command === 'hunt.saveConfig') return payload.config;
    if (command === 'ocr.testAll') return { results: { hp: { text: '36', ok: true } } };
    throw new Error(`未预期的请求 ${command}`);
  });
  const render = mount(OcrPage);
  render();
  await flush();
  const show = (group: 'pokemon' | 'shiny') => {
    const tree = render();
    nodes(tree).find((node) => node.props.options?.some((option: { v: string }) => option.v === 'pokemon'))!.props.onChange(group);
    return render();
  };
  // OCR 只能读取实际显示帧的身份，模拟 VideoStage 的公开句柄。
  const stage = nodes(render()).find((node) => node.props.ariaLabel === 'OCR 框选画面') as Element & { ref: { current: unknown } };
  stage.ref.current = { displayedFrame: () => frame };
  return { render, show, currentHunt, updateSavedHunt: () => { hunt = currentHunt; } };
}

describe('SPEC-27 手动测试全部', () => {
  it.each([
    { ids: ['nature'], controller: false, allowed: true },
    { ids: ['characteristic'], controller: false, allowed: true },
    { ids: ['hp'], controller: true, allowed: true },
    { ids: ['hp'], controller: false, allowed: false },
    { ids: ['nature', 'spe'], controller: false, allowed: false },
    { ids: ['nature', 'spe'], controller: true, allowed: true },
    { ids: [], controller: true, allowed: false },
  ])('仅按已保存区域决定测试与翻页 $ids / $controller', async ({ ids, controller, allowed }) => {
    // 默认框和空框都只是参考。即使视频已连接，也不能触发无有效区域的批量测试。
    const { render } = await ocrPage([region('def', true), region('spd', false, 0), ...ids.map((id) => region(id))], { controller });
    const testAll = button(render(), '测试全部');
    expect(testAll?.props.disabled).toBe(!allowed);
    if (allowed) {
      await testAll!.props.onClick();
      expect(wire.request.mock.calls.filter(([command]) => command.startsWith('ocr.test'))).toEqual([
        ['ocr.testAll', { frameId: 3, sourceId: '1' }],
      ]);
    }
  });
});

describe('SPEC-26 判闪校准', () => {
  it.each([25, 387, 390, 393])('按物种 %i 默认选模式且允许手动反选', async (species) => {
    const { render, show } = await ocrPage([], { species });
    show('shiny');
    await flush();
    const mode = () => nodes(render()).find((node) => node.type === 'input' && node.props.type === 'checkbox')!;
    expect(mode().props.checked).toBe(species !== 25);
    mode().props.onChange({ target: { checked: species === 25 } });
    expect(mode().props.checked).toBe(species === 25);
  });

  it('SPEC-26 4 秒校准由真实页面响应展示 4.8 秒建议', async () => {
    const { render, show } = await ocrPage([], { intervalMs: 4000 });
    show('shiny');
    await flush();
    await button(render(), '校准闪光间隔')!.props.onClick();
    expect(wire.request).toHaveBeenCalledWith('ocr.calibrateShiny', { frameId: 3, sourceId: '1', starter: false });
    expect(text(render())).toContain('实测闪光间隔 4.000 秒');
    expect(text(render())).toContain('建议判闪阈值 4.800 秒');
  });

  const cases = calibrationCases.flatMap((sample) => [false, true].map((manual) => ({ ...sample, manual })));
  it.each(cases)(
    '托管 $starterAuto / 手动切换 $manual 时按应用时的任务配置写回', async ({ manual, after, ...sample }) => {
      const { intervalMs } = sample;
      const { render, show, currentHunt, updateSavedHunt } = await ocrPage([], { ...sample, species: 387 });
      show('shiny');
      await flush();
      const mode = nodes(render()).find((node) => node.type === 'input' && node.props.type === 'checkbox')!;
      expect(mode.props.checked).toBe(true);
      if (manual) mode.props.onChange({ target: { checked: false } });
      await button(render(), '校准闪光间隔')!.props.onClick();
      const seconds = intervalMs / 1000 * 1.2;
      expect(text(render())).toContain(`实测闪光间隔 ${(intervalMs / 1000).toFixed(3)} 秒`);
      expect(text(render())).toContain(`建议判闪阈值 ${seconds.toFixed(3)} 秒`);
      expect(wire.request).toHaveBeenCalledWith('ocr.calibrateShiny', { frameId: 3, sourceId: '1', starter: !manual });
      expect(wire.request.mock.calls.some(([command]) => command === 'hunt.saveConfig')).toBe(false);
      updateSavedHunt();
      await button(render(), '应用建议阈值')!.props.onClick();
      expect(wire.request).toHaveBeenCalledWith('hunt.saveConfig', {
        config: { ...currentHunt, ...after },
        delayUpdates: [],
      });
    },
  );
});

describe('SPEC-22/24/28 自动 TID 与记录', () => {
  it('保留十亿帧搜索上限并从自动 TID 配置和 OCR 页移除屏幕 TID 核对', async () => {
    wire.request.mockResolvedValue(tidConfig);
    const render = mount(TidPage);
    render();
    await flush();
    const config = render() as Element;
    const configTree = mount(() => (config.type as (props: Element['props']) => ReactNode)(config.props))(false);
    expect(nodes(configTree).find((node) => node.props['aria-label'] === '搜索范围')?.props.max).toBe(1_000_000_000);
    expect(nodes(configTree).some((node) => node.props['data-testid'] === 'tid-ocr-enabled')).toBe(false);
    expect(text(configTree)).toContain('人工核对');
    const { render: renderOcr } = await ocrPage([]);
    expect(nodes(renderOcr()).flatMap((node) => node.props.options ?? []).some((option) => option.v === 'tid')).toBe(false);
  });

  it.each([0, 57, 1_000_000])('独立 ID 表沿用目标池与 Adv 0 布局（测种位置 %i）', (adv) => {
    const render = mount(() => TidIdTable({ tabs: null, targets: tidConfig.targets, handoff: { seed0: '1', seed1: '2', adv, measuredAt: 1 }, consumeHandoff() {} }));
    wire.request.mockResolvedValue({ tableId: 'table', total: 2, matches: [] });
    const tree = render();
    expect(text(tree)).toContain('搜索范围（从 Adv 0）');
    expect(text(tree)).toContain('使用自动 TID 的 2 个目标号码');
    expect(nodes(tree).filter((node) => node.type === 'input')).toHaveLength(2);
    expect(wire.request).toHaveBeenCalledWith('tid.table.generate', expect.objectContaining({ adv, targets: tidConfig.targets }));
  });

  it.each(['named', 'noCandidate', 'missedTrigger'] as const)('历史轮次 %s 仅在完成取名时提示人工核对', async (outcome) => {
    const summary: RoundSummary = {
      runId: 'tid-run', round: 1, kind: 'tid', outcome, startedAt: 1,
      frozen: { delay: 8, species: 0, strategy: 'fixed', scriptWaitFrames: 0 },
      candidateCount: 0, warnings: [], researchCount: 0,
    };
    wire.request.mockResolvedValue([summary]);
    const page = RecordsPage() as Element;
    const view = mount(() => (page.type as (props: Element['props']) => ReactNode)(page.props));
    view();
    await flush();
    const details = nodes(view()).find((node) => node.props.round === summary)!;
    const tree = mount(() => (details.type as (props: Element['props']) => ReactNode)(details.props))(false);
    expect(text(tree).includes('请在游戏中核对实际 TID')).toBe(outcome === 'named');
  });

  // 实机反馈回归：运行中或停机后点击轮次记录时，快照缺少嵌套 seed 对象（仅含顶层 seed0/seed1 或缺省）不得抛出渲染异常导致黑屏。
  it.each([
    { outcome: 'running' as const, shape: 'nested' as const, seed0: '0123456789ABCDEF', seed1: 'FEDCBA9876543210' },
    { outcome: 'running' as const, shape: 'flat' as const, seed0: '0123456789abcdef', seed1: 'fedcba9876543210' },
    { outcome: 'userStopped' as const, shape: 'flat' as const, seed0: '0123456789abcdef', seed1: 'fedcba9876543210' },
    { outcome: 'notShiny' as const, shape: 'empty' as const, seed0: undefined, seed1: undefined },
  ])('轮次记录在 $outcome / 快照形态 $shape 下安全渲染不崩溃', async ({ outcome, shape, seed0, seed1 }) => {
    const summary: RoundSummary = {
      runId: 'hunt-run', round: 1, kind: 'hunt', outcome, startedAt: 1,
      seed0, seed1, snapshotId: 'hunt-run:1:s1',
      frozen: { delay: 50, species: 481, strategy: 'fixed', scriptWaitFrames: 0 },
      candidateCount: 1, warnings: [], researchCount: 0,
    };
    const snapshot = shape === 'nested'
      ? { snapshotId: 'hunt-run:1:s1', runId: 'hunt-run', round: 1, searchId: 's1', seedEpoch: 1, kind: 'initial', seed: { seed0, seed1 }, createdAt: 2, status: 'locked', rawCount: 1, reachableCount: 1 }
      : shape === 'flat'
        ? { snapshotId: 'hunt-run:1:s1', runId: 'hunt-run', round: 1, seedEpoch: 1, kind: 'initial', seed0, seed1, createdAt: 2, status: 'locked', rawCount: 1, reachableCount: 1 }
        : { snapshotId: 'hunt-run:1:s1', runId: 'hunt-run', round: 1, seedEpoch: 1, kind: 'initial', createdAt: 2, status: 'empty', rawCount: 0, reachableCount: 0 };
    wire.request.mockImplementation(async (command) => {
      if (command === 'records.rounds') return [summary];
      if (command === 'records.snapshots') return [snapshot];
      if (command === 'records.reverseEvidence') return [];
      if (command === 'records.timeline') return [];
      if (command === 'records.stopReport') return null;
      if (command === 'records.candidates') return { total: 0, rows: [] };
      throw new Error(`未预期的请求 ${command}`);
    });
    const page = RecordsPage() as Element;
    const view = mount(() => (page.type as (props: Element['props']) => ReactNode)(page.props));
    view();
    await flush();
    const detailsEl = nodes(view()).find((node) => node.props.round === summary)!;
    const details = mount(() => (detailsEl.type as (props: Element['props']) => ReactNode)(detailsEl.props));
    details();
    await flush();
    const rendered = details(false);
    expect(text(rendered)).toContain('候选快照');
    const seedNodes = nodes(rendered).filter((node) => node.props.label === 'Seed0' || node.props.label === 'Seed1');
    const snapshotSeeds = seedNodes.slice(-2).map((node) => node.props.v);
    expect(snapshotSeeds).toEqual([seed0, seed1]);
  });
});
