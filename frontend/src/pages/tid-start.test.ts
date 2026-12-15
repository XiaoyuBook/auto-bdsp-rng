import { Children, isValidElement, type ReactElement, type ReactNode } from 'react';
import { afterEach, expect, it, vi } from 'vitest';
import type { Commands, PreflightItem, TidConfig } from '../contract/types';
import { clearFix, getState, type AppState, type TaskView } from '../store';
import preflight from '../../../crates/core_scenarios/tests/fixtures/sample-preflight.json';
import { Countdown } from '../ui/run';
import { TidPage } from './Tid';

// SPEC-22：沿用页面回归的轻量 Hook 替身，点击真实按钮并核对 IPC 次序和草稿状态。
type Slot = { value: unknown; deps?: readonly unknown[]; cleanup?: void | (() => void) };
const hooks = vi.hoisted(() => ({ index: 0, slots: [] as Slot[], effects: [] as Array<() => void> }));
const request = vi.hoisted(() => vi.fn());
const running = vi.hoisted(() => ({ task: null as AppState['task'] }));
vi.mock('react', async (load) => ({
  ...await load<typeof import('react')>(),
  useState: (initial: unknown) => {
    const slot = hooks.slots[hooks.index++] ??= { value: typeof initial === 'function' ? initial() : initial };
    return [slot.value, (next: unknown) => { slot.value = typeof next === 'function' ? next(slot.value) : next; }];
  },
  useRef: (current: unknown) => (hooks.slots[hooks.index++] ??= { value: { current } }).value,
  useEffect: (effect: () => void | (() => void), deps?: readonly unknown[]) => {
    const slot = hooks.slots[hooks.index++] ??= { value: null };
    if (deps && deps.length === slot.deps?.length && deps.every((v, i) => Object.is(v, slot.deps?.[i]))) return;
    slot.deps = deps;
    hooks.effects.push(() => { slot.cleanup?.(); slot.cleanup = effect(); });
  },
}));
vi.mock('../store', async (load) => {
  const store = await load<typeof import('../store')>();
  const state = { ...store.getState(), connected: true };
  return { ...store, useStore: (select: (s: AppState) => unknown) => select({ ...state, task: running.task }), api: () => ({ request }), toast: vi.fn() };
});

type Element = ReactElement<Record<string, any>>;
function render(slots: Slot[], component: () => ReactNode) {
  Object.assign(hooks, { index: 0, slots, effects: [] });
  const tree = component() as Element;
  hooks.effects.forEach((effect) => effect());
  return tree;
}
function nodes(tree: ReactNode): Element[] {
  return Children.toArray(tree).flatMap((n) => isValidElement<Record<string, any>>(n) ? [n, ...nodes(n.props.children)] : []);
}

afterEach(() => { running.task = null; request.mockReset(); vi.useRealTimers(); vi.unstubAllGlobals(); });

it('SPEC-22 启动只提交一次，拒绝时保留未保存草稿，主动保存和成功启动各自确认', async () => {
  vi.useFakeTimers();
  vi.stubGlobal('window', { setTimeout });
  const original: TidConfig = { targets: [123456], seedConfigId: 'id.json', range: 13, delay: 2,
    start: 'capture', loop: { kind: 'once' }, scripts: { naming: 'naming.ecs' } };
  let persisted = original;
  let accept = false;
  request.mockImplementation(async (command, payload) => {
    if (command === 'tid.getConfig') return persisted;
    if (command === 'tid.preflight') return [];
    if (command === 'tid.start' && !accept) throw new Error('模拟键盘接管失败');
    persisted = payload.config;
    if (command === 'tid.start') return { runId: 'accepted' };
  });
  const pageSlots: Slot[] = [], viewSlots: Slot[] = [];
  const page = () => render(pageSlots, TidPage);
  const view = () => {
    const { type, props } = page();
    return nodes(render(viewSlots, () => (type as (p: Element['props']) => ReactNode)(props)));
  };
  const button = (id: string) => view().find((n) => n.props['data-testid'] === id)!.props;
  page();
  await vi.advanceTimersByTimeAsync(0);
  // SPEC-22：真实空池回执应显示原因并提供两处补齐入口，补入目标后再按新修订提交。
  const empty = { ...original, targets: [] };
  page().props.setCfg(empty);
  request.mockImplementationOnce(async (_, payload) => ({
    requestId: payload.requestId, configRevision: payload.configRevision, items: [preflight.targets],
  }));
  view();
  await vi.advanceTimersByTimeAsync(150);
  expect(request).toHaveBeenCalledWith('tid.preflight', expect.objectContaining({ config: empty }));
  expect(button('tid-start').disabled).toBe(true);
  expect(view().find((n) => n.props.className === 'issue')?.props.children).toBe(preflight.targets.why);
  const fixes = view().filter((n) => n.type === 'button' && n.props.className.includes('fix'));
  expect(fixes).toHaveLength(2);
  for (const fix of fixes) {
    fix.props.onClick();
    expect(getState().fixRequest?.action).toEqual({ kind: 'addTarget' });
    clearFix();
  }
  expect(persisted).toEqual(original);
  for (const targets of [[456789], [456789, 123456]]) {
    const draft = { ...original, targets };
    page().props.setCfg(draft);
    button('tid-start');
    await vi.advanceTimersByTimeAsync(150);
    const start = button('tid-start');
    expect(start.disabled).toBe(false);
    request.mockClear();
    await start.onClick();
    expect(request.mock.calls).toEqual([['tid.start', { config: draft }]]);
    expect(persisted).toEqual(accept ? draft : original);
    expect(page().props.dirty).toBe(!accept);
    expect(page().props.cfg).toEqual(draft);
    if (!accept) {
      request.mockClear();
      button('tid-save').onClick();
      await vi.advanceTimersByTimeAsync(0);
      expect(request.mock.calls).toEqual([['tid.saveConfig', { config: draft }]]);
      expect(page().props.dirty).toBe(false);
      accept = true;
    }
  }
});

// SPEC-22：Seed 1111111122222222 / 3333333344444444，目标池 [905180]、Delay 8190。
// 搜索到 2,000,000 时首次命中 Adv 8193，行表只保留 Adv 0–8191 和锁定行，锁定行偏移为 8192。
const hit = { adv: 8193, display: 905180, tid: 64988, sid: 3797, tsv: 3888, elapsedMs: null };
function tidTask(runId: string, round: number, lockedAdv = hit.adv): TaskView {
  return { runId, round, kind: 'tid', status: 'running', phase: 'waitTrigger', phaseLabel: '等待取名帧',
    startPoint: 'capture', loop: { kind: 'once' }, startedAt: 1, phaseSince: 1, timeline: [], history: [], tidMatches: [lockedAdv],
    summary: { runId, round, kind: 'tid', startedAt: 1, outcome: 'running', lockedAdv, seed0: '1111111122222222', seed1: '3333333344444444',
      frozen: { delay: Math.min(8190, lockedAdv), species: 0, strategy: 'fixed', scriptWaitFrames: 0 }, candidateCount: 1, warnings: [], researchCount: 0 } };
}
function targetCard(rows: (query: Commands['tid.rows']['req']) => Promise<Commands['tid.rows']['res']>) {
  request.mockImplementation(async (command, payload) => command === 'tid.rows' ? rows(payload) : undefined);
  const { type, props } = render([], TidPage);
  const slots: Slot[] = [];
  return () => nodes(render(slots, () => (type as (p: Element['props']) => ReactNode)(props)))
    .find((node) => node.props['data-testid'] === 'tid-target')?.props.children;
}

// SPEC-14：运行页可能已等了整段捕获时间。首份进度立即按采样时刻展示，归零后不能改写原预计到达时间。
it('等待页迟激活时立即显示剩余时间，跨日仍保留取名预计到达时刻', () => {
  const at = new Date(2026, 0, 1, 23, 59, 58, 800).getTime();
  vi.useFakeTimers({ now: at - 60_000 });
  request.mockResolvedValue({ total: 0, rows: [] });
  const task = running.task = tidTask('eta', 1);
  const { type, props } = render([], TidPage);
  const slots: Slot[] = [], clock: Slot[] = [];
  const card = () => nodes(render(slots, () => (type as (p: Element['props']) => ReactNode)(props)));
  const countdown = () => render(clock, () => Countdown({ task, label: '取名' })).props.children[1];
  const arrival = () => {
    const metric = card().find(n => n.type === 'div' && n.props.children?.[0]?.props?.children === '预计到达')!;
    const [time, date] = metric.props.children[1].props.children;
    return `${date.props.children} ${time}`;
  };
  card();
  countdown();
  vi.advanceTimersByTime(60_400);
  task.progress = { runId: 'eta', round: 1, at, receivedAt: Date.now(), waitStartAdv: 2, baseAdv: 0, currentAdv: 2,
    triggerAdv: 3, targetAdv: hit.adv, etaMs: 900 };
  expect.soft(countdown()).toBe('00:00.5');
  expect.soft(arrival()).toBe('2026.01.01 23:59:59');
  vi.advanceTimersByTime(2_000);
  expect(countdown()).toBe('00:00.0');
  expect(arrival()).toBe('2026.01.01 23:59:59');
});

it('SPEC-22 范围 200 万的稀疏运行表按锁定 Adv 找实际偏移，运行卡显示该号码', async () => {
  running.task = tidTask('sparse', 1);
  const target = targetCard(async ({ targetAdv, offset, limit }) => ({ total: 8193,
    rows: offset === 8192 && limit ? [hit] : [], foundIndex: targetAdv === 8193 ? 8192 : undefined }));
  target();
  await vi.waitFor(() => expect(target()).toBe('905180'));
  expect(request).toHaveBeenCalledWith('tid.rows', expect.objectContaining({ runId: 'sparse', round: 1, targetAdv: 8193, onlyTargets: false }));
  expect(request).toHaveBeenCalledWith('tid.rows', expect.objectContaining({ runId: 'sparse', round: 1, offset: 8192, limit: 1, onlyTargets: false }));
});

it.each([0, 8191, 8192, 1_999_999])('SPEC-22 密集表 Adv %i 直接读取并核对目标，无须全表定位', async (adv) => {
  running.task = tidTask('dense', 1, adv);
  const target = targetCard(async ({ offset }) => ({ total: adv + 1, rows: [{ ...hit, adv: offset, display: 7 }] }));
  target();
  await vi.waitFor(() => expect(target()).toBe('000007'));
  expect(request.mock.calls.filter(([command]) => command === 'tid.rows')).toEqual([
    ['tid.rows', { runId: 'dense', round: 1, offset: adv, limit: 1, onlyTargets: false }],
  ]);
});

it.each(['零偏移', '缺失', '错行', '失败'])('SPEC-22 目标定位返回%s时只接受锁定 Adv 对应的行', async (result) => {
  running.task = tidTask('fallback', 1);
  const target = targetCard(async ({ targetAdv, offset }) => {
    if (targetAdv !== undefined) {
      if (result === '失败') throw new Error('定位失败');
      return { total: 1, rows: [], foundIndex: result === '缺失' ? undefined : 0 };
    }
    return { total: 1, rows: offset === 0 ? [{ ...hit, adv: result === '错行' ? hit.adv - 1 : hit.adv }] : [] };
  });
  target();
  await new Promise((resolve) => setTimeout(resolve, 0));
  expect(target()).toBe(result === '零偏移' ? '905180' : undefined);
});

it.each(['任务', '轮次', '锁定帧'])('SPEC-22 切换%s首帧隐藏旧号码，忽略上一次定位的迟到回执', async (change) => {
  let finish!: (result: Commands['tid.rows']['res']) => void;
  running.task = tidTask('old', 1);
  const target = targetCard(async ({ runId, round, targetAdv, offset }) => {
    if (targetAdv !== undefined) return new Promise((resolve) => { finish = resolve; });
    if (runId === 'old' && round === 1) return { total: 8194, rows: [hit] };
    // 第二个任务的直读偏移上恰好有别的行。只接受 Adv 一致的行，定位回执不能跨轮触发补读。
    if (runId !== 'last') return { total: 8194, rows: [{ ...hit, adv: offset + 1 }] };
    return { total: 8194, rows: [{ ...hit, display: 123 }] };
  });
  target();
  await vi.waitFor(() => expect(target()).toBe('905180'));
  running.task = change === '任务' ? tidTask('new', 1) : change === '轮次' ? tidTask('old', 2) : tidTask('old', 1, 8194);
  expect(target()).toBeUndefined();
  await vi.waitFor(() => expect(finish).toBeTypeOf('function'));
  running.task = tidTask('last', 1);
  target();
  await vi.waitFor(() => expect(target()).toBe('000123'));
  const before = request.mock.calls.length;
  finish({ total: 8194, rows: [], foundIndex: 8192 });
  await new Promise((resolve) => setTimeout(resolve, 0));
  expect(request).toHaveBeenCalledTimes(before);
  expect(target()).toBe('000123');
});

it.each(['宽度', '高度'].flatMap((axis) => [true, false].map((scriptMissing) => ({ axis, scriptMissing }))))(
  'SPEC-15 启动条件直接显示模板$axis超出 1 像素的原因，脚本同时缺失 $scriptMissing', async ({ axis, scriptMissing }) => {
    vi.useFakeTimers();
    vi.stubGlobal('window', { setTimeout });
    const why = `眼睛模板${axis} 16 像素大于识别区域${axis} 15 像素`;
    const items: PreflightItem[] = [
      { id: 'seedConfig', label: 'TID Seed 配置', group: 'seed', required: true, status: 'missing', why },
      { id: 'video', label: '视频源', group: 'device', required: true, status: 'ok', why: '视频未就绪或已经换代' },
    ];
    if (scriptMissing) items.push({ id: 'tidNaming', label: '取名脚本', group: 'script', required: true, status: 'missing',
      why: '必须选择取名脚本', detail: '脚本第一行无效' });
    const config: TidConfig = { targets: [1], seedConfigId: 'id.json', range: 0, delay: 0,
      start: 'capture', loop: { kind: 'once' }, scripts: { naming: 'naming.ecs' } };
    request.mockImplementation(async (command, payload) => command === 'tid.getConfig' ? config
      : { requestId: payload.requestId, configRevision: payload.configRevision, items });
    const pageSlots: Slot[] = [], viewSlots: Slot[] = [];
    const page = () => render(pageSlots, TidPage);
    page();
    await vi.advanceTimersByTimeAsync(0);
    const { type, props } = page();
    const view = () => render(viewSlots, () => (type as (p: Element['props']) => ReactNode)(props));
    view();
    await vi.advanceTimersByTimeAsync(150);
    const tree = nodes(view());
    const details = tree.filter((node) => node.props.className === 'check')
      .map((row) => nodes(row).find((node) => node.type === 'small')!.props);
    expect(details[0]).toMatchObject({ children: why, title: why, className: 'issue' });
    expect(details[1].children).toBeUndefined();
    if (scriptMissing) expect(details[2]).toMatchObject({ children: '脚本第一行无效', title: '脚本第一行无效', className: 'issue' });
    expect(tree.find((node) => node.props['data-testid'] === 'tid-start')?.props.disabled).toBe(true);
  },
);
