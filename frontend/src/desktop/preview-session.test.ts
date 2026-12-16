import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { connectBackend, getState, setState } from '../store';
import { mainPreviewSurface, startLivePreview } from './live-preview';
import type { Backend, VideoState } from '../contract/types';

const video: VideoState = {
  status: 'connected', sourceId: '7', sourceWidth: 1920, sourceHeight: 1080,
  previewUrl: 'http://bdsp-preview.localhost/live/7',
};
const original = getState();
let stop: (() => void) | undefined;

function jpeg(seq: string) {
  return new Response(new Uint8Array([1]), { headers: {
    'X-Frame-Key': '17', 'X-Frame-Seq': seq, 'X-Stream-Gen': '7', 'X-Source-Width': '1920', 'X-Source-Height': '1080',
  } });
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

    stop = startLivePreview(mainPreviewSurface('static', false), video);
    await vi.advanceTimersByTimeAsync(1000);
    expect(fetchFrame).not.toHaveBeenCalled();
    expect(vi.getTimerCount()).toBe(0);

    stop = startLivePreview(mainPreviewSurface('static', true), video);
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
    stop = startLivePreview(mainPreviewSurface('static', false), video);
    const atCollapse = fetchFrame.mock.calls.length;
    await vi.advanceTimersByTimeAsync(1000);
    expect(fetchFrame).toHaveBeenCalledTimes(atCollapse);
    expect(vi.getTimerCount()).toBe(0);
    expect(revoke).toHaveBeenCalledWith('blob:first');
    expect(getState().frame).toBeNull();

    fetchFrame.mockResolvedValueOnce(jpeg('9007199254741049'));
    stop = startLivePreview(mainPreviewSurface('static', true), video);
    await vi.advanceTimersByTimeAsync(0);
    expect(requestUrl(atCollapse).searchParams.has('after')).toBe(false);
    expect(getState().frame?.frameSequence).toBe('9007199254741049');
  });

  it.each(['ocr', 'label'] as const)('收起监看栏时，%s 页的大画布仍请求实时帧', async page => {
    const fetchFrame = vi.fn<typeof fetch>().mockResolvedValue(new Response(null, { status: 204 }));
    vi.stubGlobal('fetch', fetchFrame);
    const request = vi.fn(async () => ({ sessionId: '9' }));
    const disconnect = connectBackend({ request, subscribe: () => () => {} } as Backend);
    try {
      expect(mainPreviewSurface(page, false)).toBe(page);
      stop = startLivePreview(mainPreviewSurface(page, false), video);
      await vi.advanceTimersByTimeAsync(0);
      expect(request).toHaveBeenCalledWith('devices.beginFrameEdit', { sourceId: '7' });
      expect(fetchFrame).toHaveBeenCalledTimes(1);
      expect(new URL(String(fetchFrame.mock.calls[0][0])).searchParams.get('sessionId')).toBe('9');
      stop?.();
      await vi.advanceTimersByTimeAsync(0);
      expect(request).toHaveBeenLastCalledWith('devices.endFrameEdit', { sessionId: '9' });
    } finally { disconnect(); }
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
    stop = startLivePreview('preview', video);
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
    stop = startLivePreview('monitor', video);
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

  it('SPEC-27：申请尚未返回即切页，迟到的会话先回收，下一页静止首帧重新申请', async () => {
    let begin!: (result: { sessionId: string }) => void;
    const request = vi.fn(async (name: string) => {
      if (name === 'devices.beginFrameEdit') {
        if (request.mock.calls.length === 1) return new Promise(resolve => { begin = resolve; });
        return { sessionId: '2' };
      }
      return;
    });
    const disconnect = connectBackend({ request, subscribe: () => () => {} } as Backend);
    const fetchFrame = vi.fn<typeof fetch>().mockResolvedValueOnce(jpeg('1'));
    vi.stubGlobal('fetch', fetchFrame);
    try {
      stop = startLivePreview('label', video);
      await vi.advanceTimersByTimeAsync(0);
      stop?.();
      stop = startLivePreview('ocr', video);
      await vi.advanceTimersByTimeAsync(0);
      expect(fetchFrame).not.toHaveBeenCalled();
      expect(request).toHaveBeenCalledOnce();
      begin({ sessionId: '1' });
      await vi.advanceTimersByTimeAsync(0);
      expect(request.mock.calls).toEqual([
        ['devices.beginFrameEdit', { sourceId: '7' }],
        ['devices.endFrameEdit', { sessionId: '1' }],
        ['devices.beginFrameEdit', { sourceId: '7' }],
      ]);
      expect(fetchFrame).toHaveBeenCalledOnce();
      expect(String(fetchFrame.mock.calls[0][0])).toBe(`${video.previewUrl}?sessionId=2&requestId=1&keep=`);
      expect(getState().frame?.frameId).toBe('17');
    } finally { disconnect(); }
  });

  it('请求失败退避，丢弃错误代数，读取 JPEG 期间断开不接纳迟到的原图', async () => {
    const stale = jpeg('2');
    stale.headers.set('X-Stream-Gen', '8');
    const pending = jpeg('3');
    let finish!: (blob: Blob) => void;
    const read = vi.spyOn(pending, 'blob').mockImplementation(() => new Promise(resolve => { finish = resolve; }));
    const fetchFrame = vi.fn<typeof fetch>()
      .mockResolvedValueOnce(new Response(null, { status: 503 }))
      .mockRejectedValueOnce(new Error('请求失败'))
      .mockResolvedValueOnce(stale)
      .mockResolvedValueOnce(pending);
    vi.stubGlobal('fetch', fetchFrame);
    const create = vi.spyOn(URL, 'createObjectURL');
    stop = startLivePreview('monitor', video);
    for (let count = 1; count <= 3; count++) {
      await vi.advanceTimersByTimeAsync(249);
      expect(fetchFrame).toHaveBeenCalledTimes(count);
      await vi.advanceTimersByTimeAsync(1);
    }
    expect(read).toHaveBeenCalledOnce();
    setState(s => ({ devices: { ...s.devices, video: { status: 'disconnected' } } }));
    finish(new Blob());
    await vi.advanceTimersByTimeAsync(0);
    expect(create).not.toHaveBeenCalled();
    expect(getState().frame).toBeNull();
    expect(vi.getTimerCount()).toBe(0);
  });
});
