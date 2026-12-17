import { expect, it, vi } from 'vitest';
import { editSession, liveFrameIdentity, measurePreviewSurface, pollVisiblePreview, previewMaxEdgeForSize, startLivePreview } from './live-preview';
import { frameIdentity } from '../lib/frames';
import { connectBackend, getState, setState } from '../store';
import type { Backend } from '../contract/types';

it('预览解析独立的帧号和顺序号，OCR 请求传递完整 u64 字符串', () => {
  const headers = new Headers({
    'X-Frame-Key': '18446744073709551612', 'X-Frame-Seq': '9007199254740993',
    'X-Stream-Gen': '8', 'X-Source-Width': '2', 'X-Source-Height': '2',
  });
  const identity = liveFrameIdentity(headers, '8')!;
  expect(identity).toEqual({ frameId: '18446744073709551612', frameSequence: '9007199254740993', sourceId: '8', sourceWidth: 2, sourceHeight: 2 });
  const frame = { ...identity, ts: 0, url: 'blob:fixture' };
  expect(frameIdentity(frame)).toEqual({ frameId: '18446744073709551612', sourceId: '8' });
  expect(liveFrameIdentity(headers, '9')).toBeNull();
  for (const name of ['X-Stream-Gen', 'X-Source-Width', 'X-Source-Height', 'X-Frame-Seq', 'X-Frame-Key']) {
    const invalid = new Headers(headers);
    invalid.delete(name);
    expect(liveFrameIdentity(invalid, '8')).toBeNull();
    for (const value of ['-1', '0', '1.5', 'NaN', '18446744073709551616']) {
      invalid.set(name, value);
      expect(liveFrameIdentity(invalid, '8')).toBeNull();
    }
  }
  headers.set('X-Frame-Key', '18446744073709551616');
  expect(liveFrameIdentity(headers, '8')).toBeNull();
  headers.delete('X-Frame-Key');
  expect(liveFrameIdentity(headers, '8')).toBeNull();
});

it('按请求开始时间限速，隐藏期间停表，可见时不重叠请求，过期后停止', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'performance'] });
  const doc = Object.assign(new EventTarget(), { hidden: false });
  vi.stubGlobal('document', doc);
  vi.stubGlobal('window', globalThis);
  const read = vi.fn<(signal: AbortSignal) => Promise<'ready' | 'expired'>>()
    .mockImplementationOnce(() => new Promise(resolve => setTimeout(() => resolve('ready'), 20)))
    .mockResolvedValueOnce('ready').mockResolvedValue('expired');
  const stop = pollVisiblePreview(read);
  try {
    doc.dispatchEvent(new Event('visibilitychange'));
    await vi.advanceTimersByTimeAsync(25);
    expect(read).toHaveBeenCalledTimes(1);
    await vi.advanceTimersByTimeAsync(10);
    expect(read).toHaveBeenCalledTimes(2);
    doc.hidden = true;
    doc.dispatchEvent(new Event('visibilitychange'));
    expect(vi.getTimerCount()).toBe(0);
    await vi.advanceTimersByTimeAsync(1000);
    expect(read).toHaveBeenCalledTimes(2);
    doc.hidden = false;
    doc.dispatchEvent(new Event('visibilitychange'));
    await vi.advanceTimersByTimeAsync(1000);
    expect(read).toHaveBeenCalledTimes(3);
    expect(read.mock.calls[2][0].aborted).toBe(true);
    expect(vi.getTimerCount()).toBe(0);
  } finally {
    stop();
    vi.unstubAllGlobals();
    vi.useRealTimers();
  }
});

it.each([
  { name: 'FRAME_EXPIRED', error: { code: 'FRAME_EXPIRED', message: '帧已过期' } },
  { name: 'SHUTTING_DOWN', error: { code: 'SHUTTING_DOWN', message: '正在关闭' } },
  { name: '无 code 的网关错误', error: { message: '宿主服务未接入命令 devices.beginFrameEdit。' } },
  { name: 'IPC error', error: new Error('IPC error') },
])('F4：beginFrameEdit 失败（$name）时关闭预览不结束会话也不弹错误', async ({ error }) => {
  const initial = getState();
  const source = {
    status: 'connected' as const,
    sourceId: '7',
    sourceWidth: 1920,
    sourceHeight: 1080,
    previewUrl: 'http://bdsp-preview.localhost/live/7',
  };
  let rejectBegin!: (error: unknown) => void;
  const request = vi.fn(async (command: string) => {
    if (command === 'devices.beginFrameEdit') return new Promise<never>((_, reject) => { rejectBegin = reject; });
    throw new Error(`意外请求 ${command}`);
  });
  const stopBackend = connectBackend({ request, subscribe: () => () => {} } as Backend);
  const doc = Object.assign(new EventTarget(), { hidden: false });
  vi.stubGlobal('document', doc);
  vi.stubGlobal('window', globalThis);
  vi.stubGlobal('fetch', vi.fn());
  try {
    setState(s => ({ ...s, connected: true, devices: { ...s.devices, video: source } }));
    const stop = startLivePreview('ocr', source);
    await Promise.resolve();
    await Promise.resolve();
    stop?.();
    rejectBegin(error);
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(request).toHaveBeenCalledWith('devices.beginFrameEdit', { sourceId: '7' });
    expect(request).not.toHaveBeenCalledWith('devices.endFrameEdit', expect.anything());
    expect(getState().toasts.some(toast => toast.tone === 'error' && toast.text.includes('无法结束画面编辑'))).toBe(false);
  } finally {
    stopBackend();
    setState(() => initial);
    vi.unstubAllGlobals();
  }
});

it('F4：beginFrameEdit 成功但 endFrameEdit 失败时提示结束失败', async () => {
  const initial = getState();
  const source = {
    status: 'connected' as const,
    sourceId: '7',
    sourceWidth: 1920,
    sourceHeight: 1080,
    previewUrl: 'http://bdsp-preview.localhost/live/7',
  };
  const request = vi.fn(async (command: string) => {
    if (command === 'devices.beginFrameEdit') return { sessionId: '1' };
    if (command === 'devices.endFrameEdit') throw new Error('IPC error');
    throw new Error(`意外请求 ${command}`);
  });
  const stopBackend = connectBackend({ request, subscribe: () => () => {} } as Backend);
  const doc = Object.assign(new EventTarget(), { hidden: false });
  vi.stubGlobal('document', doc);
  vi.stubGlobal('window', globalThis);
  vi.stubGlobal('fetch', vi.fn());
  try {
    setState(s => ({ ...s, connected: true, devices: { ...s.devices, video: source } }));
    const stop = startLivePreview('ocr', source);
    await Promise.resolve();
    stop?.();
    await new Promise(resolve => setTimeout(resolve, 0));
    expect(getState().toasts.some(toast => toast.tone === 'error' && toast.text.includes('无法结束画面编辑'))).toBe(true);
  } finally {
    stopBackend();
    setState(() => initial);
    vi.unstubAllGlobals();
  }
});

it('H1：等待空闲会话结束期间关闭，不再创建或结束幽灵会话', async () => {
  const initial = getState();
  const calls: Array<[string, unknown]> = [];
  let nextSession = 0;
  let resolveEnd!: () => void;
  const endPending = new Promise<void>(resolve => { resolveEnd = resolve; });
  const request = vi.fn(async (command: string, payload: unknown) => {
    calls.push([command, payload]);
    if (command === 'devices.beginFrameEdit') return { sessionId: String(++nextSession) };
    if (command === 'devices.endFrameEdit' && (payload as { sessionId: string }).sessionId === '1') {
      return endPending;
    }
    return;
  });
  const stopBackend = connectBackend({ request, subscribe: () => () => {} } as Backend);
  try {
    const first = editSession('7');
    await first.prepare(new URL('http://preview/live/7'));
    first.close();
    await vi.waitFor(() => expect(request).toHaveBeenCalledWith(
      'devices.endFrameEdit',
      { sessionId: '1' },
    ));

    const second = editSession('7');
    const preparing = second.prepare(new URL('http://preview/live/7'));
    second.close();
    resolveEnd();
    await preparing;
    await vi.waitFor(() => expect(request.mock.calls.filter(([command]) => command === 'devices.endFrameEdit')).toHaveLength(1));

    expect(calls.filter(([command]) => command === 'devices.beginFrameEdit')).toHaveLength(1);
    expect(calls.filter(([command]) => command === 'devices.endFrameEdit')).toHaveLength(1);
  } finally {
    stopBackend();
    setState(() => initial);
  }
});

it('previewMaxEdgeForSize 按最长边与 DPR 向上取档，超过 1280 夹紧，无效尺寸返回 undefined', () => {
  // 边界与向上取整
  expect(previewMaxEdgeForSize(320, 180, 1)).toBe(480);
  expect(previewMaxEdgeForSize(480, 270, 1)).toBe(480);
  expect(previewMaxEdgeForSize(481, 270, 1)).toBe(640);
  expect(previewMaxEdgeForSize(640, 360, 1)).toBe(640);
  expect(previewMaxEdgeForSize(641, 360, 1)).toBe(800);
  expect(previewMaxEdgeForSize(800, 450, 1)).toBe(800);
  expect(previewMaxEdgeForSize(801, 450, 1)).toBe(960);
  expect(previewMaxEdgeForSize(960, 540, 1)).toBe(960);
  expect(previewMaxEdgeForSize(961, 540, 1)).toBe(1280);
  expect(previewMaxEdgeForSize(1280, 720, 1)).toBe(1280);
  // 竖屏取最长边
  expect(previewMaxEdgeForSize(300, 700, 1)).toBe(800);
  // DPR 缩放
  expect(previewMaxEdgeForSize(640, 360, 1.25)).toBe(800);
  expect(previewMaxEdgeForSize(640, 360, 1.5)).toBe(960);
  expect(previewMaxEdgeForSize(400, 225, 1.5)).toBe(640);
  // 超过 1280 夹紧
  expect(previewMaxEdgeForSize(1920, 1080, 1)).toBe(1280);
  expect(previewMaxEdgeForSize(900, 506, 2)).toBe(1280);
  // 零或非法尺寸不返回档位
  expect(previewMaxEdgeForSize(0, 360, 1)).toBeUndefined();
  expect(previewMaxEdgeForSize(640, 0, 1)).toBeUndefined();
  expect(previewMaxEdgeForSize(-100, 360, 1)).toBeUndefined();
  expect(previewMaxEdgeForSize(Number.NaN, 360, 1)).toBeUndefined();
  expect(previewMaxEdgeForSize(Number.POSITIVE_INFINITY, 360, 1)).toBeUndefined();
});

it('实时预览按画布尺寸与 DPR 附加 maxEdge，编辑页与无画布尺寸时不带该参数', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'performance'] });
  const initial = getState();
  const source = {
    status: 'connected' as const,
    sourceId: '7',
    sourceWidth: 1920,
    sourceHeight: 1080,
    previewUrl: 'http://bdsp-preview.localhost/live/7',
  };
  const request = vi.fn(async (command: string) => {
    if (command === 'devices.beginFrameEdit') return { sessionId: '3' };
    return;
  });
  const stopBackend = connectBackend({ request, subscribe: () => () => {} } as Backend);
  const fetchFrame = vi.fn<typeof fetch>().mockResolvedValue(new Response(null, { status: 204 }));
  vi.stubGlobal('fetch', fetchFrame);
  let rect: { width: number; height: number } | null = { width: 500, height: 281 };
  const doc = Object.assign(new EventTarget(), {
    hidden: false,
    querySelector: vi.fn(() => (rect ? { getBoundingClientRect: () => rect } : null)),
  });
  vi.stubGlobal('document', doc);
  vi.stubGlobal('window', Object.assign(Object.create(globalThis), { devicePixelRatio: 1.5 }));
  try {
    setState(s => ({ ...s, connected: true, devices: { ...s.devices, video: source }, frame: null }));

    // 监看栏：500 * 1.5 = 750 -> 800
    const stopMonitor = startLivePreview('monitor', source);
    await vi.advanceTimersByTimeAsync(0);
    expect(new URL(String(fetchFrame.mock.lastCall![0])).searchParams.get('maxEdge')).toBe('800');
    stopMonitor?.();

    // 独立预览：900 * 1.5 = 1350 -> 夹紧 1280
    rect = { width: 900, height: 506 };
    const stopPreview = startLivePreview('preview', source);
    await vi.advanceTimersByTimeAsync(0);
    expect(new URL(String(fetchFrame.mock.lastCall![0])).searchParams.get('maxEdge')).toBe('1280');
    stopPreview?.();

    // 无画布或尺寸为 0 时不带 maxEdge
    for (const empty of [null, { width: 0, height: 0 }]) {
      rect = empty;
      const stopEmpty = startLivePreview('preview', source);
      await vi.advanceTimersByTimeAsync(0);
      expect(new URL(String(fetchFrame.mock.lastCall![0])).searchParams.has('maxEdge')).toBe(false);
      stopEmpty?.();
    }

    // 编辑页（ocr / label）即使画布较小也不带 maxEdge
    rect = { width: 400, height: 225 };
    for (const page of ['ocr', 'label'] as const) {
      const callsBefore = fetchFrame.mock.calls.length;
      const stopEdit = startLivePreview(page, source);
      await vi.advanceTimersByTimeAsync(0);
      expect(fetchFrame.mock.calls.length).toBe(callsBefore + 1);
      const url = new URL(String(fetchFrame.mock.lastCall![0]));
      expect(url.searchParams.has('maxEdge')).toBe(false);
      expect(url.searchParams.get('sessionId')).toBe('3');
      stopEdit?.();
      await vi.advanceTimersByTimeAsync(0);
    }
  } finally {
    stopBackend();
    setState(() => initial);
    vi.unstubAllGlobals();
    vi.useRealTimers();
  }
});

it('E1：尺寸不变时连续轮询只测量一次，resize 与元素替换后更新取档，无 ResizeObserver 时直接测量', async () => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'performance'] });
  const initial = getState();
  const source = {
    status: 'connected' as const,
    sourceId: '7',
    sourceWidth: 1920,
    sourceHeight: 1080,
    previewUrl: 'http://bdsp-preview.localhost/live/7',
  };
  const stopBackend = connectBackend({ request: vi.fn(), subscribe: () => () => {} } as Backend);
  const fetchFrame = vi.fn<typeof fetch>().mockResolvedValue(new Response(null, { status: 204 }));
  vi.stubGlobal('fetch', fetchFrame);
  vi.stubGlobal('window', Object.assign(Object.create(globalThis), { devicePixelRatio: 1 }));

  type FakeObserver = {
    callback: (entries: Array<{ target?: unknown; borderBoxSize?: Array<{ inlineSize: number; blockSize: number }> }>) => void;
    observed: unknown[];
    disconnected: boolean;
  };
  const observers: FakeObserver[] = [];
  class FakeResizeObserver {
    private state: FakeObserver;
    constructor(callback: FakeObserver['callback']) {
      this.state = { callback, observed: [], disconnected: false };
      observers.push(this.state);
    }
    observe(target: unknown) { this.state.observed.push(target); }
    disconnect() { this.state.disconnected = true; }
  }
  vi.stubGlobal('ResizeObserver', FakeResizeObserver);

  let rect1 = { width: 480, height: 270 };
  const getRect1 = vi.fn(() => rect1);
  const el1 = { getBoundingClientRect: getRect1 };
  let rect2 = { width: 960, height: 540 };
  const getRect2 = vi.fn(() => rect2);
  const el2 = { getBoundingClientRect: getRect2 };
  let activeEl: unknown = el1;
  const doc = Object.assign(new EventTarget(), {
    hidden: false,
    querySelector: vi.fn(() => activeEl),
  });
  vi.stubGlobal('document', doc);

  try {
    setState(s => ({ ...s, connected: true, devices: { ...s.devices, video: source }, frame: null }));
    const stop = startLivePreview('monitor', source);
    // 连续 4 次轮询：尺寸不变时只调用一次 getBoundingClientRect
    await vi.advanceTimersByTimeAsync(0);
    await vi.advanceTimersByTimeAsync(34);
    await vi.advanceTimersByTimeAsync(34);
    await vi.advanceTimersByTimeAsync(34);
    expect(fetchFrame).toHaveBeenCalledTimes(4);
    expect(getRect1).toHaveBeenCalledTimes(1);
    expect(new URL(String(fetchFrame.mock.lastCall![0])).searchParams.get('maxEdge')).toBe('480');

    // 通过 borderBoxSize 触发 resize：不额外调用 getBoundingClientRect，取档随之变化
    observers[0].callback([{ target: el1, borderBoxSize: [{ inlineSize: 700, blockSize: 394 }] }]);
    await vi.advanceTimersByTimeAsync(34);
    expect(getRect1).toHaveBeenCalledTimes(1);
    expect(new URL(String(fetchFrame.mock.lastCall![0])).searchParams.get('maxEdge')).toBe('800');

    // 无 borderBoxSize 的 ResizeObserver 回调：退回在回调里重测一次
    rect1 = { width: 900, height: 506 };
    observers[0].callback([{ target: el1 }]);
    await vi.advanceTimersByTimeAsync(34);
    expect(getRect1).toHaveBeenCalledTimes(2);
    expect(new URL(String(fetchFrame.mock.lastCall![0])).searchParams.get('maxEdge')).toBe('960');

    // 元素被替换时断开旧观察器并对新元素重建缓存
    activeEl = el2;
    await vi.advanceTimersByTimeAsync(34);
    await vi.advanceTimersByTimeAsync(34);
    expect(observers[0].disconnected).toBe(true);
    expect(observers).toHaveLength(2);
    expect(getRect2).toHaveBeenCalledTimes(1);
    expect(new URL(String(fetchFrame.mock.lastCall![0])).searchParams.get('maxEdge')).toBe('960');

    // 停止预览后断开当前观察器
    stop?.();
    expect(observers[1].disconnected).toBe(true);

    // 运行环境没有 ResizeObserver 时退回直接测量，每次读取反映最新尺寸
    vi.stubGlobal('ResizeObserver', undefined);
    rect2 = { width: 500, height: 281 };
    expect(measurePreviewSurface('monitor')).toEqual({ width: 500, height: 281 });
    rect2 = { width: 1100, height: 618 };
    expect(measurePreviewSurface('monitor')).toEqual({ width: 1100, height: 618 });
    expect(getRect2).toHaveBeenCalledTimes(3);
  } finally {
    stopBackend();
    setState(() => initial);
    vi.unstubAllGlobals();
    vi.useRealTimers();
  }
});
