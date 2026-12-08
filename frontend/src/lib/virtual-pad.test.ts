/// <reference types="vite/client" />
import { Children, isValidElement, type ReactElement, type ReactNode } from 'react';
import { afterEach, expect, it, vi } from 'vitest';
import inputProbe from '../../../tauri-shell/src/host/window_input.js?raw';
import easyConKeymapSource from '../../../third_party/EasyCon/src/EasyCon.Core/Config/KeyMappingConfig.cs?raw';
import keyboardHookSource from '../../../tauri-shell/src/host/keyboard_hook.rs?raw';
import { connectBackend, getState, navigate, openVirtualPad, setState, setUi, showRecordingPad } from '../store';
import { TauriBackend, type TauriRuntime } from '../desktop/tauri';
import type { BackendEvent, Devices } from '../contract/types';
import { DEFAULT_KEYMAP, KeymapModal, padBindingName, Rail, resolveSampleSticks, VirtualPad } from '../ui/Shell';
import { usePadGestures } from './pad-gestures';
import { JoyConPad } from '../ui/JoyConPad';

const hooks = vi.hoisted(() => ({
  ref: 0,
  refs: [] as Array<{ current: unknown }>,
  effects: [] as Array<() => void | (() => void)>,
  mounting: true,
  tauri: false,
  states: null as unknown[] | null,
  stateIndex: 0,
}));
vi.mock('react', async (load) => ({
  ...await load<typeof import('react')>(),
  useRef: (current: unknown) => hooks.refs[hooks.ref++] ?? (hooks.refs[hooks.ref - 1] = { current }),
  useEffect: (effect: () => void | (() => void)) => { if (hooks.mounting) hooks.effects.push(effect); },
  useState: (initial: unknown) => {
    const states = hooks.states;
    const index = hooks.stateIndex++;
    const init = () => typeof initial === 'function' ? (initial as () => unknown)() : initial;
    if (!states) return [init(), () => {}];
    if (!(index in states)) states[index] = init();
    return [states[index], (next: unknown) => {
      states[index] = typeof next === 'function' ? next(states[index]) : next;
    }];
  },
  useCallback: (callback: () => unknown) => callback,
  useId: () => ':joycon:',
  useSyncExternalStore: (_subscribe: unknown, snapshot: () => unknown) => snapshot(),
}));
vi.mock('../desktop/backend', () => ({ get isTauri() { return hooks.tauri; } }));

function findNode(node: ReactNode, predicate: (props: Record<string, unknown>) => boolean): Record<string, unknown> | undefined {
  if (!isValidElement<Record<string, unknown>>(node)) return;
  if (predicate(node.props)) return node.props;
  return Children.toArray(node.props.children as ReactNode)
    .map((child) => findNode(child, predicate)).find(Boolean);
}

afterEach(() => { hooks.tauri = false; hooks.states = null; vi.unstubAllGlobals(); });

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
  const off = connectBackend({ request, subscribe: () => () => {} }, { mainTauriWindow: hooks.tauri });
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

it('Tauri 切换焦点或打开改键面板时，键盘沿用宿主控制态', async () => {
  hooks.tauri = true;
  const { request, key, documentTarget, windowTarget, dispose } = await mountPad();
  try {
    const invoke = vi.fn(async () => {});
    Object.assign(windowTarget, { __TAURI_INTERNALS__: { invoke } });
    // 同时执行实际的注入探针与 React 组件副作用。
    new Function(inputProbe)();
    documentTarget.activeElement = new HTMLElement();
    for (const type of ['focusin', 'compositionstart', 'compositionend', 'focusout']) {
      documentTarget.dispatchEvent(new Event(type));
    }
    windowTarget.dispatchEvent(new Event('blur'));
    // 指针取消作为界限，验证先前的失焦事件未排入异步归中请求。
    documentTarget.dispatchEvent(new Event('pointercancel'));
    expect(invoke.mock.calls).toEqual([
      ['host_pad_capture_state'], ['host_input', { command: 'cancel', payload: {} }],
    ]);
    setUi({ modal: 'keymap' });
    key('keydown', 'h');
    key('keyup', 'h');
    setUi({ modal: null });
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(request.mock.calls.some(([command]) => ['controller.key', 'controller.setTypingInInput'].includes(command))).toBe(false);
  } finally { dispose(); }
});

// 用真实侧栏和 store 验证发给宿主的开窗意图，以及如何显示宿主成功或拒绝的回执。
it.each([true, false].flatMap(manual => (['普通菜单', '保留编辑器', '刚关闭编辑器'] as const)
  .flatMap(editor => [false, true].map(leased => ({ manual, editor, leased })))))(
  'Tauri 菜单与录制入口提交开窗意图并显示宿主回执 manual=$manual editor=$editor leased=$leased', async ({ manual, editor, leased }) => {
    hooks.tauri = true;
    const original = getState();
    const port = 'VIRTUAL-EASYCON';
    let devices: Devices = { video: { status: 'disconnected' }, easycon: { status: 'disconnected' }, cameras: [], ports: [port] };
    let publish!: (event: { payload: BackendEvent }) => void;
    const invoke = vi.fn(async (method: string, args?: { command: string; payload: Record<string, unknown> }) => {
      if (method === 'host_snapshot') return { sessionEpoch: 'one', watermarks: {}, cursors: {}, events: [
        { type: 'hello', version: '1', sample: false }, { type: 'devices', devices },
        { type: 'controller.keyboard', state: { enabled: false, available: false } },
      ] };
      const { command, payload } = args!;
      if (command === 'devices.connectEasyCon') {
        expect(payload.port).toBe(port);
        devices = { ...devices, easycon: { status: 'connected', port, ...(leased ? { busyBy: 'editor' as const } : {}) } };
        publish({ payload: { type: 'device.status', devices } });
      } else if (command === 'controller.openGamepad') {
        if (leased && payload.enableKeyboard === true) throw new Error('控制器已被占用');
        const enabled = payload.enableKeyboard === true;
        return { open: true, keyboard: { enabled, available: !leased } };
      }
    });
    const runtime = { invokeApi: { invoke }, eventApi: { listen: async (_: string, listener: typeof publish) => { publish = listener; return () => {}; } } } as TauriRuntime;
    const menuButton = (text: string) => {
      hooks.ref = 0; hooks.refs.length = 0; hooks.mounting = false;
      const popover = findNode(Rail({ onPreview() {} }), props => props.open === true)!;
      const panel = popover.children as { type: () => ReactNode };
      const button = findNode(panel.type(), props => !!props.onClick && Children.toArray(props.children as ReactNode).includes(text))!;
      expect(button.disabled).toBeFalsy();
      return button.onClick as () => Promise<void> | void;
    };
    setUi({ popover: 'easycon', modal: editor === '普通菜单' ? null : 'command', pad: false });
    const off = connectBackend(new TauriBackend(runtime), { mainTauriWindow: true });
    try {
      await vi.waitFor(() => expect(getState().devices.ports).toEqual([port]));
      await menuButton('连接')();
      if (editor === '刚关闭编辑器') setUi({ modal: null });
      if (manual) menuButton('打开虚拟手柄')();
      else { setUi({ popover: null }); void showRecordingPad(); }
      expect(invoke.mock.calls.some(([, args]) => args?.command === 'controller.setTypingInInput')).toBe(false);
      if (leased && manual) {
        await vi.waitFor(() => expect(getState().toasts.at(-1)?.text).toContain('控制器已被占用'));
        expect(getState().ui.pad).toBe(false);
      } else {
        await vi.waitFor(() => expect(getState().ui.pad).toBe(true));
        expect(getState().controllerKeyboard).toEqual({ enabled: manual, available: !leased });
      }
      expect(invoke.mock.calls.filter(([, args]) => args?.command === 'controller.openGamepad').map(([, args]) => args?.payload)).toEqual([{ enableKeyboard: manual }]);
      expect(invoke.mock.calls.some(([, args]) => args?.command === 'controller.setKeyboard')).toBe(false);
    } finally { off(); setState(() => original); }
  },
);

it.each([true, false])('Tauri 切换页面、浮层与框选时保留键盘状态且不发切换命令 enabled=%s', async enabled => {
  const original = getState();
  const request = vi.fn(async () => undefined as never);
  const off = connectBackend({ subscribe: () => () => {}, request }, { mainTauriWindow: true });
  const region = { x: 0, y: 0, w: 10, h: 10 };
  const canvas = { kind: 'eye', mode: 'roi', configId: 'test', previewId: 'test', roi: region, threshold: 0.8, tplRect: null,
    template: null, prevTemplate: null, touched: { roi: false, template: false, threshold: false }, from: 'hunt', scope: 'hunt', locked: false, seq: 1 } as const;
  try {
    setState(s => ({ connected: true, controllerKeyboard: { enabled, available: true }, ui: { ...s.ui, pad: true } }));
    for (const page of ['hunt', 'tid', 'static', 'capture', 'iv', 'script', 'ocr', 'label', 'records'] as const) {
      navigate(page);
      for (const popover of [null, 'easycon', 'video', 'notify', 'help', 'sample', 'beacon'] as const) {
        for (const modal of [null, 'log', 'scale', 'guide', 'update', 'keymap', 'save', 'command'] as const) {
          for (const framing of [canvas, null]) setState(s => ({ ui: { ...s.ui, modal, popover }, framing }));
        }
      }
    }
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(request).not.toHaveBeenCalled();
    expect(getState().controllerKeyboard?.enabled).toBe(enabled);
  } finally { off(); setState(() => original); }
});

it.each([true, false].flatMap(tauri => [true, false].map(enabled => ({ tauri, enabled }))))(
  '改键面板仅在 Tauri 控制态需要玩家显式切换到待机 tauri=$tauri enabled=$enabled', async ({ tauri, enabled }) => {
    const original = getState();
    hooks.tauri = tauri;
    hooks.mounting = false;
    hooks.ref = 0;
    const request = vi.fn(async () => ({ enabled: false, available: true }) as never);
    const off = connectBackend({ request, subscribe: () => () => {} }, { mainTauriWindow: tauri });
    try {
      setState(s => ({ connected: true, controllerKeyboard: { enabled, available: true }, ui: { ...s.ui, modal: 'keymap' } }));
      const standby = () => findNode(KeymapModal(), props => props['aria-label'] === '切换到待机');
      const button = standby();
      expect(Boolean(button)).toBe(tauri && enabled);
      expect(request).not.toHaveBeenCalled();
      if (button) {
        await (button.onClick as () => Promise<void>)();
        expect(request.mock.calls).toEqual([['controller.setKeyboard', { enabled: false }]]);
        expect(getState().controllerKeyboard?.enabled).toBe(false);
        expect(standby()).toBeUndefined();
      }
    } finally { off(); setState(() => original); }
  },
);

it('JoyConPad 正确同步单键、斜向十字键、摇杆偏移与待机状态', () => {
  hooks.ref = 0;
  hooks.refs.length = 0;
  hooks.effects.length = 0;
  hooks.mounting = false;
  const tree = JoyConPad({
    active: false,
    running: true,
    output: {
      buttons: ['A', 'ZL', 'UP_RIGHT', 'RCLICK'],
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
  expect(tree.props.viewBox).toBe('0 0 100 100');
  const left = findNode(tree, (p) => p['data-stick'] === 'LS');
  const right = findNode(tree, (p) => p['data-stick'] === 'RS');
  const layer = (stick: typeof left, name: string) => Children.toArray(stick?.children as ReactNode)
    .map((child) => findNode(child, (p) => p['data-part'] === name)).find(Boolean);
  expect(layer(left, 'ring')).toMatchObject({ cx: 23.5, cy: 33.5, fill: '#00ff00', fillOpacity: 200 / 255 });
  expect(layer(left, 'knob')).toMatchObject({ cx: 28.5, cy: 28.5, fill: '#323232' });
  expect(layer(right, 'ring')).toMatchObject({ fill: '#000' });
  expect(layer(right, 'knob')).toMatchObject({ cx: 75.5, cy: 64.5, fill: '#00ff00' });
});

function mountPadGestures(actions: Omit<Parameters<typeof usePadGestures>[0], 'point'>) {
  hooks.ref = 0;
  hooks.refs.length = 0;
  hooks.effects.length = 0;
  hooks.mounting = true;
  const windowTarget = new EventTarget();
  const frames = new Map<number, FrameRequestCallback>();
  let sequence = 0;
  vi.stubGlobal('window', windowTarget);
  vi.stubGlobal('requestAnimationFrame', (fn: FrameRequestCallback) => { frames.set(++sequence, fn); return sequence; });
  vi.stubGlobal('cancelAnimationFrame', (id: number) => frames.delete(id));
  const gestures = usePadGestures({ point: (event) => ({ x: event.screenX, y: event.screenY }), ...actions });
  const cleanup = hooks.effects[0]();
  hooks.mounting = false;
  const target = { setPointerCapture: vi.fn(), hasPointerCapture: () => true, releasePointerCapture: vi.fn() };
  const event = (button: number, x: number, buttons = [1, 4, 2][button], pointerId = 1) => ({
    button, buttons, pointerId, screenX: x, screenY: 20, preventDefault: vi.fn(), currentTarget: target,
  }) as unknown as Parameters<typeof gestures.onPointerDown>[0];
  const frame = () => { for (const callback of frames.values()) callback(0); };
  return { gestures, event, frame, frames, windowTarget, dispose: () => cleanup?.() };
}

function mountPadInput(windowTarget: EventTarget, { label, hash = '' }: { label?: string; hash?: string }, onCancel?: () => void) {
  const invoke = vi.fn(async (name: string, args?: { command: string; payload: object }) => {
    if (name === 'host_input' && args?.command === 'cancel') onCancel?.();
  });
  const documentTarget = new EventTarget();
  Object.assign(windowTarget, { __TAURI_INTERNALS__: { invoke, metadata: { currentWindow: { label } } }, location: { hash } });
  new Function('window', 'document', inputProbe)(windowTarget, documentTarget);
  return {
    invoke,
    cancelFromDocument: (pointerId: number) => documentTarget.dispatchEvent(Object.assign(new Event('pointercancel'), { pointerId })),
    cancelRequests: () => invoke.mock.calls.filter(([name, args]) => name === 'host_input' && args?.command === 'cancel'),
  };
}

function mountPadDragHost(windowId: Parameters<typeof mountPadInput>[1] = { label: 'pad' }) {
  let position = 100;
  let dragOrigin: { id: string; x: number } | undefined;
  const pad = mountPadGestures({
    // 对应宿主 move_pad 在 100% 缩放下的横向累计位移。
    move(dx, _dy, dragId) {
      if (dragOrigin?.id !== dragId) dragOrigin = { id: dragId, x: position };
      position = dragOrigin.x + dx;
    },
    reset() {},
    toggle() {},
    close() {},
    lostCapture: () => { void input.invoke('host_input', { command: 'cancel', payload: {} }); },
  });
  const input = mountPadInput(pad.windowTarget, windowId, () => { dragOrigin = undefined; });
  function pointerCancel(pointerId: number) {
    input.cancelFromDocument(pointerId);
    pad.gestures.onPointerCancel(pad.event(2, 110, 0, pointerId));
  }
  return { ...pad, pointerCancel, result: () => ({ hostCancels: input.cancelRequests().length, position }) };
}

it('另一指针取消时，右键拖动 100 → 110 → 120 保留宿主基点', async () => {
  const { gestures, event, frame, pointerCancel, result, dispose } = mountPadDragHost();
  try {
    gestures.onPointerDown(event(2, 100));
    gestures.onPointerMove(event(2, 110));
    frame();
    await Promise.resolve();
    expect(result().position).toBe(110);
    pointerCancel(2);
    gestures.onPointerMove(event(2, 120));
    gestures.onPointerUp(event(2, 120, 0));
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(result()).toEqual({ hostCancels: 0, position: 120 });
  } finally { dispose(); }
});

it.each([{ source: 'label', label: 'pad' }, { source: 'hash', hash: '#/pad' }])(
  '其他指针在各拖动时点取消，宿主位置与单指一致（$source）', async (windowId) => {
    const cancelTimes = ['按下后', '首次 rAF 刷新前', '首次 rAF 刷新后', '第二次 rAF 刷新前', '松手后'] as const;
    async function run(owner: number, other?: { pointerId: number; time: typeof cancelTimes[number] }) {
      const { gestures, event, frame, pointerCancel, result, dispose } = mountPadDragHost(windowId);
      const steps = [
        () => gestures.onPointerDown(event(2, 100, 2, owner)),
        () => gestures.onPointerMove(event(2, 110, 2, owner)),
        () => frame(),
        () => gestures.onPointerMove(event(2, 120, 2, owner)),
        () => gestures.onPointerUp(event(2, 120, 0, owner)),
      ];
      try {
        for (const [index, step] of steps.entries()) {
          step();
          // 刷新后先让位移队列将首帧实际交给宿主。
          if (cancelTimes[index] === '首次 rAF 刷新后') await Promise.resolve();
          if (other && other.time === cancelTimes[index]) pointerCancel(other.pointerId);
        }
        await new Promise(resolve => setTimeout(resolve, 0));
        return result();
      } finally { dispose(); }
    }

    for (const owner of [1, 3]) {
      const baseline = await run(owner);
      expect(baseline).toEqual({ hostCancels: 0, position: 120 });
      for (const pointerId of [2, 5, 9]) {
        for (const time of cancelTimes) {
          expect(await run(owner, { pointerId, time }), `owner=${owner} other=${pointerId} ${time}`).toEqual(baseline);
        }
      }
    }
  },
);

it('第二个触点先松开并丢失捕获时，第一指仍切换一次且不会请求宿主取消', () => {
  const request = vi.fn();
  const invoke = vi.fn();
  const { gestures, event, dispose } = mountPadGestures({
    move() {},
    reset() {},
    toggle: () => request('controller.toggleKeyboard', {}),
    close() {},
    // 对应 App 中 cancelTauriInput 提交的宿主请求。
    lostCapture: () => invoke('host_input', { command: 'cancel', payload: {} }),
  });
  try {
    gestures.onPointerDown(event(0, 10));
    gestures.onPointerDown(event(0, 10, 1, 2));
    gestures.onPointerUp(event(0, 10, 0, 2));
    gestures.onLostPointerCapture(event(0, 10, 0, 2));
    gestures.onPointerUp(event(0, 10, 0));
    expect({ toggle: request.mock.calls, hostCancel: invoke.mock.calls }).toEqual({
      toggle: [['controller.toggleKeyboard', {}]], hostCancel: [],
    });
  } finally { dispose(); }
});

const singlePointerGestures = [
  { name: '左键切换', button: 0, drag: false, expected: [['toggle']] },
  { name: '右键拖动', button: 2, drag: true, expected: [['move', 1, 0], ['move', 4, 0]] },
  { name: '右键复位', button: 2, drag: false, expected: [['reset']] },
  { name: '中键关闭', button: 1, drag: false, expected: [['close']] },
];

function recordPadGestures() {
  const actions: Array<[string, ...number[]]> = [];
  const record = (name: string, ...args: number[]) => { actions.push([name, ...args]); };
  const pad = mountPadGestures({
    // 每次开始拖动会分配新的 dragId，对照只比较动作及位移。
    move: (dx, dy) => record('move', dx, dy),
    reset: () => record('reset'),
    toggle: () => record('toggle'),
    close: () => record('close'),
    lostCapture: () => { record('lostCapture'); void input.invoke('host_input', { command: 'cancel', payload: {} }); },
  });
  const input = mountPadInput(pad.windowTarget, { label: 'pad' });
  return { ...pad, actions, ...input };
}

it.each(singlePointerGestures)('其他指针的操作不改变$name的动作序列', async ({ button, drag, expected }) => {
  async function run(other?: { pointerId: number; ownerFirst: boolean; end: 'up' | 'cancel' }) {
    const { gestures, event, frame, actions, dispose } = recordPadGestures();
    const finishOther = () => {
      if (!other) return;
      const end = event(button, 60, 0, other.pointerId);
      if (other.end === 'up') gestures.onPointerUp(end);
      else gestures.onPointerCancel(end);
      gestures.onLostPointerCapture(end);
    };
    try {
      gestures.onPointerDown(event(button, 10));
      if (drag) gestures.onPointerMove(event(button, 11));
      if (other) {
        gestures.onPointerDown(event(button, 50, undefined, other.pointerId));
        gestures.onPointerMove(event(button, 60, undefined, other.pointerId));
      }
      if (!other?.ownerFirst) finishOther();
      frame();
      const end = event(button, drag ? 14 : 10, 0);
      gestures.onPointerUp(end);
      gestures.onLostPointerCapture(end);
      if (other?.ownerFirst) finishOther();
      // 等待队列中的右键位移或复位动作提交。
      await new Promise(resolve => setTimeout(resolve, 0));
      return actions;
    } finally { dispose(); }
  }

  const baseline = await run();
  expect(baseline).toEqual(expected);
  for (const pointerId of [2, 7]) {
    for (const ownerFirst of [false, true]) {
      for (const end of ['up', 'cancel'] as const) {
        expect(await run({ pointerId, ownerFirst, end }), `pointerId=${pointerId} ownerFirst=${ownerFirst} end=${end}`).toEqual(baseline);
      }
    }
  }
});

it.each(['pointercancel', 'pointercancel → lostpointercapture', 'lostpointercapture', 'blur'] as const)(
  '%s 取消所属指针的手势和待发位移，后续松手无动作', async (reason) => {
    for (const { name, button, drag } of singlePointerGestures) {
      const { gestures, event, frame, frames, windowTarget, actions, cancelFromDocument, cancelRequests, dispose } = recordPadGestures();
      try {
        gestures.onPointerDown(event(button, 10));
        if (drag) gestures.onPointerMove(event(button, 11));
        expect(frames.size, name).toBe(drag ? 1 : 0);
        const end = event(button, drag ? 11 : 10, 0);
        if (reason === 'blur') {
          windowTarget.dispatchEvent(new Event('blur'));
        } else {
          if (reason !== 'lostpointercapture') {
            cancelFromDocument(end.pointerId);
            gestures.onPointerCancel(end);
          }
          if (reason !== 'pointercancel') gestures.onLostPointerCapture(end);
        }
        const hostCancel = reason !== 'blur';
        expect(frames.size, name).toBe(0);
        expect(cancelRequests(), name).toEqual(hostCancel ? [['host_input', { command: 'cancel', payload: {} }]] : []);
        frame();
        gestures.onPointerUp(end);
        await new Promise(resolve => setTimeout(resolve, 0));
        expect(actions, name).toEqual(hostCancel ? [['lostCapture']] : []);
      } finally { dispose(); }
    }
  },
);

it('左键移动 5px 只切换，中键释放只关闭，右键首个 1px 即拖动且回原点不复位', async () => {
  hooks.ref = 0;
  hooks.refs.length = 0;
  const frames = new Map<number, FrameRequestCallback>();
  let sequence = 0;
  vi.stubGlobal('requestAnimationFrame', (fn: FrameRequestCallback) => { frames.set(++sequence, fn); return sequence; });
  vi.stubGlobal('cancelAnimationFrame', (id: number) => frames.delete(id));
  const move = vi.fn<(dx: number, dy: number, dragId: string) => void | Promise<void>>();
  const reset = vi.fn();
  const toggle = vi.fn();
  const close = vi.fn();
  const gestures = usePadGestures({ point: (event) => ({ x: event.screenX, y: event.screenY }), move, reset, toggle, close });
  const target = { setPointerCapture: vi.fn(), hasPointerCapture: () => true, releasePointerCapture: vi.fn() };
  const event = (button: number, x: number, buttons = [1, 4, 2][button]) => ({
    button, buttons, pointerId: 1, screenX: x, screenY: 20, preventDefault: vi.fn(), currentTarget: target,
  }) as unknown as Parameters<typeof gestures.onPointerDown>[0];
  const frame = () => { for (const callback of frames.values()) callback(0); };
  const down = (button: number, x = 10) => gestures.onPointerDown(event(button, x));
  const up = (button: number, x = 10) => gestures.onPointerUp(event(button, x, 0));

  down(0);
  gestures.onPointerMove(event(0, 15));
  up(0, 15);
  expect(toggle).toHaveBeenCalledTimes(1);
  expect(move).not.toHaveBeenCalled();

  let finish!: () => void;
  move.mockImplementationOnce(() => new Promise<void>((resolve) => { finish = resolve; }));
  down(2);
  gestures.onPointerMove(event(2, 11));
  frame();
  await Promise.resolve();
  expect(move).toHaveBeenCalledWith(1, 0, expect.any(String));
  up(2);
  expect(reset).not.toHaveBeenCalled();
  down(2);
  up(2);
  expect(reset).not.toHaveBeenCalled();
  finish();
  await vi.waitFor(() => expect(reset).toHaveBeenCalledTimes(1));
  expect(move.mock.calls[1]).toEqual([0, 0, move.mock.calls[0][2]]);
  expect(move.mock.invocationCallOrder[1]).toBeLessThan(reset.mock.invocationCallOrder[0]);

  down(2);
  gestures.onPointerMove(event(2, 12));
  gestures.onPointerCancel(event(2, 12, 0));
  expect(frames.size).toBe(0);
  up(2, 12);
  down(1);
  up(1);
  up(1);
  expect(close).toHaveBeenCalledTimes(1);
  expect(toggle).toHaveBeenCalledTimes(1);
  expect(move).toHaveBeenCalledTimes(2);
});

it('图示可保存斜向绑定与清除键位', async () => {
  hooks.tauri = true;
  hooks.states = [];
  hooks.effects.length = 0;
  hooks.mounting = true;
  const before = getState();
  const loaded = { l: 'A', k: 'B', p: 'UP_RIGHT' };
  const request = vi.fn(async (_command: string, payload: unknown) => (payload && 'mapping' in Object(payload) ? payload : { mapping: loaded }) as never);
  const off = connectBackend({ request, subscribe: () => () => {} });
  try {
    setUi({ modal: 'keymap' });
    const DesktopKeymap = KeymapModal().type as () => ReactElement;
    const render = () => {
      hooks.stateIndex = 0;
      return DesktopKeymap();
    };
    render();
    const dispose = hooks.effects[0]();
    hooks.mounting = false;
    await Promise.resolve();
    const hotspot = (name: string) => findNode(render(), (p) => p['data-action'] === name);
    const click = (props: ReturnType<typeof findNode>) => (props?.onClick as Function)({ currentTarget: { focus: vi.fn() } });
    const keyboard = (key: string) => {
      const event = { key, code: '', nativeEvent: {}, preventDefault: vi.fn(), stopPropagation: vi.fn() };
      const diagram = findNode(render(), (p) => p.className === 'keymap-diagram');
      (diagram?.onKeyDownCapture as Function)(event);
      expect(event.preventDefault).toHaveBeenCalled();
      expect(event.stopPropagation).toHaveBeenCalled();
    };
    expect(hotspot('LS_UP')?.disabled).toBe(false);
    for (const action of ['UP_LEFT', 'UP_RIGHT', 'DOWN_LEFT', 'DOWN_RIGHT']) expect(hotspot(action)?.disabled).toBe(false);
    click(hotspot('UP_RIGHT'));
    keyboard('Escape');
    expect(getState().ui.modal).toBe('keymap');
    click(hotspot('DOWN_LEFT'));
    keyboard('M');
    const footer = render()?.props.footer as ReactNode;
    const save = findNode(footer, (p) => p.children === '保存映射');
    await (save?.onClick as Function)();
    expect(request).toHaveBeenLastCalledWith('controller.saveKeymap', { mapping: { l: 'A', k: 'B', m: 'DOWN_LEFT' } });
    expect(getState().keymap).toEqual({ l: 'A', k: 'B', m: 'DOWN_LEFT' });
    dispose?.();
  } finally {
    off();
    setState(() => before);
  }
});

it('前端与 Rust 默认键位均与原生 EasyCon 的虚拟键配置一致', () => {
  const defaultBlock = /impl Default for Keymap\s*\{[\s\S]*?fn default\(\) -> Self\s*\{([\s\S]*?)\n    \}/m.exec(keyboardHookSource);
  expect(defaultBlock, '未在 keyboard_hook.rs 找到 impl Default for Keymap').not.toBeNull();
  const rustDefaults: Record<string, string> = {};
  for (const [, key, action] of defaultBlock![1].matchAll(/\("([^"]+)",\s*"([^"]+)"\)/g)) {
    rustDefaults[key] = action;
  }
  const special: Record<number, string> = { 37: 'arrowleft', 38: 'arrowup', 39: 'arrowright', 40: 'arrowdown', 107: 'numpadadd', 109: 'numpadsubtract' };
  const nativeDefaults: Record<string, string> = {};
  for (const [, name, value] of easyConKeymapSource.matchAll(/public int (\w+)\s*\{[^}]+\}\s*=\s*(\d+);/g)) {
    const vk = Number(value);
    if (vk === 0) continue; // 原版 0 表示未绑定。
    const key = special[vk] ?? String.fromCharCode(vk).toLowerCase();
    nativeDefaults[key] = name.replace(/^(LS|RS)(Up|Down|Left|Right)$/, '$1_$2').toUpperCase();
  }
  expect(rustDefaults).toEqual(nativeDefaults);
  expect(DEFAULT_KEYMAP).toEqual(rustDefaults);
  // 十字键默认未绑定，避免覆盖右摇杆方向键。
  expect(Object.values(DEFAULT_KEYMAP).filter(name => ['UP', 'DOWN', 'LEFT', 'RIGHT'].includes(name))).toEqual([]);
});

it('Tauri 的默认加减键只响应小键盘，编辑器能区分两组键', () => {
  for (const [key, numeric, main, button] of [['+', 'NumpadAdd', 'Equal', 'PLUS'], ['-', 'NumpadSubtract', 'Minus', 'MINUS']]) {
    expect(DEFAULT_KEYMAP[padBindingName({ key, code: numeric })]).toBe(button);
    expect(DEFAULT_KEYMAP[padBindingName({ key, code: main })]).toBeUndefined();
  }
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
