import { Children, isValidElement, type ReactElement, type ReactNode } from 'react';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { OcrRegion, RoundSummary, TidConfig } from '../contract/types';
import { getState, type AppState } from '../store';
import { SampleBackend } from '../sample/backend';
import { RecordsPage } from './Records';
import { TidPage } from './Tid';
import { TidIdTable, TidRows } from './TidIdTable';
import { OcrPage, ScriptPage } from './Tools';
import { LabelPage } from './LabelEditor';
import { emptyLabel } from '../lib/labels';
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
  useMemo: (calculate: () => unknown) => calculate(),
  // 页面在每一步操作后显式重绘，重挂载也读取同一份网关作业快照。
  useSyncExternalStore: (_subscribe: unknown, read: () => unknown) => read(),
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
    usePreviewFrame: (enabled = true) => enabled ? wire.state.frame : null,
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
afterEach(() => vi.unstubAllGlobals());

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
    if (command === 'devices.beginFrameEdit') return { sessionId: '1' };
    if (command === 'devices.endFrameEdit') return;
    if (command === 'ocr.test') return { ok: true, text: '勤奋' };
    if (command === 'hunt.getConfig') return hunt;
    if (command === 'ocr.calibrateShiny') return { intervalMs, suggestedThresholdSec: intervalMs / 1000 * 1.2, mode: payload.starter ? 'starter' : 'normal' };
    if (command === 'hunt.saveConfig') {
      // SPEC-26：让实际预览后端按写入时模式合并，再同时核对发出的命令和返回的整份配置。
      vi.stubGlobal('Image', class {});
      const backend = new SampleBackend();
      backend.hunt = { ...backend.hunt, ...hunt, target: { ...backend.hunt.target, ...hunt.target } };
      return backend.request('hunt.saveConfig', payload);
    }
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
  return { render, show, stage, currentHunt, updateSavedHunt: () => { hunt = currentHunt; } };
}

it('SPEC-27：首帧未绘出时提示等待，同一显示帧可重复识别', async () => {
  const { render, stage } = await ocrPage([region('nature')]);
  const recognize = async () => {
    button(render(), '识别')!.props.onClick({ stopPropagation() {} });
    await flush();
  };
  stage.ref.current = { displayedFrame: () => null };
  await recognize();
  expect(text(render())).toContain('等待当前视频画面显示后再测试');
  expect(wire.request).not.toHaveBeenCalledWith('ocr.test', expect.anything());
  stage.ref.current = { displayedFrame: () => ({ ...frame, frameId: '2' }) };
  await recognize();
  await recognize();
  expect(wire.request.mock.calls.filter(([name]) => name === 'ocr.test')).toEqual(
    Array(2).fill(['ocr.test', { id: 'nature', frameId: '2', sourceId: '1' }]));
});

it('搜图截取、重新截取和试匹配都只用按钮点击时实际绘制的原图', async () => {
  vi.stubGlobal('document', new EventTarget());
  const rect = { x: 30, y: 40, w: 50, h: 60 };
  const label = { ...emptyLabel('图标'), target: rect, range: rect };
  wire.request.mockImplementation(async (command, payload) => {
    if (command === 'labels.list') return [label];
    if (command === 'labels.captureTemplate') return { draftId: 'D', ...payload, url: 'png' };
    if (command === 'labels.test') return { score: 97 };
    throw new Error(`未预期的请求 ${command}`);
  });
  const render = mount(LabelPage);
  render();
  await flush();
  const stage = nodes(render()).find(node => node.props.ariaLabel === '搜图标签框选画面') as Element & { ref: { current: unknown } };
  stage.ref.current = { displayedFrame: () => null };
  await button(render(), '截取')!.props.onClick();
  expect(text(render())).toContain('等待当前视频画面显示后再截取');
  for (const [action, frameId] of [['截取', '1'], ['重新截取', '2'], ['测试当前画面', '2']]) {
    stage.ref.current = { displayedFrame: () => ({ ...frame, frameId }) };
    await button(render(), action)!.props.onClick();
    expect(wire.request).toHaveBeenLastCalledWith(action === '测试当前画面' ? 'labels.test' : 'labels.captureTemplate',
      expect.objectContaining({ frameId, sourceId: '1' }));
  }
  expect(wire.request.mock.calls.map(([name]) => name)).toEqual(['labels.list', 'labels.captureTemplate', 'labels.captureTemplate', 'labels.test']);
});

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
  it.each([true, false])('校准写入前另一窗口改为托管 %s 并保存新脚本，不能回写旧配置', async (starterAuto) => {
    // SPEC-26/9C：让另一个保存恰好发生在请求入队之后、执行之前，仍须基于最新模式只改一个字段。
    vi.stubGlobal('Image', class {});
    const { render, show } = await ocrPage([], { species: 387, intervalMs: 4000 });
    show('shiny');
    await flush();
    await button(render(), '校准闪光间隔')!.props.onClick();
    const backend = new SampleBackend();
    const base = { ...backend.hunt, target: { ...backend.hunt.target, species: 387 }, starterAuto: !starterAuto,
      shinyThresholdSec: 7.5, starterShinyThresholdSec: 6, seedConfigId: 'old.json' };
    const latest = { ...base, starterAuto, seedConfigId: 'new.json', scripts: { ...base.scripts, reverse: 'reverse.txt' } };
    backend.hunt = structuredClone(base);
    wire.request.mockImplementation(async (command, payload) => {
      if (command === 'hunt.saveConfig') backend.hunt = structuredClone(latest);
      return backend.request(command, payload);
    });
    await button(render(), '应用建议阈值')!.props.onClick();
    expect(backend.hunt).toEqual({ ...latest, [starterAuto ? 'starterShinyThresholdSec' : 'shinyThresholdSec']: 4.8 });
  });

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
      expect(text(render())).toContain('已保存的托管开关');
      updateSavedHunt();
      await button(render(), '应用建议阈值')!.props.onClick();
      expect(wire.request).toHaveBeenLastCalledWith('hunt.saveConfig', { calibrationThresholdSec: seconds });
      expect(wire.request.mock.calls.filter(([cmd]) => cmd === 'hunt.getConfig')).toHaveLength(1);
      await expect(wire.request.mock.results.at(-1)?.value).resolves.toMatchObject({ ...currentHunt, ...after });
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

  const openTable = (targets?: number[]) => mount(() => TidIdTable({ tabs: null, targets, consumeHandoff() {} }));
  const table = (tree: ReactNode) => nodes(tree).find((node) => node.type === TidRows);
  const edit = (tree: ReactNode, key: 'seed0' | 'seed1', value: string) =>
    nodes(tree).find((node) => node.props['data-testid'] === `tid-table-${key}`)!.props.onChange({ target: { value } });
  const editRange = (tree: ReactNode, value: number) =>
    nodes(tree).find((node) => node.props['aria-label'] === 'ID 表搜索范围')!.props.onChange(value);
  const manual = (targets: number[]) => {
    const render = openTable(targets);
    edit(render(), 'seed0', '1');
    edit(render(), 'seed1', '2');
    editRange(render(), 0);
    button(render(), '生成 ID 表')!.props.onClick();
    return render;
  };

  it('SPEC-28 切回自动 TID 将目标池 A 换成等长的 B 后，范围 0 的匹配数和仅目标只取新表', async () => {
    // 范围 0 只有 Adv 0 一行。表 A 命中，表 B 不命中，网关按生成时的目标池筛选。
    wire.request.mockImplementation(async (command, query) => {
      if (command === 'tid.rows') return { total: query.onlyTargets && query.tableId === 'B' ? 0 : 1, rows: [] };
      const matches = query.targets.includes(42) ? [0] : [];
      return { tableId: matches.length ? 'A' : 'B', total: 1, matches, matchCount: matches.length };
    });
    const first = manual([42]);
    await flush();
    expect(table(first())?.props).toMatchObject({ source: { tableId: 'A' }, matchCount: 1, target: 0 });
    const second = openTable([77]);
    expect(text(second())).toContain('使用自动 TID 的 1 个目标号码');
    expect(table(second())).toBeUndefined();
    button(second(), '生成 ID 表')!.props.onClick();
    await flush();
    expect(wire.request).toHaveBeenCalledWith('tid.table.generate', expect.objectContaining({ range: 0, targets: [77] }));
    const result = table(second())!;
    expect(result.props).toMatchObject({ source: { tableId: 'B' }, matchCount: 0, target: undefined });
    const rows = mount(() => TidRows(result.props as Parameters<typeof TidRows>[0]));
    const filter = nodes(rows()).find((node) => node.props.options)!;
    expect(filter.props.options[1].l).toBe('仅目标 0');
    filter.props.onChange('targets');
    rows();
    expect(wire.request).toHaveBeenLastCalledWith('tid.rows', expect.objectContaining({ tableId: 'B', onlyTargets: true }));
  });

  it('SPEC-28 改动任一 Seed、范围或池内容立即隐藏表，恢复等价输入时复用有效结果', async () => {
    wire.request.mockResolvedValue({ tableId: 'saved', total: 1, matches: [] });
    const render = manual([3, 4]);
    await flush();
    for (const key of ['seed0', 'seed1'] as const) {
      for (const value of ['3', '', `Z${key === 'seed0' ? '1' : '2'}`]) {
        edit(render(), key, value);
        expect(table(render())).toBeUndefined();
      }
      edit(render(), key, key === 'seed0' ? '0x01' : '002');
      expect(table(render())?.props.source.tableId).toBe('saved');
    }
    for (const range of [1, 1_000_000_000]) {
      editRange(render(), range);
      expect(table(render())).toBeUndefined();
    }
    editRange(render(), 0);
    for (const pool of [[], [3], [3, 5], [3, 4, 5]]) expect(table(openTable(pool)())).toBeUndefined();
    expect(table(openTable([4, 3])())?.props.source.tableId).toBe('saved');
    expect(button(openTable([])(), '生成 ID 表')?.props.disabled).toBe(false);
    expect(button(openTable()(), '生成 ID 表')?.props.disabled).toBe(true);
    expect(wire.request).toHaveBeenCalledTimes(1);
  });

  it.each([{ adv: 0, measuredAt: 2 }, { adv: 1, measuredAt: 1 }])('SPEC-28 交接锚点变化 $adv / $measuredAt 不复用旧到达时间', async (anchor) => {
    const seed = { seed0: 'A', seed1: 'B' };
    let targets: number[] | undefined;
    let handoff = { ...seed, adv: 0, measuredAt: 1 };
    const render = mount(() => TidIdTable({ tabs: null, targets, handoff, consumeHandoff() {} }));
    wire.request.mockResolvedValue({ tableId: 'anchor', total: 1, matches: [] });
    render();
    expect(wire.request).not.toHaveBeenCalled();
    targets = [];
    render();
    await flush();
    expect(table(render())?.props.source.tableId).toBe('anchor');
    handoff = { ...seed, ...anchor };
    render();
    expect(table(render())).toBeUndefined();
    await flush();
    expect(table(render())?.props.source.tableId).toBe('anchor');
    // 手填相同数值也会解除测种锚点，不能再显示实时时间列。
    edit(render(), 'seed0', '0xA');
    expect(table(render())).toBeUndefined();
    expect(wire.request).toHaveBeenCalledTimes(2);
  });

  it.each(['成功', '失败'] as const)('SPEC-28 切页后旧表迟到的%s回执不能覆盖新池结果', async (outcome) => {
    let finish!: () => void;
    wire.request.mockReturnValueOnce(new Promise((resolve, reject) => {
      finish = () => outcome === '成功' ? resolve({ tableId: 'late', total: 1, matches: [0] }) : reject(new Error('旧生成失败'));
    })).mockResolvedValueOnce({ tableId: 'new', total: 1, matches: [] });
    manual([10]);
    const next = openTable([11]);
    expect(button(next(), '生成 ID 表')?.props.disabled).toBe(false);
    button(next(), '生成 ID 表')!.props.onClick();
    await flush();
    finish();
    await flush();
    expect(text(next())).not.toContain('旧生成失败');
    expect(table(openTable([11])())?.props.source.tableId).toBe('new');
    expect(table(openTable([10])())).toBeUndefined();
  });

  it('SPEC-28 切页继续观察同一生成，取消或失败不丢已发布表，迟到回执不覆盖下一次生成', async () => {
    let finish!: (value: unknown) => void;
    wire.request.mockResolvedValueOnce({ tableId: 'previous', total: 1, matches: [] })
      .mockRejectedValueOnce(new Error('生成失败'))
      .mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }))
      .mockResolvedValueOnce(undefined)
      .mockResolvedValueOnce({ tableId: 'current', total: 1, matches: [] });
    const first = manual([20]);
    await flush();
    button(first(), '生成 ID 表')!.props.onClick();
    await flush();
    expect(text(first())).toContain('生成失败');
    expect(table(first())?.props.source.tableId).toBe('previous');
    button(first(), '生成 ID 表')!.props.onClick();
    const next = openTable([20]);
    const cancel = button(next(), '取消生成')!;
    cancel.props.onClick();
    await flush();
    expect(table(next())?.props.source.tableId).toBe('previous');
    button(next(), '生成 ID 表')!.props.onClick();
    cancel.props.onClick();
    finish({ tableId: 'cancelled', total: 1, matches: [0] });
    await flush();
    expect(table(openTable([20])())?.props.source.tableId).toBe('current');
    expect(wire.request.mock.calls.filter(([command]) => command === 'tid.table.cancelGeneration')).toHaveLength(1);
  });

  it('SPEC-28 全局取消未确认时不重复发送，取消失败后仍可等待原生成', async () => {
    let finish!: (value: unknown) => void;
    wire.request.mockReturnValueOnce(new Promise((resolve) => { finish = resolve; }))
      .mockRejectedValueOnce(new Error('取消请求失败'));
    const first = manual([30]);
    button(first(), '取消生成')!.props.onClick();
    expect(button(first(), '取消生成')?.props.disabled).toBe(true);
    expect(button(openTable([31])(), '生成 ID 表')?.props.disabled).toBe(true);
    await flush();
    const next = openTable([30]);
    expect(text(next())).toContain('取消请求失败');
    expect(button(next(), '取消生成')?.props.disabled).toBe(false);
    finish({ tableId: 'continued', total: 1, matches: [] });
    await flush();
    expect(table(next())?.props.source.tableId).toBe('continued');
    expect(text(next())).not.toContain('取消请求失败');
  });

  it.each([true, false])('SPEC-28 成功发布和取消确认交错时不再使用已被替换的旧表（先收到取消 %s）', async (cancelFirst) => {
    // 网关已成功发布时，随后发出的取消可能空操作。两条 IPC 回执的抵达顺序不能决定旧表是否有效。
    let publish!: (value: unknown) => void, confirm!: (value?: unknown) => void;
    wire.request.mockResolvedValueOnce({ tableId: 'obsolete', total: 1, matches: [] })
      .mockReturnValueOnce(new Promise((resolve) => { publish = resolve; }))
      .mockReturnValueOnce(new Promise((resolve) => { confirm = resolve; }));
    const render = manual([40]);
    await flush();
    button(render(), '生成 ID 表')!.props.onClick();
    button(render(), '取消生成')!.props.onClick();
    if (cancelFirst) { confirm(); await flush(); }
    publish({ tableId: 'cancelled', total: 1, matches: [] });
    await flush();
    if (!cancelFirst) { confirm(); await flush(); }
    expect(table(render())).toBeUndefined();
    expect(button(render(), '生成 ID 表')?.props.disabled).toBe(false);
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
