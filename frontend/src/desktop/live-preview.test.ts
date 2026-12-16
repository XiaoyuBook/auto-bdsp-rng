import { expect, it, vi } from 'vitest';
import { editSession, liveFrameIdentity, pollVisiblePreview, startLivePreview } from './live-preview';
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
