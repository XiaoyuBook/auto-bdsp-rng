import { Children, isValidElement, type ReactElement, type ReactNode } from 'react';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { BackendEvent, Commands, HuntConfig, PreflightItem, RoundSummary } from '../contract/types';
import preflight from '../../../crates/core_scenarios/tests/fixtures/sample-preflight.json';
import { SampleBackend } from '../sample/backend';
import { beginSeedEdit, cancelSeedEdit, connectBackend, getState, missingRequired, navigate, saveSaves, saveSeedEdit, setState, updateSeedEdit } from '../store';
import { DEFAULT_SAVES } from '../lib/saves';
import { SeedConfigField, SeedEditCard } from '../ui/SeedConfigEditor';
import { SavesModal } from '../ui/Saves';
import { NumInput, Seg } from '../ui/common';
import { SearchMulti } from '../ui/SearchSelect';
import { fixedReason } from '../lib/target';
import { SPECIES, isStarter } from '../data/game';
import { OUTCOME } from '../ui/run';
import { FilterModal, HuntConfigView, HuntPage, HuntRun, TransitionConfigSlot } from './Hunt';
import { applyHuntDelayUpdates, huntDelayUpdates } from '../lib/hunt';
import { HuntDelayModal } from './HuntDelayModal';
import { RecordsPage } from './Records';

// 与页面现有测试一致，驱动真实 JSX 事件与预览请求，无需另加浏览器依赖。
type Hook = { value: unknown; deps?: readonly unknown[]; cleanup?: void | (() => void) };
const hooks = vi.hoisted(() => ({ index: 0, slots: [] as Hook[], effects: [] as Array<() => void> }));
vi.mock('react', async (load) => ({
  ...await load<typeof import('react')>(),
  useCallback: (fn: unknown) => fn,
  useState: (initial: unknown) => {
    const slot = hooks.slots[hooks.index++] ??= { value: typeof initial === 'function' ? initial() : initial };
    return [slot.value, (next: unknown) => { slot.value = typeof next === 'function' ? next(slot.value) : next; }];
  },
  useRef: (current: unknown) => (hooks.slots[hooks.index++] ??= { value: { current } }).value,
  useEffect: (effect: () => void | (() => void), deps?: readonly unknown[]) => {
    const slot = hooks.slots[hooks.index++] ??= { value: null };
    if (deps && deps.length === slot.deps?.length && deps.every((dep, i) => Object.is(dep, slot.deps?.[i]))) return;
    slot.deps = deps;
    hooks.effects.push(() => { slot.cleanup?.(); slot.cleanup = effect(); });
  },
  useMemo: (compute: () => unknown, deps: readonly unknown[]) => {
    const slot = hooks.slots[hooks.index++] ??= { value: null };
    if (!slot.deps || deps.length !== slot.deps.length || deps.some((dep, i) => !Object.is(dep, slot.deps?.[i]))) {
      slot.value = compute();
      slot.deps = deps;
    }
    return slot.value;
  },
}));
vi.mock('../store', async (load) => {
  const store = await load<typeof import('../store')>();
  return { ...store, useStore: (select: (state: ReturnType<typeof store.getState>) => unknown) => select(store.getState()) };
});

function mount(fn: () => ReactNode) {
  const slots: Hook[] = [];
  const render = () => {
    const parent = { ...hooks };
    Object.assign(hooks, { index: 0, slots, effects: [] });
    try {
      const tree = fn();
      hooks.effects.forEach((effect) => effect());
      return tree;
    } finally {
      Object.assign(hooks, parent);
    }
  };
  // 切换 TID 子页、折叠过场槽时 React 会卸载整张编辑卡，再次展示时重新创建 Hook。
  return Object.assign(render, { unmount: () => slots.splice(0).forEach((slot) => slot.cleanup?.()) });
}

type Node = ReactElement<Record<string, any>>;
function nodes(tree: ReactNode): Node[] {
  return Children.toArray(tree).flatMap((node) => isValidElement<Record<string, any>>(node) ? [node, ...nodes(node.props.children)] : []);
}
const find = (tree: ReactNode, name: string) => nodes(tree).find((node) => node.props['data-testid'] === name)!;
const text = (tree: ReactNode): string => Children.toArray(tree).map((node) => isValidElement<{ children?: ReactNode }>(node) ? text(node.props.children) : String(node)).join('');
const button = (tree: ReactNode, name: string) => nodes(tree).find((node) => node.type === 'button' && text(node.props.children) === name)!;
// 折叠行右侧带当前摘要，按标题开头查找。
const fold = (tree: ReactNode, name: string) => nodes(tree).find((node) => node.type === 'button' && node.props['aria-expanded'] !== undefined && text(node.props.children).startsWith(name))!;
const initial = getState();
let disconnect: (() => void) | undefined;

beforeEach(() => {
  vi.useFakeTimers();
  vi.stubGlobal('Image', class {});
  vi.stubGlobal('window', { setTimeout, setInterval });
});
afterEach(() => {
  disconnect?.();
  disconnect = undefined;
  setState(() => initial);
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

async function settle<T>(promise: Promise<T>) {
  await vi.advanceTimersByTimeAsync(160);
  return promise;
}

function readyHunt(backend: SampleBackend): HuntConfig {
  return { ...backend.hunt, loop: { kind: 'once' }, scripts: { ...backend.hunt.scripts, shiny: '阿尔宙斯.txt', reverse: null } };
}

// 回放网关检查项时保留页面发出的请求号与草稿修订号，其他操作仍通过样例公开接口。
function replayHuntChecks(backend: SampleBackend, checks: (config: HuntConfig) => PreflightItem[]) {
  const request = backend.request.bind(backend);
  vi.spyOn(backend, 'request').mockImplementation(async (command, payload) => {
    if (command !== 'hunt.preflight') return request(command, payload);
    const { config, requestId, configRevision } = payload as Commands['hunt.preflight']['req'];
    return { requestId, configRevision, items: checks(config) };
  });
}

// SPEC-03/05/10：实际执行输入控件的失焦提交。既要能输入原版允许的值，也不能只点一下就改写旧档。
it.each([
  { original: [900000, 2, 1], edited: [0, 11, 6] },
  { original: [900000, 2, 1], edited: [1000000, 2147483647, 2147483647] },
  { original: [1001000, 11, 6], edited: [1001000, 11, 6] },
  { original: [0, 0, 0], edited: [0, 0, 0] },
])('校正与补救按原版范围编辑和保留已有值 $edited', ({ original, edited }) => {
  const cfg = readyHunt(new SampleBackend());
  cfg.correction = { maxAdv: original[0], attempts: original[1], onFail: 'reseed', reseedAttempts: original[2] };
  const setCfg = vi.fn();
  const view = mount(() => HuntConfigView({ cfg, savedConfig: cfg, setCfg, dirty: false, applySaved: vi.fn() }));
  // 校正与补救收在「搜索与校正」折叠区里，先展开。
  fold(view(), '搜索与校正').props.onClick();
  nodes(view()).find((node) => node.type === 'button' && text(node).startsWith('上限 '))!.props.onClick();
  const dialog = nodes(view()).find(({ props }) => props.cfg === cfg && props.onClose && props.onChange)!;
  const render = mount(() => (dialog.type as (props: Node['props']) => ReactNode)(dialog.props));
  for (const [index, value] of edited.entries()) {
    const field = nodes(render()).filter(({ type }) => type === NumInput)[index];
    const control = mount(() => NumInput(field.props as Parameters<typeof NumInput>[0]));
    const input = () => nodes(control()).find(({ type }) => type === 'input')!.props;
    if (value !== original[index]) input().onChange({ target: { value: String(value) } });
    input().onBlur({});
  }
  expect(setCfg).not.toHaveBeenCalled();
  button((render() as Node).props.footer, '确定').props.onClick();
  expect(setCfg.mock.calls[0][0].correction).toEqual({ maxAdv: edited[0], attempts: edited[1], onFail: 'reseed', reseedAttempts: edited[2] });
});

// SPEC-15：正式网关只在 why 中返回尺寸差。一个或多个缺项时，具体原因都要出现在对应行。
it.each(['宽度', '高度'].flatMap((axis) => [true, false].map((more) => ({ axis, more }))))(
  '启动检查显示模板$axis超出 1 像素，同时缺少脚本 $more', async ({ axis, more }) => {
    const backend = new SampleBackend();
    disconnect = connectBackend(backend);
    setState(() => ({ connected: true, seedConfigs: backend.seedConfigs }));
    const cfg = readyHunt(backend);
    const why = `眼睛模板${axis} 16 像素大于识别区域${axis} 15 像素`;
    const checks: PreflightItem[] = [
      { id: 'seedConfig', label: 'Seed 配置', group: 'seed', required: true, status: 'missing', why,
        fix: { kind: 'editSeedConfig', configId: cfg.seedConfigId } },
      { id: 'video', label: '画面', group: 'device', required: true, status: 'ok', why: '视频未就绪或已经换代' },
    ];
    if (more) checks.push({ id: 'shiny', label: '撞闪脚本', group: 'script', required: true, status: 'missing', why: '需要脚本', detail: '脚本第一行无效' });
    replayHuntChecks(backend, () => checks);
    const view = mount(() => HuntConfigView({ cfg, savedConfig: cfg, dirty: false, setCfg: vi.fn(), applySaved: vi.fn() }));
    view();
    await vi.advanceTimersByTimeAsync(300);
    const tree = view();
    const panel = find(tree, 'preflight');
    expect(text(panel)).toContain(why);
    expect(text(panel)).not.toContain('视频未就绪');
    if (more) expect(text(panel)).toContain('脚本第一行无效');
    expect(text(find(tree, 'blocker'))).not.toContain(why);
    expect(nodes(panel).find((node) => node.props['data-fix'] === 'seedConfig')?.props.children).toBe('去补齐');
    expect(find(tree, 'start').props.disabled).toBe(true);
  });

// SPEC-03/05/19：缺撞闪和已移走的脚本均能从两处补齐，仅过场、逃跑需要先展开折叠区。
it.each(['shiny', 'transition', 'escape'] as const)('从两个入口重复补齐 %s 脚本', async (slot) => {
  const backend = new SampleBackend();
  const row = preflight[slot];
  replayHuntChecks(backend, () => [row as PreflightItem]);
  disconnect = connectBackend(backend);
  setState(() => ({ connected: true, seedConfigs: backend.seedConfigs }));
  const cfg = readyHunt(backend);
  cfg.escapeContinue = true;
  cfg.scripts[slot] = slot === 'shiny' ? null : '已移走.txt';
  const setCfg = vi.fn();
  const view = mount(() => HuntConfigView({ cfg, savedConfig: cfg, dirty: false, setCfg, applySaved: vi.fn() }));
  view();
  await vi.advanceTimersByTimeAsync(300);
  expect(text(find(view(), 'preflight'))).toContain('detail' in row ? row.detail : row.why);
  expect(text(find(view(), 'blocker'))).toContain(row.label);
  expect(find(view(), 'start').props.disabled).toBe(true);
  let seq = 0;
  for (const entry of ['row', 'blocker']) {
    expect(fold(view(), '过场与逃跑续搜').props['aria-expanded']).toBe(false);
    const fix = entry === 'row' ? nodes(view()).find((node) => node.props['data-fix'] === slot)! : find(view(), 'blocker-fix');
    fix.props.onClick();
    view();
    expect(fold(view(), '过场与逃跑续搜').props['aria-expanded']).toBe(slot !== 'shiny');
    const pickers = nodes(view()).filter(({ props }) => props.autoOpen);
    expect(pickers.map(({ props }) => props.category)).toEqual([slot]);
    expect(pickers[0].props.autoOpen).toBeGreaterThan(seq);
    seq = pickers[0].props.autoOpen;
    expect(getState().fixRequest).toBeNull();
    if (slot !== 'shiny') fold(view(), '过场与逃跑续搜').props.onClick();
  }
  expect(setCfg).not.toHaveBeenCalled();
});

// SPEC-09：托管沿用普通策略时两桶估值仍不同。跨窗口的固定值更新也要优先于挂载时读到的策略。
it.each([387, 390, 393].flatMap((species) => (['fixed', 'last'] as const).map((strategy) => ({ species, strategy }))))(
  '下轮预计从冻结值起步并跟随本桶的更新 $species / $strategy', async ({ species, strategy }) => {
    let emit!: (event: BackendEvent) => void;
    disconnect = connectBackend({ request: async () => undefined as never, subscribe(fn) { emit = fn; return () => {}; } });
    const cfg = readyHunt(new SampleBackend());
    const delay = strategy === 'last' ? 71 : 72;
    cfg.target = { ...cfg.target, species };
    cfg.delaysBySpecies = { [species]: { strategy, base: 72, nextEstimate: strategy === 'last' ? 75 : 72, window: 5 } };
    cfg.starterDelaysBySpecies = {};
    const runId = `frozen-${species}-${strategy}`;
    emit({ type: 'run.started', runId, kind: 'starter', startPoint: 'script', loop: cfg.loop, startedAt: 1 });
    emit({ type: 'round.started', summary: { runId, kind: 'starter', round: 1, startedAt: 1, outcome: 'running', candidateCount: 0, warnings: [], researchCount: 0,
      frozen: { species, strategy, delay, scriptWaitFrames: 0, target: cfg.target } } });
    const saved = { ...cfg, starterDelaysBySpecies: { [species]: { strategy: 'fixed' as const, base: 73, nextEstimate: 73, window: 5 } } };
    const view = mount(() => HuntRun({ cfg, saveDelay: async () => saved }));
    const card = () => nodes(view()).find((node) => typeof node.type === 'function' && node.type.name === 'FrozenCard')!.props;
    expect(card().nextEstimate).toBe(delay);
    emit({ type: 'delay.estimate', species, starter: true, nextEstimate: 74, reason: 'strategy' });
    expect(card().nextEstimate).toBe(74);
    card().onOpenDelay();
    const modal = nodes(view()).find((node) => node.type === HuntDelayModal)!;
    await modal.props.onChange(saved.starterDelaysBySpecies[species]);
    expect(card().nextEstimate).toBe(73);
    emit({ type: 'delay.estimate', species, starter: true, nextEstimate: 76, reason: 'strategy' });
    expect(card().nextEstimate).toBe(76);
    expect(getState().task?.summary?.frozen.delay).toBe(delay);
  },
);

// SPEC-09：已确认反例为首轮冻结 73、收到同桶预计 76 后进入第二轮，第二轮实际冻结仍为 73，
// 运行页却继续显示 76。上一轮的估算到新一轮开始即失效，新一轮的事件与回执照常生效。
it.each([387, 390, 393, 483].flatMap((species) => (['fixed', 'last'] as const).map((strategy) => ({ species, strategy }))))(
  '新一轮按实际冻结值重置下轮预计 $species / $strategy', async ({ species, strategy }) => {
    let emit!: (event: BackendEvent) => void;
    disconnect = connectBackend({ request: async () => undefined as never, subscribe(fn) { emit = fn; return () => {}; } });
    const kind = species === 483 ? 'hunt' as const : 'starter' as const;
    const starter = kind === 'starter';
    const cfg = readyHunt(new SampleBackend());
    cfg.target = { ...cfg.target, species };
    cfg.starterAuto = starter;
    cfg.delaysBySpecies = { [species]: { strategy, base: 73, nextEstimate: 73, window: 5 } };
    cfg.starterDelaysBySpecies = {};
    const round = (runId: string, n: number, delay: number) => emit({ type: 'round.started', summary: { runId, kind, round: n, startedAt: n, outcome: 'running',
      candidateCount: 0, warnings: [], researchCount: 0, frozen: { species, strategy, delay, scriptWaitFrames: 0, target: cfg.target } } });
    const estimate = (nextEstimate: number, other: Partial<{ species: number; starter: boolean }> = {}) =>
      emit({ type: 'delay.estimate', species, starter, nextEstimate, reason: 'sample', ...other });
    const saved = { ...cfg, delaysBySpecies: { [species]: { strategy, base: 75, nextEstimate: 75, window: 5 } } };
    const view = mount(() => HuntRun({ cfg, saveDelay: async () => saved }));
    const next = () => nodes(view()).find((node) => typeof node.type === 'function' && node.type.name === 'FrozenCard')!.props.nextEstimate;
    const runId = `rounds-${species}-${strategy}`;
    emit({ type: 'run.started', runId, kind, startPoint: 'script', loop: { kind: 'infinite' }, startedAt: 1 });
    estimate(70); // 首轮冻结前收到的事件已被冻结值吸收。
    round(runId, 1, 73);
    expect(next()).toBe(73);
    estimate(76);
    expect(next()).toBe(76);
    round(runId, 2, 73);
    expect(next()).toBe(73);
    expect(getState().task?.summary?.frozen.delay).toBe(73);
    // 新一轮的有效事件照常生效，同一轮的重复快照不会清掉它；其他物种和模式的事件不影响本页。
    estimate(77);
    round(runId, 2, 73);
    estimate(90, { species: species === 387 ? 390 : 387 });
    estimate(91, { starter: !starter });
    expect(next()).toBe(77);
    // 回执只属于保存时的轮次：先到的回执被同轮新事件取代，跨轮后回到冻结值。
    const card = () => nodes(view()).find((node) => typeof node.type === 'function' && node.type.name === 'FrozenCard')!.props;
    card().onOpenDelay();
    const modal = nodes(view()).find((node) => node.type === HuntDelayModal)!;
    await modal.props.onChange(saved.delaysBySpecies[species]);
    expect(next()).toBe(75);
    estimate(74);
    expect(next()).toBe(74);
    round(runId, 3, 74);
    expect(next()).toBe(74);
    estimate(78);
    // 重连回放：网关只重放当前轮开始后的估算，按轮次顺序回放后与断线前一致。
    emit({ type: 'run.started', runId, kind, startPoint: 'script', loop: { kind: 'infinite' }, startedAt: 1 });
    round(runId, 2, 73);
    round(runId, 3, 74);
    estimate(78);
    expect(next()).toBe(78);
    // 上一任务结束后立即启动新任务，不继承旧任务的估算。
    emit({ type: 'run.started', runId: `${runId}-next`, kind, startPoint: 'script', loop: { kind: 'infinite' }, startedAt: 2 });
    round(`${runId}-next`, 1, 72);
    expect(next()).toBe(72);
  },
);

// SPEC-09：冻结后、摘要前收到的新估算不消失；被冻住的版本迟到也不覆盖它。
it.each([
  ['old', 'new', 'round'], ['old', 'round', 'new'], ['new', 'old', 'round'],
  ['new', 'round', 'old'], ['round', 'old', 'new'], ['round', 'new', 'old'],
])('换轮广播顺序 %s %s %s 不会丢失新版估算', (...order) => {
  let emit!: (event: BackendEvent) => void;
  disconnect = connectBackend({ request: async () => undefined as never, subscribe(fn) { emit = fn; return () => {}; } });
  const runId = 'revision-run';
  const round = (n: number, delayRevision: number) => emit({ type: 'round.started', summary: {
    runId, kind: 'starter', round: n, startedAt: n, outcome: 'running', candidateCount: 0, warnings: [], researchCount: 0,
    frozen: { species: 387, strategy: 'fixed', delay: 73, scriptWaitFrames: 0, delayRevision },
  } });
  const estimate = (nextEstimate: number, delayRevision: number) =>
    emit({ type: 'delay.estimate', species: 387, starter: true, nextEstimate, reason: 'strategy', delayRevision });
  emit({ type: 'run.started', runId, kind: 'starter', startPoint: 'script', loop: { kind: 'infinite' }, startedAt: 1 });
  round(1, 9);
  for (const step of order) {
    if (step === 'round') round(2, 10);
    if (step === 'old') estimate(73, 10);
    if (step === 'new') estimate(76, 11);
  }
  expect(getState().delayEstimate?.nextEstimate).toBe(76);
  round(2, 10);
  expect(getState().delayEstimate?.nextEstimate).toBe(76);
  round(3, 11);
  estimate(76, 11);
  expect(getState().delayEstimate).toBeNull();
});

// SPEC-09：首轮摘要前同一修订可广播多个物种。枚举顺序及同桶迟到值，首轮必须选回自己的最新估算。
it.each([387, 390, 393, 483])('首轮摘要前按物种保留 Delay 估算 %i', (species) => {
  let emit!: (event: BackendEvent) => void;
  disconnect = connectBackend({ request: async () => undefined as never, subscribe(fn) { emit = fn; return () => {}; } });
  const starter = species !== 483;
  const kind = starter ? 'starter' as const : 'hunt' as const;
  const other = species === 390 ? 393 : 390;
  const cfg = readyHunt(new SampleBackend());
  cfg.target = { ...cfg.target, species };
  cfg.starterAuto = starter;
  const view = mount(() => HuntRun({ cfg, saveDelay: vi.fn() }));
  const next = () => nodes(view()).find((node) => typeof node.type === 'function' && node.type.name === 'FrozenCard')!.props.nextEstimate;
  for (const order of [[species, other], [other, species], [species, other, species]]) {
    const runId = order.join('-');
    const run = { runId, kind, startPoint: 'capture' as const, loop: { kind: 'infinite' as const }, startedAt: 1 };
    // 准备阶段取消后换一个任务，即便旧任务收到过更高的修订号也不能串到本次。
    emit({ type: 'run.preparing', ...run, runId: `${runId}-old` });
    emit({ type: 'delay.estimate', species, starter, nextEstimate: 70, reason: 'strategy', delayRevision: 15 });
    emit({ type: 'run.preparing', ...run });
    order.forEach((id, i) => emit({ type: 'delay.estimate', species: id, starter,
      nextEstimate: i === 2 ? 74 : id === species ? 76 : 71, reason: 'strategy', delayRevision: i === 2 ? 10 : 11 }));
    emit({ type: 'delay.estimate', species, starter: !starter, nextEstimate: 72, reason: 'strategy', delayRevision: 12 });
    emit({ type: 'run.started', ...run });
    const round = (n: number, delayRevision: number) => emit({ type: 'round.started', summary: {
      runId, kind, round: n, startedAt: n, outcome: 'running', candidateCount: 0, warnings: [], researchCount: 0,
      frozen: { species, strategy: 'fixed', delay: 73, scriptWaitFrames: 0, delayRevision },
    } });
    round(1, 10);
    expect(getState().delayEstimate).toMatchObject({ species, starter, nextEstimate: 76, delayRevision: 11 });
    expect(next()).toBe(76);
    round(2, 11);
    expect(getState().delayEstimate).toBeNull();
    expect(next()).toBe(73);
  }
});

// SPEC-08/09: 同物种普通和托管共用策略时，陈旧窗口发来的另一桶估算也不能覆盖运行页。
it.each([387, 390, 393].flatMap((species) => [true, false].map((starter) => ({ species, starter }))))(
  '下轮估算只接收当前物种和模式 $species / $starter', ({ species, starter }) => {
    let emit!: (event: BackendEvent) => void;
    disconnect = connectBackend({ request: async () => undefined as never, subscribe(fn) { emit = fn; return () => {}; } });
    const cfg = readyHunt(new SampleBackend());
    cfg.target = { ...cfg.target, species };
    cfg.starterAuto = !starter; // 模拟另一窗口已切换配置，运行上下文仍以本轮冻结为准。
    cfg.delaysBySpecies = { [species]: { strategy: 'last', base: 66, nextEstimate: 66, window: 5 } };
    cfg.starterDelaysBySpecies = {};
    const start = (kind: 'hunt' | 'starter') => {
      const runId = `estimate-${kind}`;
      emit({ type: 'run.started', runId, kind, startPoint: 'script', loop: cfg.loop, startedAt: 1 });
      emit({ type: 'round.started', summary: { runId, kind, round: 1, startedAt: 1, outcome: 'running', candidateCount: 0, warnings: [], researchCount: 0,
        frozen: { species, strategy: 'last', delay: 66, scriptWaitFrames: 0, target: cfg.target } } });
      const view = mount(() => HuntRun({ cfg, saveDelay: vi.fn() }));
      return () => nodes(view()).find((node) => typeof node.type === 'function' && node.type.name === 'FrozenCard')!.props.nextEstimate;
    };
    const next = start(starter ? 'starter' : 'hunt');
    expect(next()).toBe(66);
    emit({ type: 'delay.estimate', species, starter: !starter, nextEstimate: 100, reason: 'strategy' });
    expect(next()).toBe(66);
    emit({ type: 'delay.estimate', species, starter, nextEstimate: 72, reason: 'sample' });
    expect(next()).toBe(72);
    emit({ type: 'delay.estimate', species: 483, starter, nextEstimate: 90, reason: 'strategy' });
    emit({ type: 'delay.estimate', species, starter: !starter, nextEstimate: 100, reason: 'sample' });
    expect(next()).toBe(72);
    // 旧版事件没有模式字段，沿用本次运行模式，下一任务不得继承旧事件。
    emit({ type: 'delay.estimate', species, nextEstimate: 74, reason: 'sample' });
    expect(next()).toBe(74);
    expect(getState().task?.summary?.frozen.delay).toBe(66);
    expect(start(starter ? 'hunt' : 'starter')()).toBe(66);
  },
);

// SPEC-15/18：试测可能继续占用控制器并发保活键。覆盖切子页、取消编辑和跨页时启动回执与进度的不同次序。
it.each((['tid', 'transition'] as const).flatMap((kind) =>
  ['切子页', '取消', '迟到开始', '迟到进度', '先到进度', '已结束'].map((step) => ({ kind, step }))))(
  '$kind 编辑器只停止本次试测，迟到回执不影响手动采集 $step', async ({ kind, step }) => {
    const source = new SampleBackend();
    const cfg = source.seedConfigs.find((item) => item.kind === kind)!;
    const mode = kind === 'tid' ? 'tid' : 'correction';
    const scope = kind === 'tid' ? 'tid.seed' : 'hunt.transition';
    let push!: (event: BackendEvent) => void;
    let accept!: () => void;
    const request = vi.fn(async (command: string) => {
      if (command === 'capture.start' || command === 'capture.correct') await new Promise<void>((resolve) => { accept = resolve; });
      return undefined as never;
    });
    disconnect = connectBackend({ request, subscribe(listener) { push = listener; return () => {}; } });
    const progress = { type: 'capture.progress', mode, done: 0, total: kind === 'tid' ? 64 : 7, test: true } as const;
    const terminal = { type: 'capture.result', mode, ok: false, message: '已停止', test: true } as const;
    const stops = () => request.mock.calls.filter(([command]) => command === 'capture.stop').length;
    setState(() => ({ nav: { page: kind === 'tid' ? 'tid' : 'hunt', seq: 1 }, seedConfigs: [cfg],
      devices: { ...source.devices, video: { ...source.devices.video, status: 'connected' } }, lastSuccessfulSeed: { source: 'manual', seed0: 'A', seed1: 'B' } }));
    await beginSeedEdit('edit', cfg.id, scope);
    const editor = mount(() => SeedEditCard({ testId: 'test' }));
    const start = find(editor(), 'seed-test');
    expect(start.props.disabled).toBe(false);
    const pending = start.props.onClick();
    expect(request).toHaveBeenCalledWith(kind === 'tid' ? 'capture.start' : 'capture.correct',
      { configId: cfg.id, test: true, ...(kind === 'tid' ? { mode } : { seed0: 'A', seed1: 'B' }) });
    if (step === '切子页' || step === '取消' || step === '已结束') {
      push(progress);
      expect(button(editor(), '停止测试')).toBeDefined();
    }
    const late = step === '迟到开始' || step === '先到进度' || step === '已结束';
    if (!late) { accept(); await pending; }
    if (step === '已结束') {
      push(terminal);
      push({ type: 'capture.progress', mode: 'seed', done: 0, total: 40 });
    }
    if (step === '取消') cancelSeedEdit();
    if (step === '迟到开始' || step === '已结束') navigate('capture');
    editor.unmount();
    if (step === '先到进度') {
      expect(stops()).toBe(0);
      push(progress);
      expect(stops()).toBe(1);
    }
    if (late) { accept(); await pending; }
    if (step === '迟到开始' || step === '迟到进度') push(progress);
    expect(stops(), step).toBe(step === '已结束' ? 0 : 1);
    if (stops()) expect(request).toHaveBeenCalledWith('capture.stop', { test: true });
    if (step === '切子页') {
      // 未收到终态前再切回来仍能停止，且不会把旧试测当作可取消的普通草稿。
      expect(button(editor(), '停止测试')).toBeDefined();
      expect(find(editor(), 'seed-cancel').props.disabled).toBe(true);
    }
    push(step === '已结束' ? { type: 'capture.result', mode: 'seed', ok: false, message: '已停止' } : terminal);
    if (step === '切子页') {
      find(editor(), 'seed-cancel').props.onClick();
      editor.unmount();
      expect(stops()).toBe(1);
    }
    expect(getState().capture).toBeNull();
  },
);

// SPEC-15/18：停止命令到达宿主时可能已经是另一种捕获。保留旧调用，但新页面要带上来源。
it.each([false, true])('手动与试测不接受另一入口迟到的停止 test=$0', async (test) => {
  const source = new SampleBackend();
  disconnect = connectBackend(source);
  await source.request('capture.start', { configId: 'config_cave.json', mode: 'seed', test });
  await source.request('capture.stop', { test: !test });
  expect(getState().capture).toMatchObject({ done: 0, test });
  await source.request('capture.stop', { test });
  expect(getState().capture).toBeNull();
});

// SPEC-15/18：启动被拒绝后可以重试，停止被拒绝后返回同一试测仍能再次停止。
it('试测请求失败可恢复且不会静默吞掉失败原因', async () => {
  const source = new SampleBackend();
  const cfg = source.seedConfigs[0];
  let push!: (event: BackendEvent) => void;
  const request = vi.fn(async (command: string) => undefined as never);
  disconnect = connectBackend({ request, subscribe(listener) { push = listener; return () => {}; } });
  setState(() => ({ seedConfigs: [cfg], devices: { ...source.devices, video: { ...source.devices.video, status: 'connected' } } }));
  await beginSeedEdit('edit', cfg.id);
  const editor = mount(() => SeedEditCard({ testId: 'test' }));
  request.mockRejectedValueOnce(new Error('模拟启动失败'));
  await find(editor(), 'seed-test').props.onClick();
  expect(getState().toasts.at(-1)?.text).toContain('模拟启动失败');
  await find(editor(), 'seed-test').props.onClick();
  expect(request.mock.calls.filter(([command]) => command === 'capture.start')).toHaveLength(2);
  push({ type: 'capture.progress', test: true, mode: 'seed', done: 0, total: 40 });
  request.mockRejectedValueOnce(new Error('模拟停止失败'));
  button(editor(), '停止测试').props.onClick();
  await vi.advanceTimersByTimeAsync(0);
  expect(getState().toasts.at(-1)?.text).toContain('模拟停止失败');
  button(editor(), '停止测试').props.onClick();
  expect(request.mock.calls.filter(([command]) => command === 'capture.stop')).toHaveLength(2);
});

// SPEC-03/15：临时隐藏只收起当前卡的匹配框。切回时保留 ROI、阈值和未保存模板，切走后取消才丢弃。
it.each(['暂时隐藏', '另一个槽已打开'] as const)('Seed 编辑器预览交接 %s', async (step) => {
  const source = new SampleBackend();
  const cfg = source.seedConfigs.find((item) => item.kind === 'starter')!;
  const request = vi.fn(async (command: string, payload: unknown) => undefined as never);
  disconnect = connectBackend({ request, subscribe: () => () => {} });
  setState(() => ({ seedConfigs: source.seedConfigs }));
  let fixedId: string | undefined = cfg.id;
  const field = mount(() => SeedConfigField({ scope: 'hunt.seed', value: 'config_bebe.json', kinds: ['normal'], fixedId }));
  await find(field(), 'seed-config-edit').props.onClick();
  const roi = { ...cfg.roi, x: cfg.roi.x + 3 };
  updateSeedEdit({ threshold: 0.62, roi });
  setState(({ seedEdit }) => ({ seedEdit: { ...seedEdit!, template: { draftId: 'eye', rect: roi, frameId: 1, url: 'draft/eye' } } }));
  const draft = getState().seedEdit;
  const editor = mount(() => SeedEditCard({ testId: 'test' }));
  const preview = { configId: cfg.id, threshold: 0.62, roi, templateDraftId: 'eye' };
  editor();
  await vi.advanceTimersByTimeAsync(100);
  expect(request).toHaveBeenLastCalledWith('config.previewRoi', preview);
  fixedId = undefined;
  expect(nodes(field()).some((node) => node.type === SeedEditCard)).toBe(false);
  if (step === '另一个槽已打开') await beginSeedEdit('edit', 'config_transition.json', 'hunt.transition');
  editor.unmount();
  if (step === '另一个槽已打开') {
    expect(request).toHaveBeenCalledTimes(1);
    expect(getState().seedEdit?.scope).toBe('hunt.transition');
    return;
  }
  expect(request).toHaveBeenLastCalledWith('config.previewRoi', { clear: true, keepDrafts: true });
  expect(getState().seedEdit).toBe(draft);
  fixedId = cfg.id;
  expect(nodes(field()).some((node) => node.type === SeedEditCard)).toBe(true);
  editor();
  await vi.advanceTimersByTimeAsync(100);
  expect(request).toHaveBeenLastCalledWith('config.previewRoi', preview);
  find(editor(), 'seed-cancel').props.onClick();
  editor.unmount();
  expect(request).toHaveBeenLastCalledWith('config.previewRoi', { clear: true });
  expect(getState().seedEdit).toBeNull();
});

// SPEC-03/15：托管固定配置与普通槽共用选择器，切换方式或更换配置都不能接收先前编辑的回执。
it.each(['切换后编辑', '托管回执迟到', '普通回执迟到', '普通新增', '重开同槽'] as const)('Seed 绑定隔离 %s', async (step) => {
  const source = new SampleBackend();
  const fixed = 'config_starter.json';
  const normal = 'config_bebe.json';
  let starter = step === '切换后编辑' || step === '托管回执迟到';
  let selected = normal;
  let accept!: () => void;
  disconnect = connectBackend({ subscribe: () => () => {}, async request(command, payload) {
    if (command !== 'config.saveSeed') return undefined as never;
    await new Promise<void>((resolve) => { accept = resolve; });
    return (payload as { config: unknown }).config as never;
  } });
  setState(() => ({ seedConfigs: source.seedConfigs }));
  const field = mount(() => SeedConfigField({ scope: 'hunt.seed', value: selected, kinds: ['normal'],
    fixedId: starter ? fixed : undefined, onChange: (id) => { selected = id; } }));
  await find(field(), starter ? 'seed-config-edit' : 'seed-config-new').props.onClick();
  updateSeedEdit({ threshold: 0.62 });
  const draft = getState().seedEdit!.cfg;
  expect(nodes(field()).some((node) => node.type === SeedEditCard)).toBe(true);
  if (step === '切换后编辑') {
    starter = false;
    expect(nodes(field()).some((node) => node.type === SeedEditCard)).toBe(false);
    expect(find(field(), 'seed-config-select').props.disabled).toBe(false);
    return;
  }
  const saved = saveSeedEdit();
  if (step === '托管回执迟到') starter = false;
  if (step === '普通回执迟到') selected = 'config_cave.json';
  if (step === '重开同槽') await beginSeedEdit('edit', normal, 'hunt.seed');
  field();
  accept();
  await saved;
  field();
  expect(getState().seedConfigs.find((item) => item.id === draft.id)?.threshold).toBe(0.62);
  expect(selected).toBe(step === '普通新增' ? draft.id : step === '普通回执迟到' ? 'config_cave.json' : normal);
  if (step === '重开同槽') expect(getState().seedEdit?.baseId).toBe(normal);
});

// SPEC-03: 两个配置独立选择，直接编辑和预检编辑都只回写自己的槽。
it.each(['direct', 'preflight'] as const)('通过 %s 编辑、取消并重开普通与过场配置', async (entry) => {
  const backend = new SampleBackend();
  disconnect = connectBackend(backend);
  const normalId = 'config_cave.json';
  const transitionId = 'config_transition.json';
  if (entry === 'preflight') backend.seedConfigs.forEach((config) => { config.hasTemplate = false; });
  setState(() => ({ nav: { page: 'hunt', seq: 1 }, seedConfigs: structuredClone(backend.seedConfigs), connected: true, devices: backend.devices }));
  const initialConfig = readyHunt(backend);
  initialConfig.scripts.transition = '达克莱伊过场.txt';
  initialConfig.transitionConfigId = undefined;
  let config: HuntConfig = initialConfig;
  const setCfg = (next: HuntConfig) => { config = next; };
  const request = vi.spyOn(backend, 'request');
  const view = mount(() => HuntConfigView({ cfg: config, savedConfig: initialConfig, setCfg, dirty: true, applySaved: vi.fn() }));
  fold(view(), '过场与逃跑续搜').props.onClick();
  const renderSlot = (component: typeof SeedConfigField | typeof TransitionConfigSlot) =>
    mount(() => component(nodes(view()).find((node) => node.type === component)!.props as never));
  const normal = renderSlot(SeedConfigField);
  const transition = renderSlot(TransitionConfigSlot);
  find(normal(), 'seed-config-select').props.onChange({ target: { value: normalId } });
  nodes(transition()).find((node) => node.type === 'select')!.props.onChange({ target: { value: transitionId } });
  expect(nodes(transition()).find((node) => node.type === 'select')!.props.value).toBe(transitionId);
  expect(text(transition())).toContain('当前配置将采集 7 眨');
  view();
  await vi.advanceTimersByTimeAsync(300);

  for (const [slot, id, other, check] of [[normal, normalId, transition, 'seedConfig'], [transition, transitionId, normal, 'transitionConfig']] as const) {
    if (entry === 'preflight' && check === 'transitionConfig') fold(view(), '过场与逃跑续搜').props.onClick();
    const open = () => entry === 'preflight'
      ? nodes(view()).find((node) => node.props['data-fix'] === check)!.props.onClick()
      : check === 'seedConfig' ? find(slot(), 'seed-config-edit').props.onClick() : button(slot(), '编辑此配置').props.onClick();
    open();
    expect(getState().seedEdit).toMatchObject({ scope: check === 'seedConfig' ? 'hunt.seed' : 'hunt.transition', baseId: id });
    const editorNode = nodes(slot()).find((node) => typeof node.type === 'function' && node.type.name === 'SeedEditCard')!;
    expect(editorNode).toBeDefined();
    expect(nodes(other()).some((node) => node.type === editorNode.type)).toBe(false);
    const editor = mount(() => (editorNode.type as (p: Node['props']) => ReactNode)(editorNode.props));
    find(editor(), 'seed-onepk').props.onChange({ target: { checked: true } });
    find(editor(), 'seed-cancel').props.onClick();
    expect(getState().seedEdit).toBeNull();
    expect(getState().seedConfigs.find((item) => item.id === id)?.onePkNpc).toBe(false);
    open();
    find(editor(), 'seed-onepk').props.onChange({ target: { checked: true } });
    // 测试无浏览器画布，用一份有效模板代替人工框选并走预览保存流程。
    backend['templates'].set(id, { rect: { x: 0, y: 0, w: 2, h: 2 }, url: '', data: new Float32Array(4), w: 2, h: 2, norm: 1 });
    await settle(find(editor(), 'seed-save').props.onClick());
    expect(getState().seedSaved?.scope).toBe(check === 'seedConfig' ? 'hunt.seed' : 'hunt.transition');
    other();
    slot();
    expect(config).toMatchObject({ seedConfigId: normalId, transitionConfigId: transitionId });
  }
  expect(text(transition())).not.toContain('当前配置将采集 7 眨');
  await settle(button(view(), '保存配置').props.onClick());
  const reopened = await settle(backend.request('hunt.getConfig', {}));
  expect(reopened).toMatchObject({ seedConfigId: normalId, transitionConfigId: transitionId });
  expect(backend.seedConfigs.find((item) => item.id === transitionId)?.onePkNpc).toBe(true);
  const result = await backend.request('hunt.preflight', { config: reopened });
  const items = Array.isArray(result) ? result : result.items;
  expect(items.filter((item) => item.id === 'seedConfig' || item.id === 'transitionConfig').map(({ id, status }) => [id, status]))
    .toEqual([['seedConfig', 'ok'], ['transitionConfig', 'ok']]);
  expect(missingRequired(items)).toEqual([]);
  view();
  await vi.advanceTimersByTimeAsync(300);
  expect(text(find(view(), 'preflight'))).toContain('样例仅演示操作，实际检查以桌面端为准');
  expect(find(view(), 'start').props.disabled).toBe(false);
  const started = find(view(), 'start').props.onClick();
  await vi.advanceTimersByTimeAsync(350);
  await started;
  for (const command of ['hunt.preflight', 'hunt.start']) {
    expect(request).toHaveBeenCalledWith(command, expect.objectContaining({ config: expect.objectContaining({ seedConfigId: normalId, transitionConfigId: transitionId }) }));
  }
});

// SPEC-09/9C：历史表只供未提交显式更新列表的旧客户端使用，校准提交空列表不得带回旧值。
it.each(['empty', 'explicit', 'legacy'] as const)('同传旧托管表时按显式 Delay 更新保存 %s', async (mode) => {
  const backend = new SampleBackend();
  const fixed = (base: number) => ({ ...backend.hunt.delay, base, nextEstimate: base });
  backend.hunt.starterDelaysBySpecies = { 387: fixed(72) };
  const config = await settle(backend.request('hunt.saveConfig', {
    config: backend.hunt, starterDelayUpdates: { 387: fixed(70) },
    ...(mode === 'legacy' ? {} : { delayUpdates: mode === 'empty' ? [] : [{ species: 387, starter: true, delay: fixed(74) }] }),
  }));
  expect(config.starterDelaysBySpecies?.[387]?.base).toBe(mode === 'legacy' ? 70 : mode === 'empty' ? 72 : 74);
});

// SPEC-21：搜索上限在「搜索与校正」里，展开后注明从 Seed 第 0 帧起算、含两端。
it.each([0, 1, 100_000, 1_000_000_000])('搜索上限 %i 从 Seed 第 0 帧起算', (range) => {
  const cfg = { ...readyHunt(new SampleBackend()), range };
  const view = mount(() => HuntConfigView({ cfg, savedConfig: cfg, setCfg: vi.fn(), dirty: false, applySaved: vi.fn() }));
  expect(nodes(view()).some((node) => node.props.id === 'hunt-search-range')).toBe(false);
  fold(view(), '搜索与校正').props.onClick();
  const tree = view();
  expect(fold(tree, '搜索与校正').props['aria-expanded']).toBe(true);
  expect(nodes(tree).find((node) => node.props.id === 'hunt-search-range')!.props.value).toBe(range);
  expect(text(tree)).toContain('搜索上限');
  expect(text(tree)).toContain('从 Seed 第 0 帧起算，包含第 0 帧和上限帧。校正后继续使用这张候选表。');
});

// 运行参数有误时「搜索与校正」自动展开；参数恢复后回到玩家上次的折叠状态。
it.each([
  { status: 'missing' as const, open: true },
  { status: 'ok' as const, open: false },
])('运行参数 $status 时搜索与校正展开 $open', async ({ status, open }) => {
  const backend = new SampleBackend();
  replayHuntChecks(backend, () => [{ id: 'parameters', label: '运行参数', group: 'target', required: true, status, why: '请检查起点、范围、循环次数或判闪阈值' }]);
  disconnect = connectBackend(backend);
  setState(() => ({ connected: true, seedConfigs: backend.seedConfigs }));
  const cfg = readyHunt(backend);
  const view = mount(() => HuntConfigView({ cfg, savedConfig: cfg, setCfg: vi.fn(), dirty: false, applySaved: vi.fn() }));
  view();
  await vi.advanceTimersByTimeAsync(300);
  const tree = view();
  expect(fold(tree, '搜索与校正').props['aria-expanded']).toBe(open);
  expect(nodes(tree).some((node) => node.props.id === 'hunt-search-range')).toBe(open);
});

// SPEC-19: 正式网关没有为未选逃跑脚本返回必需项，表单也应提示按反查配置收尾。
it.each([false, true])('空逃跑槽不标为必需，反查脚本已选 %s', (reverse) => {
  const cfg = readyHunt(new SampleBackend());
  cfg.escapeContinue = true;
  cfg.scripts.reverse = reverse ? '捕捉反查脚本.txt' : null;
  const view = mount(() => HuntConfigView({ cfg, savedConfig: cfg, setCfg: vi.fn(), dirty: false, applySaved: vi.fn() }));
  fold(view(), '过场与逃跑续搜').props.onClick();
  expect(text(view())).toContain('逃跑续搜可选');
  expect(text(view())).toContain('未选择逃跑脚本时按反查配置收尾');
});

// SPEC-09: 旧槽字段兼容往返，两种队首状态均只用六个脚本槽通过预检。
it.each((['sync', 'noSync'] as const).flatMap((mode) => [false, true].map((legacy) => ({ mode, legacy }))))('预检与重开 $mode / 旧槽 $legacy', async ({ mode, legacy }) => {
  const backend = new SampleBackend();
  const config = readyHunt(backend);
  const scripts = { ...config.scripts, reverse: '捕捉反查脚本.txt', transition: '达克莱伊过场.txt', escape: '我的/逃跑.txt',
    ...(legacy ? { sync_switch: 'old-switch.txt', sync_shiny: 'old-shiny.txt' } : {}) };
  await settle(backend.request('hunt.saveConfig', { config: { ...config, scripts, syncMode: mode, syncNature: '固执' } }));
  const reopened = await settle(backend.request('hunt.getConfig', {}));
  expect(reopened.scripts).toEqual(scripts);
  const result = await backend.request('hunt.preflight', { config: reopened });
  const items = Array.isArray(result) ? result : result.items;
  expect(missingRequired(items)).toEqual([]);
  expect(items.some(({ id }) => id === 'sync_switch' || id === 'sync_shiny')).toBe(false);
});

// SPEC-12: 自定义脚本刷御三家仍看战斗按钮，但阈值取普通模式并允许关闭。
it.each([
  ...[387, 390, 393].flatMap((species) => [false, true].map((managed) => ({ species, managed, battle: true }))),
  ...[483, 493].map((species) => ({ species, managed: false, battle: false })),
])('判闪提示按物种、阈值按模式 $species / $managed', ({ species, managed, battle }) => {
  const backend = new SampleBackend();
  const cfg = readyHunt(backend);
  cfg.target = { ...cfg.target, species };
  cfg.starterAuto = managed;
  cfg.shinyThresholdSec = 4.5;
  cfg.starterShinyThresholdSec = 5.5;
  const setCfg = vi.fn();
  const view = mount(() => HuntConfigView({ cfg, savedConfig: cfg, setCfg, dirty: false, applySaved: vi.fn() }));
  const tree = view();
  const input = nodes(tree).find((node) => node.props.id === 'hunt-shiny-threshold')!;
  expect(input.props.value).toBe(managed ? 5.5 : 4.5);
  expect(input.props.min).toBe(managed ? 0.05 : 0);
  input.props.onChange(6.5);
  expect(setCfg).toHaveBeenCalledWith(expect.objectContaining({
    shinyThresholdSec: managed ? 4.5 : 6.5, starterShinyThresholdSec: managed ? 6.5 : 5.5,
  }));
  expect(text(tree)).toContain(battle ? '「去吧/上吧」到战斗按钮' : '「出现了！」到「去吧/上吧」');
  expect(text(tree)).toContain('间隔达到阈值');
  if (!managed) {
    expect(text(tree)).toContain('设为 0 可关闭自动判闪');
    cfg.shinyThresholdSec = 0;
    expect(text(view())).toContain('自动 OCR 判闪已关闭');
  }
});

// SPEC-11/12: 历史结果依据判闪证据，未识别与关闭判闪都需要人工核对。
it.each([
  { threshold: 0, recognized: true, outcome: 'unknown' },
  { threshold: 5, recognized: true, outcome: 'notShiny' },
  { threshold: 4.71, recognized: true, outcome: 'notShiny' },
  { threshold: 5, recognized: false, outcome: 'unknown' },
  { threshold: 4, recognized: false, outcome: 'unknown' },
] as const)('历史结果 $threshold 秒 / 识别成功 $recognized → $outcome', async ({ threshold, recognized, outcome }) => {
  // 使用固定历史回执核对展示与筛选；判闪阈值和识别状态的判定由 Rust 场景测试覆盖。
  const runId = 'history';
  const record: RoundSummary = { runId, round: 1, kind: 'hunt', startedAt: 1, endedAt: 2, outcome,
    frozen: { species: 493, strategy: 'fixed', delay: 80, scriptWaitFrames: 36, shinyThresholdSec: threshold },
    candidateCount: 0, warnings: recognized ? [] : ['未识别到判闪对话'], researchCount: 0 };
  const request = vi.fn(async (command: string) => command === 'records.rounds' ? [record] : []);
  disconnect = connectBackend({ request: request as never, subscribe: () => () => {} });
  setState(() => ({ connected: true }));
  const label = outcome === 'unknown' ? '未判定／待人工核对' : '未出闪';
  expect(OUTCOME[outcome].l).toBe(label);
  expect(OUTCOME.unknown.tone).not.toBe(OUTCOME.notShiny.tone);
  const page = RecordsPage() as Node;
  const view = mount(() => (page.type as (props: Node['props']) => ReactNode)(page.props));
  view();
  await vi.advanceTimersByTimeAsync(160);
  expect(request).toHaveBeenCalledWith('records.rounds', expect.any(Object));
  expect(text(view())).toContain(label);
  nodes(view()).find((node) => node.props.options?.some(({ v }: { v: string }) => v === 'issue'))!.props.onChange('issue');
  expect(text(view()).includes(label)).toBe(outcome === 'unknown');
});

// SPEC-03/15: 时间延迟只能保存非负有限秒数，Timeline NPC 的 -1 继续表示历史哨兵。
it.each([-1, -0.01, 0, 0.25, 1000, Number.NaN, Number.POSITIVE_INFINITY])('时间延迟 %s 的输入约束与预览保存一致', async (timeDelay) => {
  const backend = new SampleBackend();
  disconnect = connectBackend(backend);
  const base = backend.seedConfigs.find(({ id }) => id === 'config_transition.json')!;
  const config = { ...base, advanced: { ...base.advanced, timeDelay, timelineNpc: -1 } };
  setState(() => ({ seedConfigs: backend.seedConfigs, seedEdit: { mode: 'edit', baseId: base.id, cfg: structuredClone(base), page: 'hunt', scope: 'hunt.seed', template: null } }));
  const field = mount(() => SeedConfigField({ value: base.id, scope: 'hunt.seed' }));
  const editorNode = nodes(field()).find((node) => typeof node.type === 'function' && node.type.name === 'SeedEditCard')!;
  const editor = mount(() => (editorNode.type as (p: Node['props']) => ReactNode)(editorNode.props));
  const input = nodes(editor()).find((node) => node.props.id === 'seed-time-delay');
  expect(input?.props).toMatchObject({ min: 0, step: 'any' });
  input!.props.onChange({ currentTarget: { valueAsNumber: timeDelay } });
  const valid = Number.isFinite(timeDelay) && timeDelay >= 0;
  expect(find(editor(), 'seed-save').props.disabled).toBe(!valid);
  expect(getState().seedEdit?.cfg.advanced).toMatchObject({ timeDelay, timelineNpc: base.advanced.timelineNpc });
  const request = backend.request('config.saveSeed', { config, mode: 'update' });
  const check = valid ? expect(request).resolves.toMatchObject({ advanced: { timeDelay, timelineNpc: -1 } })
    : expect(request).rejects.toThrow('时间延迟必须为非负有限秒数');
  await vi.advanceTimersByTimeAsync(160);
  await check;
});

// SPEC-32：档案取自 BDSP 共享存档。磁盘上的档案只是副本，页面按当前存档展示和提交；
// 切换存档立即生效，不算定点配置的未保存修改。
it.each([
  { version: 'BD', tid: 0, sid: 65535 },
  { version: 'SP', tid: 65535, sid: 0 },
  { version: 'SP', tid: 32123, sid: 54321 },
] as const)('切换到存档 $version/$tid/$sid 后预检、保存都提交该档案', async (profile) => {
  const backend = new SampleBackend();
  backend.hunt = { ...readyHunt(backend), profile: { version: 'SP', tid: 1, sid: 2 } };
  disconnect = connectBackend(backend);
  setState(() => ({ connected: true, seedConfigs: backend.seedConfigs, devices: backend.devices }));
  const request = vi.spyOn(backend, 'request');
  const page = await reopenHunt();
  expect(page().cfg.profile).toEqual({ version: 'BD', tid: 12345, sid: 54321 });
  expect(page().dirty).toBe(false);
  await settle(saveSaves({ active: '2', saves: [...DEFAULT_SAVES.saves, { id: '2', name: '新存档', ...profile }] }));
  expect(page().cfg.profile).toEqual(profile);
  expect(page().dirty).toBe(false);
  const view = mount(() => HuntConfigView(page()));
  view();
  await vi.advanceTimersByTimeAsync(300);
  expect(request).toHaveBeenCalledWith('hunt.preflight', expect.objectContaining({ config: expect.objectContaining({ profile }) }));
  page().setCfg({ ...page().cfg, range: 54321 });
  await settle(button(view(), '保存配置').props.onClick());
  expect(backend.hunt.profile).toEqual(profile);
  expect(page().dirty).toBe(false);
});

// SPEC-08: 同物种两个桶可有相同轮号，未保存的物种/模式草稿必须随操作明确传输。
it.each([387, 390, 393].flatMap((species) => [true, false].map((starter) => ({ species, starter }))))(
  '划除第 1 轮明确指向物种 $species 的 starter=$starter 桶', async ({ species, starter }) => {
    const delay = { strategy: 'fixed', base: 72, window: 5, nextEstimate: 72 } as const;
    const request = vi.fn(async (command: string) => command === 'hunt.delaySamples'
      ? { delay, total: 1, rows: [{ round: 1, observedAt: '', candidates: [72], excluded: false, status: 'fixed_strategy' }] }
      : { ok: true });
    disconnect = connectBackend({ request: request as never, subscribe: () => () => {} });
    const onChange = vi.fn();
    const view = mount(() => HuntDelayModal({ delay, species, starter, onClose: vi.fn(), onSamplesChanged: vi.fn(), onChange }));
    view();
    await vi.advanceTimersByTimeAsync(160);
    button(view(), '划除').props.onClick();
    await vi.advanceTimersByTimeAsync(160);
    expect(request).toHaveBeenCalledWith('hunt.setDelaySampleExcluded', { species, starter, round: 1, excluded: true });
    expect(onChange).not.toHaveBeenCalled();
  },
);

// SPEC-08: 预检的有效估算只影响显示。反复选择物种、切换托管和保存阈值不会创建 Delay 草稿。
it.each([[387, 390, 393, 493, 387], [393, 493, 390, 387, 393]].map((sequence) => ({ sequence })))(
  '界面在 $sequence 间交替显示预检估算，保存不提交策略', async ({ sequence }) => {
    const backend = new SampleBackend();
    const saved = readyHunt(backend);
    let cfg = saved;
    backend.hunt = saved;
    const display: Record<number, number> = { 387: 71, 390: 73, 393: 77, 493: 101 };
    // 夹具刻意让有效估算与配置默认值不同，检查表单实际消费预检响应。
    replayHuntChecks(backend, (config) => [{
      id: 'delay', group: 'target', label: 'Delay 策略', status: 'ok', required: true,
      delay: { ...saved.delay, strategy: 'last', nextEstimate: display[config.target.species] },
    }]);
    disconnect = connectBackend(backend);
    setState(() => ({ seedConfigs: backend.seedConfigs, connected: true, devices: backend.devices }));
    const applySaved = vi.fn((draft: HuntConfig, _saved: HuntConfig) => draft);
    const view = mount(() => HuntConfigView({ cfg, savedConfig: saved, setCfg: (next) => { cfg = next; }, dirty: true, applySaved }));
    const editor = mount(() => {
      const node = nodes(view()).find(({ type }) => typeof type === 'function' && type.name === 'TargetEditor')!;
      return (node.type as (props: Node['props']) => ReactNode)(node.props);
    });
    for (const species of sequence) {
      find(editor(), 'change-species').props.onClick();
      const picker = nodes(editor()).find(({ props }) => props.testId === 'species-search')!;
      picker.props.onChange(species);
      picker.props.onClose();
      if (species !== 493) nodes(find(view(), 'starter-toggle')).find((node) => node.type === 'input')!.props.onChange({ target: { checked: true } });
      nodes(view()).find(({ props }) => props.id === 'hunt-shiny-threshold')!.props.onChange(6.25);
      view();
      await vi.advanceTimersByTimeAsync(160);
      expect(text(find(view(), 'delay-btn'))).toContain(String(display[species]));
      await button(view(), '保存配置').props.onClick();
      const submitted = applySaved.mock.calls.at(-1)![0];
      expect(submitted.target.species).toBe(species);
      expect(submitted.starterAuto).toBe(species !== 493);
      expect(huntDelayUpdates(submitted, saved)).toEqual([]);
      expect(submitted.delay).toEqual(saved.delay);
    }
  },
);

// SPEC-26/27/9C：每次用全新的 Hook 实例模拟返回定点页，保留真实的跨页草稿。
async function reopenHunt() {
  const page = mount(() => HuntPage());
  page();
  await vi.advanceTimersByTimeAsync(160);
  return () => (page() as Node).props as Parameters<typeof HuntConfigView>[0];
}

// SPEC-08/9C：物种和托管开关决定实际执行的配方。切页后两处各改其中一项，不能拼出
// 493 托管、从校正开始托管，或把 387 的托管开关套到另一只御三家上。
it.each(([493, 390, 'correction'] as const).flatMap((change) => [false, true].map((savedMode) => ({ change, savedMode }))))(
  '切页时另一处保存托管=$savedMode，冲突项 $change 随最新配置，独立编辑保留', async ({ change, savedMode }) => {
    const backend = new SampleBackend();
    backend.hunt = { ...readyHunt(backend), target: { ...backend.hunt.target, species: 387 }, starterAuto: false, start: 'capture' };
    disconnect = connectBackend(backend);
    setState(() => ({ connected: true, seedConfigs: backend.seedConfigs }));
    const request = vi.spyOn(backend, 'request');
    const { cfg, setCfg } = (await reopenHunt())();
    const managed = { ...cfg, starterAuto: true };
    const other: HuntConfig = change === 'correction' ? { ...cfg, start: 'correction' }
      : { ...cfg, target: { ...cfg.target, species: change }, start: 'script' };
    const [edited, saved] = savedMode ? [other, managed] : [managed, other];
    const target = { ...edited.target, groups: [...edited.target.groups, ...edited.target.groups] };
    setCfg({ ...edited, target, shinyThresholdSec: 7.5 });
    backend.hunt = { ...saved, range: 54321 };
    const current = await reopenHunt();
    expect(current().cfg).toMatchObject({
      target: change === 'correction' ? target : saved.target,
      starterAuto: saved.starterAuto, start: change === 'correction' ? saved.start : 'script',
      shinyThresholdSec: 7.5, range: 54321,
    });
    const view = mount(() => HuntConfigView(current()));
    view();
    await vi.advanceTimersByTimeAsync(300);
    expect(request).toHaveBeenCalledWith('hunt.preflight', expect.objectContaining({ config: current().cfg }));
    expect(request.mock.calls.some(([cmd]) => cmd === 'hunt.saveConfig')).toBe(false);
    button(view(), '放弃修改').props.onClick();
    expect(current().cfg).toEqual(current().savedConfig);
  },
);

// SPEC-26/27/9C：未保存的阈值、脚本、档案与显式策略须重新预检。
it.each([false, true].flatMap((starter) => [false, true].map((conflict) => ({ starter, conflict }))))(
  '定点草稿在切页后保留未冲突的编辑并按桶合并策略 托管=$starter 冲突=$conflict', async ({ starter, conflict }) => {
    const backend = new SampleBackend();
    const species = starter ? 387 : 493;
    const threshold = starter ? 'starterShinyThresholdSec' : 'shinyThresholdSec';
    backend.hunt = { ...readyHunt(backend), starterAuto: starter, target: { ...backend.hunt.target, species } };
    disconnect = connectBackend(backend);
    setState(() => ({ connected: true, seedConfigs: backend.seedConfigs }));
    const request = vi.spyOn(backend, 'request');
    const page = await reopenHunt();
    const { cfg, setCfg } = page();
    const update = (id: number, base: number) => ({ species: id, starter, delay: { ...cfg.delay, base, nextEstimate: base } });
    const updates = [update(species, 71), update(390, 70)];
    await backend.request('scripts.save', { path: 'reverse.txt', text: 'A 1' });
    setCfg(applyHuntDelayUpdates({ ...cfg, [threshold]: 7.5, scripts: { ...cfg.scripts, reverse: 'reverse.txt' } }, updates));
    expect(request.mock.calls.some(([cmd]) => cmd === 'hunt.saveConfig')).toBe(false);
    // 另一处改了不同脚本和档案副本。只有同一字段及同一物种/模式的策略发生冲突时，以最新保存为准；
    // 档案始终跟随当前存档（SPEC-32）。
    backend.hunt = applyHuntDelayUpdates({ ...cfg, [threshold]: conflict ? 4.8 : cfg[threshold], range: 54321,
      scripts: { ...cfg.scripts, shiny: '达克莱伊.txt' }, profile: { ...cfg.profile!, sid: 111 } },
    [{ ...update(387, 73), starter: !starter }, ...(conflict ? [update(species, 74)] : [])]);
    const restored = await reopenHunt();
    const view = mount(() => HuntConfigView(restored()));
    expect(restored().dirty).toBe(true);
    expect(restored().cfg).toMatchObject({ [threshold]: conflict ? 4.8 : 7.5, range: 54321, profile: { version: 'BD', tid: 12345, sid: 54321 },
      scripts: { shiny: '达克莱伊.txt', reverse: 'reverse.txt' } });
    const expected = applyHuntDelayUpdates(restored().savedConfig, conflict ? updates.slice(1) : updates);
    expect(restored().cfg.delaysBySpecies).toEqual(expected.delaysBySpecies);
    expect(restored().cfg.starterDelaysBySpecies).toEqual(expected.starterDelaysBySpecies);
    view();
    await vi.advanceTimersByTimeAsync(300);
    expect(request).toHaveBeenCalledWith('hunt.preflight', expect.objectContaining({ config: restored().cfg,
      delayUpdates: huntDelayUpdates(expected, restored().savedConfig) }));
    if (conflict) button(view(), '放弃修改').props.onClick();
    else await settle(button(view(), '保存配置').props.onClick());
    expect(restored().dirty).toBe(false);
    const final = await reopenHunt();
    expect(final().dirty).toBe(false);
    expect(final().cfg.scripts.reverse).toBe(conflict ? null : 'reverse.txt');
    expect(final().cfg[threshold]).toBe(conflict ? 4.8 : 7.5);
  },
);

// SPEC-9C：保存期间继续编辑，包括手动改回原值。切页重读到更新的保存后，旧页回执也不得接管新草稿。
it.each([4, 8])('保存 7.5 秒期间改成 %i 秒，回执到达后保留该编辑', async (later) => {
  const backend = new SampleBackend();
  disconnect = connectBackend(backend);
  setState(() => ({ connected: true, seedConfigs: backend.seedConfigs }));
  const page = mount(() => HuntPage());
  page();
  await vi.advanceTimersByTimeAsync(160);
  const form = () => (page() as Node).props as Parameters<typeof HuntConfigView>[0];
  const submitted = { ...form().cfg, shinyThresholdSec: 7.5 };
  form().setCfg(submitted);
  const receipt = form().applySaved;
  form().setCfg({ ...submitted, shinyThresholdSec: later });
  receipt(submitted, submitted);
  expect(form().savedConfig.shinyThresholdSec).toBe(7.5);
  expect(form().cfg.shinyThresholdSec).toBe(later);
  expect(form().dirty).toBe(true);
  backend.hunt = { ...submitted, shinyThresholdSec: 4.8 };
  const reopened = mount(() => HuntPage());
  reopened();
  await vi.advanceTimersByTimeAsync(160);
  const current = () => (reopened() as Node).props as Parameters<typeof HuntConfigView>[0];
  current().setCfg({ ...current().cfg, range: 3333 });
  receipt(submitted, submitted);
  expect(current().cfg).toMatchObject({ range: 3333, shinyThresholdSec: 4.8 });
  expect(current().savedConfig.shinyThresholdSec).toBe(4.8);
});

// SPEC-9C: 点击启动与单独保存是两条不同事务，启动失败不能先写盘或把编辑中草稿标记为已保存。
it.each([387, 390, 393, 493].flatMap((species) => [false, true].flatMap((accept) => [false, true].map((editDelay) => ({ species, accept, editDelay })))))(
  '启动仅一次提交 $species，接受=$accept，修改策略=$editDelay', async ({ species, accept, editDelay }) => {
    const initial = readyHunt(new SampleBackend());
    const starter = species !== 493;
    const baseline = { ...initial, starterAuto: starter, target: { ...initial.target, species }, shinyThresholdSec: 4 };
    let persisted = structuredClone(baseline);
    const updates = editDelay ? [{ species, starter, delay: { ...initial.delay, base: 72, nextEstimate: 72 } }] : [];
    // 让回执含服务端新值，区分提交的草稿与真正落盘的配置。
    const accepted = applyHuntDelayUpdates({ ...baseline, shinyThresholdSec: 7.5, range: 12345 }, updates);
    const request = vi.fn(async (command: string, payload: Record<string, any>) => {
      if (command === 'hunt.getConfig') return structuredClone(persisted);
      if (command === 'saves.get') return structuredClone(DEFAULT_SAVES);
      if (command === 'hunt.preflight') return { items: [], configRevision: payload.configRevision, requestId: payload.requestId };
      if (command === 'hunt.saveConfig') { persisted = structuredClone(payload.config); return persisted; }
      if (command === 'hunt.start') {
        if (!accept) throw new Error('启动时设备被占用');
        persisted = structuredClone(accepted);
        return { runId: 'accepted', config: persisted };
      }
      return [];
    });
    disconnect = connectBackend({ request: request as never, subscribe: () => () => {} });
    setState(() => ({ connected: true, seedConfigs: new SampleBackend().seedConfigs }));
    const page = mount(() => HuntPage());
    page();
    await vi.advanceTimersByTimeAsync(160);
    const draft = applyHuntDelayUpdates({ ...(page() as Node).props.cfg, shinyThresholdSec: 7.5 }, updates);
    (page() as Node).props.setCfg(draft);
    const view = mount(() => HuntConfigView((page() as Node).props as Parameters<typeof HuntConfigView>[0]));
    view();
    await vi.advanceTimersByTimeAsync(160);
    const start = find(view(), 'start');
    expect(start.props.disabled).toBe(false);
    request.mockClear();
    await start.props.onClick();
    expect(persisted).toEqual(accept ? accepted : baseline);
    expect(request.mock.calls).toEqual([['hunt.start', { config: draft, delayUpdates: updates }]]);
    const state = (page() as Node).props;
    expect(state.savedConfig).toMatchObject(accept ? accepted : baseline);
    expect(state.cfg).toMatchObject(accept ? accepted : draft);
    expect(state.dirty).toBe(!accept);
    if (!accept) {
      request.mockClear();
      await button(view(), '保存配置').props.onClick();
      expect(request.mock.calls).toEqual([['hunt.saveConfig', { config: draft, delayUpdates: updates }]]);
      expect((page() as Node).props.dirty).toBe(false);
    }
  },
);

// SPEC-21/9C：旧档含空白的有效名称仍应选中，打开确认不能把旧译名或编号改写成不限。
it('定点条件编辑显示实际生效的旧名称，未编辑时保留原值', () => {
  for (const byId of [false, true]) {
    const value = { natures: [' 胆小 '], ...(byId ? { characteristicIds: [15], characteristics: ['无效旧名称'] } : { characteristics: [' 喜欢跑步 '] }) };
    const onChange = vi.fn();
    const tree = mount(() => FilterModal({ species: 491, index: 0, isNew: false, value, onChange, onClose: vi.fn() }))();
    const selected = (id: string) => nodes(tree).find((node) => node.props.testId === id)!.props.value;
    expect.soft(selected('nature-multi')).toEqual(['胆小']);
    expect.soft(selected('char-multi')).toEqual(['15']);
    find((tree as Node).props.footer, 'group-ok').props.onClick();
    expect(onChange).toHaveBeenCalledWith(value);
  }
});

// 条件组编辑：每项条件是一个开关，未启用时不显示选项；关闭后该项回到不限。
const filterKey = (tree: ReactNode, k: string) => nodes(tree).find((node) => node.props['data-filter'] === k)!;
const filterSection = (tree: ReactNode, k: string) => nodes(tree).find((node) => node.props['data-sec'] === k);
const inside = (node: Node | undefined, type: unknown) => node && nodes(node.props.children).find((child) => child.type === type);
it('条件项打开后显示选项，关闭后确认结果里没有这一项', () => {
  const onChange = vi.fn();
  const render = mount(() => FilterModal({ species: 393, index: 0, isNew: true, value: { shiny: 'either', natures: ['胆小'] }, onChange, onClose: vi.fn() }));
  let tree = render();
  expect(filterKey(tree, 'shiny').props['aria-pressed']).toBe(true);
  expect(filterKey(tree, 'gender').props['aria-pressed']).toBe(false);
  expect(filterSection(tree, 'gender')).toBeUndefined();
  filterKey(tree, 'gender').props.onClick();
  tree = render();
  // 波加曼雄雌都有，没有无性别。
  expect(inside(filterSection(tree, 'gender'), Seg)!.props.options.map((o: { v: string }) => o.v)).toEqual(['male', 'female']);
  filterKey(tree, 'shiny').props.onClick();
  tree = render();
  expect(filterSection(tree, 'shiny')).toBeUndefined();
  find((tree as Node).props.footer, 'group-ok').props.onClick();
  expect(onChange).toHaveBeenCalledWith({ natures: ['胆小'], gender: 'male' });
});

it.each([
  [493, 'gender'], [380, 'gender'], [144, 'ability'], [151, 'ability'], [151, 'shiny'],
] as const)('#%i 的%s只有一种可能，开关置灰并说明原因', (species, k) => {
  const tree = mount(() => FilterModal({ species, index: 0, isNew: true, value: {}, onChange: vi.fn(), onClose: vi.fn() }))();
  expect(filterKey(tree, k).props.disabled).toBe(true);
  expect(filterKey(tree, k).props.title).toBe(fixedReason(species, k));
});

it('换精灵后留下的不可能取值仍然显示并标出，可以取消', () => {
  // 达克莱伊保底 3V，只剩 6 种个性；旧条件里的 15（喜欢比谁跑得快）不可能出现。梦幻锁闪，星闪不会满足。
  const tree = mount(() => FilterModal({ species: 491, index: 0, isNew: false, value: { characteristicIds: [15] }, onChange: vi.fn(), onClose: vi.fn() }))();
  const multi = inside(filterSection(tree, 'characteristics'), SearchMulti)!;
  expect(multi.props.searchable).toBe(false);
  expect(multi.props.options.map((o: { value: string }) => o.value)).toEqual(['1', '6', '11', '21', '26', '15', '16']);
  expect(multi.props.options.filter((o: { warn?: string }) => o.warn).map((o: { value: string }) => o.value)).toEqual(['15']);
  expect(filterKey(tree, 'characteristics').props.className).toContain('bad');
  const mew = mount(() => FilterModal({ species: 151, index: 0, isNew: false, value: { shiny: 'star' }, onChange: vi.fn(), onClose: vi.fn() }))();
  expect(filterKey(mew, 'shiny').props.disabled).toBe(false);
  const seg = inside(filterSection(mew, 'shiny'), Seg)!;
  expect(seg.props.options.map((o: { v: string; attrs?: object }) => [o.v, !!o.attrs])).toEqual([['none', false], ['star', true]]);
});

// 审查反例（b4411bb6）：网关返回空检查项时启动检查区空着、空分组被样式隐藏；补齐与更换按钮的无障碍名称丢了对象。
// 用固定种子生成检查项组合，失败时按 seed/case 重放；第 0 例固定为空列表。
const CHECK_CASES = [5, 17, 20261218].flatMap((seed) => {
  let x = seed;
  const r = () => (x = (Math.imul(x, 1664525) + 1013904223) >>> 0) / 2 ** 32;
  const labels = ['撞闪脚本', 'Seed 配置', '画面', '伊机控', '测种脚本'];
  return Array.from({ length: 8 }, (_, i) => ({
    seed, i,
    checks: Array.from({ length: i === 0 ? 0 : Math.floor(r() * 5) }, (_, k): PreflightItem => {
      const status = (['ok', 'missing', 'warn'] as const)[Math.floor(r() * 3)];
      return { id: `c${k}`, label: labels[k], group: 'device', required: r() < 0.7, status, why: `原因 ${k}`,
        ...(status === 'missing' ? { fix: { kind: 'editSeedConfig' as const, configId: 'cfg' } } : {}) };
    }),
  }));
});
it.each(CHECK_CASES)('启动检查区始终有行，按钮名称含可见文字与对象 seed=$seed case=$i', async ({ checks }) => {
  const backend = new SampleBackend();
  replayHuntChecks(backend, () => checks);
  disconnect = connectBackend(backend);
  setState(() => ({ connected: true, seedConfigs: backend.seedConfigs }));
  const cfg = readyHunt(backend);
  const view = mount(() => HuntConfigView({ cfg, savedConfig: cfg, dirty: false, setCfg: vi.fn(), applySaved: vi.fn() }));
  view();
  await vi.advanceTimersByTimeAsync(300);
  const tree = view();
  const rows = nodes(find(tree, 'preflight')).filter((node) => node.props.className === 'check');
  const shown = checks.filter((item) => item.required || item.status !== 'ok');
  expect(rows.length).toBe(Math.max(1, shown.length));
  if (!shown.length) expect(text(rows[0]).length).toBeGreaterThan(0);
  const editorNode = nodes(tree).find((node) => typeof node.type === 'function' && node.type.name === 'TargetEditor')!;
  const editor = mount(() => (editorNode.type as (p: Node['props']) => ReactNode)(editorNode.props));
  expect(find(editor(), 'change-species').props['aria-label']).toBe('更换精灵');
  const miss = missingRequired(checks);
  const fix = find(tree, 'blocker-fix');
  if (miss.length === 1) {
    expect(fix.props['aria-label']).toBe(`去补齐：${miss[0].label}`);
    expect(fix.props['aria-label']).toContain(text(fix.props.children));
  } else expect(fix).toBeUndefined();
});

// SPEC-08/9C：托管不能从校正开始，但配置里已经留着这个起点时仍要列出，玩家才看得到当前选择并改掉。
// 原反例：御三家开启托管、起点为「从校正开始」时，起点按钮组没有任何选中项。
it('起点按钮组总包含当前起点，托管时只在已选中时列出「从校正开始」', () => {
  for (const sp of SPECIES) for (const starterAuto of [false, true]) for (const start of ['script', 'capture', 'correction'] as const) {
    const cfg = readyHunt(new SampleBackend());
    Object.assign(cfg, { target: { ...cfg.target, species: sp.id }, starterAuto, start });
    const view = mount(() => HuntConfigView({ cfg, savedConfig: cfg, setCfg: vi.fn(), dirty: false, applySaved: vi.fn() }));
    const seg = nodes(view()).find((node) => node.type === Seg && node.props.label === '起点')!;
    const values = seg.props.options.map((option: { v: string }) => option.v);
    const managed = starterAuto && isStarter(sp.id);
    expect(seg.props.value, `#${sp.id} ${starterAuto} ${start}`).toBe(start);
    expect(values, `#${sp.id} ${starterAuto} ${start}`).toEqual(['script', 'capture', ...(!managed || start === 'correction' ? ['correction'] : [])]);
  }
});

// 启动检查浮层无论悬停展开还是点击固定，Esc 都能收起。原反例：只靠悬停展开时按 Esc 没有反应。
it.each([{ ways: ['hover'] }, { ways: ['pin'] }, { ways: ['hover', 'pin'] }])('启动检查浮层经 $ways 展开后按 Esc 收起', ({ ways }) => {
  const doc = new EventTarget();
  vi.stubGlobal('document', doc);
  const cfg = readyHunt(new SampleBackend());
  const view = mount(() => HuntConfigView({ cfg, savedConfig: cfg, setCfg: vi.fn(), dirty: false, applySaved: vi.fn() }));
  const check = () => find(view(), 'launch-check').props;
  if (ways.includes('hover')) nodes(view()).find((node) => node.props.onPointerEnter && String(node.props.className).startsWith('ab-check'))!.props.onPointerEnter();
  if (ways.includes('pin')) check().onClick();
  expect(check()['aria-expanded']).toBe(true);
  doc.dispatchEvent(Object.assign(new Event('keydown'), { key: 'Escape' }));
  expect(check()['aria-expanded']).toBe(false);
  expect(check()['aria-pressed']).toBe(false);
});

// 原反例：切换存档的提交还没返回就关掉编辑框，提交失败后界面没有任何提示，玩家以为已经切换。
it.each([true, false])('存档提交失败时无论编辑框是否已关闭（%s）都能看到原因，当前存档不变', async (closed) => {
  const backend = new SampleBackend();
  const request = backend.request.bind(backend);
  let fail!: (error: Error) => void;
  vi.spyOn(backend, 'request').mockImplementation(async (command, payload) =>
    command === 'saves.save' ? new Promise<never>((_, reject) => { fail = reject; }) : request(command, payload));
  disconnect = connectBackend(backend);
  const two = { active: '1', saves: [...DEFAULT_SAVES.saves, { id: '2', name: '珍珠存档', version: 'SP' as const, tid: 1, sid: 2 }] };
  setState((s) => ({ connected: true, saves: two, ui: { ...s.ui, modal: 'saves' } }));
  const view = mount(() => SavesModal());
  nodes(view()).find((node) => node.props.className === 'save-pick' && !node.props['aria-pressed'])!.props.onClick();
  if (closed) setState((s) => ({ ui: { ...s.ui, modal: null } }));
  fail(new Error('磁盘已满'));
  await vi.advanceTimersByTimeAsync(0);
  expect(getState().saves?.active).toBe('1');
  expect(getState().toasts.some((item) => item.text.includes('磁盘已满'))).toBe(closed);
  if (!closed) expect(text(view())).toContain('磁盘已满');
});

// 原反例：切换存档的提交还没返回时关掉编辑框再打开，新编辑框可以立刻再提交一次整表，后返回的一次覆盖前一次。
it.each([0, 1, 2])('存档提交进行中关闭再打开编辑框，第 %i 个存档的操作都不可用，直到提交结束', async (index) => {
  const backend = new SampleBackend();
  const request = backend.request.bind(backend);
  let done!: (value: unknown) => void;
  const save = vi.fn((payload: unknown) => new Promise((resolve) => { done = () => resolve(request('saves.save', payload as never)); }));
  vi.spyOn(backend, 'request').mockImplementation(async (command, payload) => (command === 'saves.save' ? save(payload) : request(command, payload)) as never);
  disconnect = connectBackend(backend);
  const three = { active: '0', saves: [0, 1, 2].map((i) => ({ id: String(i), name: `存档 ${i}`, version: 'BD' as const, tid: i, sid: i })) };
  await request('saves.save', { saves: three });
  setState((s) => ({ connected: true, saves: three, ui: { ...s.ui, modal: 'saves' } }));
  const first = mount(() => SavesModal());
  nodes(first()).find((node) => node.props.className === 'save-pick' && !node.props['aria-pressed'])!.props.onClick();
  first.unmount();
  const reopened = mount(() => SavesModal());
  const row = nodes(reopened()).filter((node) => node.props['data-save'] !== undefined)[index];
  for (const control of nodes(row.props.children).filter((node) => node.type === 'button')) expect(control.props.disabled, `${index} ${text(control)}`).toBe(true);
  expect(find((reopened() as Node).props.footer, 'save-add').props.disabled).toBe(true);
  done(undefined);
  await vi.advanceTimersByTimeAsync(0);
  expect(save).toHaveBeenCalledTimes(1);
  expect(getState().saves?.active).toBe('1');
  expect(nodes(reopened()).find((node) => node.props.className === 'save-pick' && !node.props['aria-pressed'])!.props.disabled).toBe(false);
});
