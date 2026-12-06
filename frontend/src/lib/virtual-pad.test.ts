/// <reference types="vite/client" />
import { Children, isValidElement, type ReactNode } from 'react';
import { afterEach, expect, it, vi } from 'vitest';
import inputProbe from '../../../tauri-shell/src/host/window_input.js?raw';
import keyboardHookSource from '../../../tauri-shell/src/host/keyboard_hook.rs?raw';
import { connectBackend, getState, openVirtualPad, setState, setUi } from '../store';
import { DEFAULT_KEYMAP, resolveSampleSticks, VirtualPad } from '../ui/Shell';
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

async function mountPad() {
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
  const request = vi.fn(async (cmd: string, _payload: unknown) => (cmd === 'controller.openGamepad'
    ? { open: true } : { enabled: true, available: true }) as never);
  const original = getState();
  const off = connectBackend({ request, subscribe: () => () => {} });
  setState((s) => ({
    connected: hooks.tauri,
    keymap: { k: 'B', h: 'HOME' },
    controllerKeyboard: { enabled: true, available: true },
    devices: { ...s.devices, easycon: { status: 'connected' } },
    ui: { ...s.ui, pad: false },
  }));
  expect(VirtualPad()).toBeNull();
  const cleanups = hooks.effects.map((effect) => effect());
  hooks.ref = 0;
  hooks.mounting = false;
  await openVirtualPad();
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
  const { request, key, windowTarget, documentTarget, dispose } = await mountPad();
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
  const { request, key, dispose } = await mountPad();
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

it.each([true, false])('Tauri 模态与 DOM 焦点独立报告，DOM false 先到=%s', async (domFirst) => {
  hooks.tauri = true;
  const { request, key, documentTarget, windowTarget, dispose } = await mountPad();
  try {
    const arrivals: string[] = [];
    const invoke = vi.fn(async (_command: string, data: { payload: { typingInInput: boolean; ime: boolean } }) => {
      if (!data.payload.typingInInput) arrivals.push('DOM');
    });
    Object.assign(windowTarget, { __TAURI_INTERNALS__: { invoke } });
    // 同时执行实际的注入探针与 React 组件副作用。
    new Function(inputProbe)();
    documentTarget.activeElement = new HTMLElement();
    documentTarget.dispatchEvent(new Event('focusin'));
    await vi.waitFor(() => expect(invoke).toHaveBeenCalledTimes(1));
    request.mockImplementation(async (command, payload) => {
      if (command === 'controller.setTypingInInput' && (payload as { typing: boolean }).typing) arrivals.push('React');
      return { enabled: true, available: true } as never;
    });
    const renderBlock = async (blocked: boolean) => {
      setUi({ popover: blocked ? 'easycon' : null });
      hooks.ref = 0;
      hooks.effects.length = 0;
      hooks.mounting = true;
      VirtualPad();
      hooks.effects[0]();
      await vi.waitFor(() => expect(request).toHaveBeenCalledWith('controller.setTypingInInput', { typing: blocked }));
    };
    const blurDom = async () => {
      documentTarget.activeElement = null;
      documentTarget.dispatchEvent(new Event('focusout'));
      await vi.waitFor(() => expect(invoke).toHaveBeenLastCalledWith('host_input', {
        command: 'state', payload: { typingInInput: false, ime: false },
      }));
    };
    if (domFirst) { await blurDom(); await renderBlock(true); }
    else { await renderBlock(true); await blurDom(); }
    expect(arrivals).toEqual(domFirst ? ['DOM', 'React'] : ['React', 'DOM']);
    key('keydown', 'h');
    key('keyup', 'h');
    expect(request.mock.calls.some(([command]) => command === 'controller.key')).toBe(false);
    request.mockClear();
    await renderBlock(false);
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

it('前端默认键位表与 Rust 宿主 Keymap::default() 及 PySide6 保持完全一致', () => {
  const defaultBlock = /impl Default for Keymap\s*\{[\s\S]*?fn default\(\) -> Self\s*\{([\s\S]*?)\n    \}/m.exec(keyboardHookSource);
  expect(defaultBlock, '未在 keyboard_hook.rs 找到 impl Default for Keymap').not.toBeNull();
  const rustDefaults: Record<string, string> = {};
  for (const [, key, action] of defaultBlock![1].matchAll(/\("([^"]+)",\s*"([^"]+)"\)/g)) {
    rustDefaults[key] = action;
  }
  const pyside6Defaults: Record<string, string> = {
    l: 'A', k: 'B', i: 'X', j: 'Y',
    g: 'L', t: 'R', f: 'ZL', r: 'ZR',
    q: 'LCLICK', e: 'RCLICK',
    '+': 'PLUS', '-': 'MINUS',
    z: 'CAPTURE', c: 'HOME',
    w: 'LS_UP', s: 'LS_DOWN', a: 'LS_LEFT', d: 'LS_RIGHT',
    arrowup: 'RS_UP', arrowdown: 'RS_DOWN', arrowleft: 'RS_LEFT', arrowright: 'RS_RIGHT',
  };
  expect(rustDefaults).toEqual(pyside6Defaults);
  expect(DEFAULT_KEYMAP).toEqual(rustDefaults);
  // 十字键默认未绑定，避免覆盖右摇杆方向键。
  expect(Object.values(DEFAULT_KEYMAP)).not.toEqual(expect.arrayContaining(['UP', 'DOWN', 'LEFT', 'RIGHT']));
});

it('样例模式摇杆方向计算支持斜向、对向归中与松开归中', () => {
  expect(resolveSampleSticks(['LS_UP', 'LS_RIGHT'])).toEqual({
    LS: { x: 255, y: 0 },
    RS: { x: 128, y: 128 },
  });
  expect(resolveSampleSticks(['LS_LEFT', 'LS_RIGHT', 'RS_UP', 'RS_LEFT'])).toEqual({
    LS: { x: 128, y: 128 },
    RS: { x: 0, y: 0 },
  });
  expect(resolveSampleSticks([])).toEqual({
    LS: { x: 128, y: 128 },
    RS: { x: 128, y: 128 },
  });
});
