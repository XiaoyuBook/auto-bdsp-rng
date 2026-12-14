import { Children, isValidElement, type ReactElement, type ReactNode } from 'react';
import { afterEach, expect, it, vi } from 'vitest';
import type { TidConfig } from '../contract/types';
import type { AppState } from '../store';
import { TidPage } from './Tid';

// SPEC-22：沿用页面回归的轻量 Hook 替身，点击真实按钮并核对 IPC 次序和草稿状态。
type Slot = { value: unknown; deps?: readonly unknown[]; cleanup?: void | (() => void) };
const hooks = vi.hoisted(() => ({ index: 0, slots: [] as Slot[], effects: [] as Array<() => void> }));
const request = vi.hoisted(() => vi.fn());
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
  return { ...store, useStore: (select: (s: AppState) => unknown) => select(state), api: () => ({ request }), toast: vi.fn() };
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

afterEach(() => { vi.useRealTimers(); vi.unstubAllGlobals(); });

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
  const button = (id: string) => {
    const { type, props } = page();
    const tree = render(viewSlots, () => (type as (p: Element['props']) => ReactNode)(props));
    return nodes(tree).find((n) => n.props['data-testid'] === id)!.props;
  };
  page();
  await vi.advanceTimersByTimeAsync(0);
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
