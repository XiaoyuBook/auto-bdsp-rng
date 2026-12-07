import { expect, it, vi } from 'vitest';
import { liveFrameIdentity, pollVisiblePreview } from './live-preview';
import { frameIdentity } from '../lib/frames';

it('预览解析独立的帧号和顺序号，OCR 请求传递完整 u64 字符串', () => {
  const headers = new Headers({ 'X-Frame-Key': '18446744073709551612', 'X-Frame-Seq': '9007199254740993' });
  const identity = liveFrameIdentity(headers)!;
  expect(identity).toEqual({ frameId: '18446744073709551612', frameSequence: '9007199254740993' });
  const frame = { ...identity, sourceId: '8', sourceWidth: 2, sourceHeight: 2, ts: 0, url: 'blob:fixture' };
  expect(frameIdentity(frame)).toEqual({ frameId: '18446744073709551612', sourceId: '8' });
  headers.set('X-Frame-Key', '18446744073709551616');
  expect(liveFrameIdentity(headers)).toBeNull();
  headers.delete('X-Frame-Key');
  expect(liveFrameIdentity(headers)).toBeNull();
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
