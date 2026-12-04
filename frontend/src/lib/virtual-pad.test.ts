import { Children, isValidElement, type ReactNode } from 'react';
import { afterEach, expect, it, vi } from 'vitest';
import { connectBackend, getState, setState, setUi } from '../store';
import { VirtualPad } from '../ui/Shell';

// Run the real component's mount effect in the Node test environment. Its blur
// listener must retain the same refs and initial closure across later renders.
const hooks = vi.hoisted(() => ({
  ref: 0,
  refs: [] as Array<{ current: unknown }>,
  effects: [] as Array<() => void | (() => void)>,
  mounting: true,
}));
vi.mock('react', async (load) => ({
  ...await load<typeof import('react')>(),
  useRef: (current: unknown) => hooks.refs[hooks.ref++] ?? (hooks.refs[hooks.ref - 1] = { current }),
  useEffect: (effect: () => void | (() => void)) => { if (hooks.mounting) hooks.effects.push(effect); },
  useState: (initial: unknown) => [initial, () => {}],
  useCallback: (callback: () => unknown) => callback,
  useSyncExternalStore: (_subscribe: unknown, snapshot: () => unknown) => snapshot(),
}));
vi.mock('../desktop/backend', () => ({ isDesktop: true }));

function findControl(node: ReactNode, label: string): Record<string, unknown> | undefined {
  if (!isValidElement<Record<string, unknown>>(node)) return;
  if (node.props['aria-label'] === label) return node.props;
  return Children.toArray(node.props.children as ReactNode)
    .map((child) => findControl(child, label)).find(Boolean);
}

afterEach(() => vi.unstubAllGlobals());

it.each(['blur', 'visibilitychange'])('首次隐藏时已挂载的 %s 监听释放两根摇杆与按钮', async (event) => {
  hooks.ref = 0;
  hooks.refs.length = 0;
  hooks.effects.length = 0;
  hooks.mounting = true;
  const windowTarget = Object.assign(new EventTarget(), { innerWidth: 1200, innerHeight: 800 });
  const documentTarget = Object.assign(new EventTarget(), { hidden: false });
  vi.stubGlobal('window', windowTarget);
  vi.stubGlobal('document', documentTarget);
  const request = vi.fn(async () => undefined as never);
  const original = getState();
  const off = connectBackend({ request, subscribe: () => () => {} });
  setState((s) => ({
    connected: false,
    devices: { ...s.devices, easycon: { status: 'connected' } },
    ui: { ...s.ui, pad: false },
  }));
  expect(VirtualPad()).toBeNull();
  const cleanups = hooks.effects.map((effect) => effect());
  try {
    hooks.ref = 0;
    hooks.mounting = false;
    setUi({ pad: true });
    const pad = VirtualPad();
    const pointer = (pointerId: number) => ({
      button: 0, pointerId, clientX: 209, clientY: 82, preventDefault() {},
      currentTarget: {
        setPointerCapture() {}, hasPointerCapture: () => true,
        getBoundingClientRect: () => ({ left: 0, top: 0, width: 255, height: 255 }),
      },
    });
    for (const [label, id] of [['LS 摇杆', 1], ['RS 摇杆', 2], ['B', 3]] as const) {
      const control = findControl(pad, label)!;
      (control.onPointerDown as (p: ReturnType<typeof pointer>) => void)(pointer(id));
    }
    await vi.waitFor(() => expect(request.mock.calls).toEqual([
      ['controller.stick', { side: 'LS', x: 209, y: 82 }],
      ['controller.stick', { side: 'RS', x: 209, y: 82 }],
      ['controller.key', { key: 'B', pressed: true }],
    ]));

    documentTarget.hidden = true;
    (event === 'blur' ? windowTarget : documentTarget).dispatchEvent(new Event(event));
    const stick = findControl(pad, 'LS 摇杆')!;
    (stick.onPointerMove as (p: ReturnType<typeof pointer>) => void)(pointer(1));
    await vi.waitFor(() => expect(request.mock.calls.slice(3)).toEqual([
      ['controller.key', { key: 'B', pressed: false }],
      ['controller.stick', { side: 'LS', x: 128, y: 128 }],
      ['controller.stick', { side: 'RS', x: 128, y: 128 }],
    ]));
  } finally {
    for (const cleanup of cleanups) cleanup?.();
    off();
    setState(() => original);
  }
});
