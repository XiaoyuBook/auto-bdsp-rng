import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { getState, setState } from '../store';
import { mainPreviewSurface, startLivePreview } from './live-preview';
import type { VideoState } from '../contract/types';

const video: VideoState = {
  status: 'connected', sourceId: '7', sourceWidth: 1920, sourceHeight: 1080,
  previewUrl: 'http://bdsp-preview.localhost/live/7',
};
const original = getState();
let stop: (() => void) | undefined;

function jpeg(seq: string) {
  return new Response(new Uint8Array([1]), { headers: { 'X-Frame-Key': '17', 'X-Frame-Seq': seq } });
}

describe('仅打开视频源的实时预览', () => {
  beforeEach(() => {
    vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'performance'] });
    vi.stubGlobal('document', Object.assign(new EventTarget(), { hidden: false }));
    vi.stubGlobal('window', globalThis);
    setState(s => ({ devices: { ...s.devices, video }, frame: null }));
  });
  afterEach(() => {
    stop?.();
    stop = undefined;
    setState(() => original);
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
    vi.useRealTimers();
  });

  it('可见监看栏按 30 FPS 节奏取图，同帧只创建一份 URL，收起即停止，重新展开从最新帧开始', async () => {
    // 帧号和显示序号是独立的 u64。使用超出 JS 安全整数的序号检查 after 原样传回。
    const seq = '9007199254740993';
    const unchanged = new Response(null, { status: 204 });
    const readBody = vi.spyOn(unchanged, 'blob');
    const fetchFrame = vi.fn<typeof fetch>().mockResolvedValueOnce(jpeg(seq)).mockResolvedValue(unchanged);
    vi.stubGlobal('fetch', fetchFrame);
    const createUrl = vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:first');
    const revoke = vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {});
    const requestUrl = (index: number) => new URL(String(fetchFrame.mock.calls[index][0]));

    stop = startLivePreview(mainPreviewSurface('static', false) !== null, video);
    await vi.advanceTimersByTimeAsync(1000);
    expect(fetchFrame).not.toHaveBeenCalled();
    expect(vi.getTimerCount()).toBe(0);

    stop = startLivePreview(mainPreviewSurface('static', true) !== null, video);
    await vi.advanceTimersByTimeAsync(0);
    const first = getState().frame;
    expect(first).toMatchObject({ sourceId: '7', frameId: '17', frameSequence: seq, sourceWidth: 1920, sourceHeight: 1080 });
    // 1 秒虚拟时钟内约 30 次请求，容许首帧和整数毫秒定时器产生 1 次边界差。
    await vi.advanceTimersByTimeAsync(1000);
    expect(fetchFrame.mock.calls.length).toBeGreaterThanOrEqual(30);
    expect(fetchFrame.mock.calls.length).toBeLessThanOrEqual(31);
    expect(requestUrl(0).searchParams.has('after')).toBe(false);
    for (let i = 1; i < fetchFrame.mock.calls.length; i++) expect(requestUrl(i).searchParams.get('after')).toBe(seq);
    expect(readBody).not.toHaveBeenCalled();
    expect(createUrl).toHaveBeenCalledTimes(1);
    expect(getState().frame).toBe(first);

    stop?.();
    stop = startLivePreview(mainPreviewSurface('static', false) !== null, video);
    const atCollapse = fetchFrame.mock.calls.length;
    await vi.advanceTimersByTimeAsync(1000);
    expect(fetchFrame).toHaveBeenCalledTimes(atCollapse);
    expect(vi.getTimerCount()).toBe(0);
    expect(revoke).toHaveBeenCalledWith('blob:first');
    expect(getState().frame).toBeNull();

    fetchFrame.mockResolvedValueOnce(jpeg('9007199254741049'));
    stop = startLivePreview(mainPreviewSurface('static', true) !== null, video);
    await vi.advanceTimersByTimeAsync(0);
    expect(requestUrl(atCollapse).searchParams.has('after')).toBe(false);
    expect(getState().frame?.frameSequence).toBe('9007199254741049');
  });

  it.each(['ocr', 'label'] as const)('收起监看栏时，%s 页的大画布仍请求实时帧', async page => {
    const fetchFrame = vi.fn<typeof fetch>().mockResolvedValue(new Response(null, { status: 204 }));
    vi.stubGlobal('fetch', fetchFrame);
    expect(mainPreviewSurface(page, false)).toBe('page');
    stop = startLivePreview(mainPreviewSurface(page, false) !== null, video);
    await vi.advanceTimersByTimeAsync(0);
    expect(fetchFrame).toHaveBeenCalledTimes(1);
  });

  it('独立预览隐藏恢复 20 次，同帧保留画面，新图替换旧 URL，换代和卸载回收资源', async () => {
    const fetchFrame = vi.fn<typeof fetch>().mockResolvedValueOnce(jpeg('1'));
    vi.stubGlobal('fetch', fetchFrame);
    const create = vi.spyOn(URL, 'createObjectURL');
    const revoke = vi.spyOn(URL, 'revokeObjectURL');
    const add = vi.spyOn(document, 'addEventListener');
    const remove = vi.spyOn(document, 'removeEventListener');
    const setHidden = (hidden: boolean) => {
      Object.assign(document, { hidden });
      document.dispatchEvent(new Event('visibilitychange'));
    };
    stop = startLivePreview(true, video);
    await vi.advanceTimersByTimeAsync(0);
    for (let cycle = 1; cycle <= 20; cycle++) {
      const previous = getState().frame!;
      const requests = fetchFrame.mock.calls.length;
      setHidden(true);
      expect(vi.getTimerCount()).toBe(0);
      await vi.advanceTimersByTimeAsync(1000);
      expect(fetchFrame).toHaveBeenCalledTimes(requests);
      // 恢复时最新序号可能未变，204 需要沿用隐藏前的图像和原帧身份。
      fetchFrame.mockResolvedValueOnce(new Response(null, { status: 204 }));
      setHidden(false);
      await vi.advanceTimersByTimeAsync(0);
      const url = new URL(String(fetchFrame.mock.lastCall![0]));
      expect(url.searchParams.get('after')).toBe(previous.frameSequence);
      expect(getState().frame).toBe(previous);
      expect(revoke).not.toHaveBeenCalledWith(previous.url);

      fetchFrame.mockResolvedValueOnce(jpeg(String(cycle + 1)));
      await vi.advanceTimersToNextTimerAsync();
      expect(getState().frame?.frameSequence).toBe(String(cycle + 1));
      expect(revoke).toHaveBeenLastCalledWith(previous.url);
      expect(create.mock.calls.length - revoke.mock.calls.length).toBe(1);
      expect(vi.getTimerCount()).toBe(1);
    }
    fetchFrame.mockResolvedValueOnce(new Response(null, { status: 409 }));
    await vi.advanceTimersToNextTimerAsync();
    expect(getState().frame).toBeNull();
    expect(vi.getTimerCount()).toBe(0);
    stop?.();
    stop = undefined;
    expect(revoke.mock.calls.map(([url]) => url)).toEqual(create.mock.results.map(result => result.value));
    expect(add).toHaveBeenCalledOnce();
    expect(remove).toHaveBeenCalledOnce();
    expect(remove).toHaveBeenCalledWith('visibilitychange', add.mock.calls[0][1]);
  });

  it('收起时取消在途请求，迟到的旧帧不会占用显示资源或重启轮询', async () => {
    let resolve!: (response: Response) => void;
    const fetchFrame = vi.fn<typeof fetch>(() => new Promise(r => { resolve = r; }));
    vi.stubGlobal('fetch', fetchFrame);
    const createUrl = vi.spyOn(URL, 'createObjectURL');
    stop = startLivePreview(true, video);
    const signal = fetchFrame.mock.calls[0][1]?.signal;
    stop?.();
    expect(signal?.aborted).toBe(true);
    resolve(jpeg('8'));
    await vi.advanceTimersByTimeAsync(1000);
    expect(createUrl).not.toHaveBeenCalled();
    expect(getState().frame).toBeNull();
    expect(fetchFrame).toHaveBeenCalledTimes(1);
    expect(vi.getTimerCount()).toBe(0);
  });
});
