import { Children, isValidElement, type ReactNode } from 'react';
import { afterEach, expect, it, vi } from 'vitest';
import { connectBackend, getState, openVirtualPad, setState } from '../store';
import { VirtualPad } from '../ui/Shell';
import { JoyConPad } from '../ui/JoyConPad';

const hooks = vi.hoisted(() => ({
  ref: 0,
  refs: [] as Array<{ current: unknown }>,
  effects: [] as Array<() => void | (() => void)>,
  mounting: true,
  tauri: false,
}));
vi.mock('react', async (load) => ({
  ...await load<typeof import('react')>(),
  useRef: (current: unknown) => hooks.refs[hooks.ref++] ?? (hooks.refs[hooks.ref - 1] = { current }),
  useEffect: (effect: () => void | (() => void)) => { if (hooks.mounting) hooks.effects.push(effect); },
  useState: (initial: unknown) => [typeof initial === 'function' ? (initial as () => unknown)() : initial, () => {}],
  useCallback: (callback: () => unknown) => callback,
  useId: () => ':joycon:',
  useSyncExternalStore: (_subscribe: unknown, snapshot: () => unknown) => snapshot(),
}));
vi.mock('../desktop/backend', () => ({ isDesktop: true, get isTauri() { return hooks.tauri; } }));

function findNode(node: ReactNode, predicate: (props: Record<string, unknown>) => boolean): Record<string, unknown> | undefined {
  if (!isValidElement<Record<string, unknown>>(node)) return;
  if (predicate(node.props)) return node.props;
  return Children.toArray(node.props.children as ReactNode)
    .map((child) => findNode(child, predicate)).find(Boolean);
}

afterEach(() => { hooks.tauri = false; vi.unstubAllGlobals(); });

function mountPad() {
  hooks.ref = 0;
  hooks.refs.length = 0;
  hooks.effects.length = 0;
  hooks.mounting = true;
  const windowTarget = Object.assign(new EventTarget(), { innerWidth: 1200, innerHeight: 800 });
  const documentTarget = Object.assign(new EventTarget(), { activeElement: null as HTMLElement | null, hidden: false, hasFocus: () => true });
  vi.stubGlobal('window', windowTarget);
  vi.stubGlobal('document', documentTarget);
  vi.stubGlobal('Element', class {});
  vi.stubGlobal('HTMLElement', class { matches() { return true; } });
  const request = vi.fn(async (_cmd: string, _payload: unknown) => ({ enabled: true, available: true }) as never);
  const original = getState();
  const off = connectBackend({ request, subscribe: () => () => {} });
  setState((s) => ({
    connected: false,
    keymap: { k: 'B', h: 'HOME' },
    controllerKeyboard: { enabled: true, available: true },
    devices: { ...s.devices, easycon: { status: 'connected' } },
    ui: { ...s.ui, pad: false },
  }));
  expect(VirtualPad()).toBeNull();
  const cleanups = hooks.effects.map((effect) => effect());
  hooks.ref = 0;
  hooks.mounting = false;
  openVirtualPad();
  expect(VirtualPad()).toBeNull();
  function key(type: 'keydown' | 'keyup', letter: string, repeat = false) {
    documentTarget.dispatchEvent(Object.assign(new Event(type, { cancelable: true }), {
      key: letter, code: `Key${letter.toUpperCase()}`, repeat,
    }));
  }
  function dispose() {
    for (const cleanup of cleanups) cleanup?.();
    off();
    setState(() => original);
  }
  return { request, key, windowTarget, documentTarget, dispose };
}

it.each(['blur', 'visibilitychange'])('桌面版主窗在 %s 时释放按住的键盘按键并由独立浮窗展示手柄', async (event) => {
  const { request, key, windowTarget, documentTarget, dispose } = mountPad();
  try {
    expect(request).toHaveBeenCalledWith('controller.openGamepad', {});
    key('keydown', 'k');
    await vi.waitFor(() => expect(request).toHaveBeenCalledWith('controller.key', { key: 'B', pressed: true }));
    documentTarget.hidden = true;
    (event === 'blur' ? windowTarget : documentTarget).dispatchEvent(new Event(event));
    await vi.waitFor(() => expect(request).toHaveBeenCalledWith('controller.key', { key: 'B', pressed: false }));
  } finally { dispose(); }
});

it('快速双按 HOME 发出两组按下和松开，长按产生的自动重复不额外触发', async () => {
  const { request, key, dispose } = mountPad();
  try {
    key('keydown', 'h');
    key('keydown', 'h', true);
    key('keyup', 'h');
    key('keydown', 'h');
    key('keyup', 'h');
    await vi.waitFor(() => expect(request.mock.calls.filter(([cmd]) => cmd === 'controller.key')).toEqual(
      [true, false, true, false].map(pressed => ['controller.key', { key: 'HOME', pressed }]),
    ));
  } finally { dispose(); }
});

it('Tauri 主窗同步编辑与组合态，DOM 键盘不会重复向游戏发包', async () => {
  hooks.tauri = true;
  const { request, key, documentTarget, dispose } = mountPad();
  try {
    await vi.waitFor(() => expect(request).toHaveBeenCalledWith('controller.setTypingInInput', { typing: false }));
    request.mockClear();
    documentTarget.activeElement = new HTMLElement();
    documentTarget.dispatchEvent(new Event('focusin'));
    await vi.waitFor(() => expect(request).toHaveBeenLastCalledWith('controller.setTypingInInput', { typing: true }));
    documentTarget.dispatchEvent(new Event('compositionstart'));
    documentTarget.activeElement = null;
    documentTarget.dispatchEvent(new Event('focusout'));
    documentTarget.dispatchEvent(new Event('compositionend'));
    key('keydown', 'h');
    key('keyup', 'h');
    await vi.waitFor(() => expect(request).toHaveBeenLastCalledWith('controller.setTypingInInput', { typing: false }));
    expect(request.mock.calls.some(([command]) => command === 'controller.key')).toBe(false);
  } finally { dispose(); }
});

it('JoyConPad 正确同步单键、斜向十字键、摇杆偏移与待机状态', () => {
  hooks.ref = 0;
  hooks.refs.length = 0;
  hooks.effects.length = 0;
  hooks.mounting = false;
  const tree = JoyConPad({
    active: false,
    running: true,
    output: {
      buttons: ['A', 'ZL', 'UP_RIGHT'],
      sticks: { LS: { x: 255, y: 0 }, RS: { x: 128, y: 128 } },
    },
  });
  expect(tree.props['data-active']).toBe(false);
  expect(findNode(tree, (p) => p['data-control'] === 'A')?.['data-pressed']).toBe(true);
  expect(findNode(tree, (p) => p['data-control'] === 'B')?.['data-pressed']).toBe(false);
  expect(findNode(tree, (p) => p['data-control'] === 'ZL')?.['data-pressed']).toBe(true);
  expect(findNode(tree, (p) => p['data-control'] === 'UP')?.['data-pressed']).toBe(true);
  expect(findNode(tree, (p) => p['data-control'] === 'RIGHT')?.['data-pressed']).toBe(true);
  expect(findNode(tree, (p) => p['data-stick'] === 'LS')?.['data-moved']).toBe(true);
  expect(findNode(tree, (p) => p['data-stick'] === 'RS')?.['data-moved']).toBe(false);
});
