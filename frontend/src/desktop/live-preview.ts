import { useEffect } from 'react';
import { getState, setState, useStore, type Page } from '../store';
import type { VideoState } from '../contract/types';
import { isTauri } from './backend';
import { isTauriLiveUrl } from './preview';

/** 帧号用于定格，序号只用于显示顺序，两者均可能超出 JS 的安全整数范围。 */
export function liveFrameIdentity(headers: Headers) {
  const frameId = headers.get('X-Frame-Key');
  const frameSequence = headers.get('X-Frame-Seq');
  const valid = (value: string | null): value is string => value !== null
    && /^\d{1,20}$/.test(value) && BigInt(value) <= 0xffffffffffffffffn;
  return valid(frameId) && valid(frameSequence) ? { frameId, frameSequence } : null;
}

/** 单窗口最多一个在途请求。30 FPS 周期从请求开始计时，隐藏时停表，可见时立即取最新帧。 */
export function pollVisiblePreview(read: (signal: AbortSignal) => Promise<'ready' | 'retry' | 'expired'>) {
  const abort = new AbortController();
  let timer: number | undefined;
  let busy = false;
  const refresh = async () => {
    if (abort.signal.aborted || document.hidden || busy) return;
    busy = true;
    const started = performance.now();
    let delay = 250;
    try {
      const result = await read(abort.signal);
      if (result === 'expired') abort.abort(); // 旧地址已失效，只能由新代数重新启用。
      if (result === 'ready') delay = Math.max(0, 1000 / 30 - (performance.now() - started));
    } catch {
      // 首帧未就绪或临时请求错误时退避，避免空转。
    } finally {
      busy = false;
      if (!abort.signal.aborted && !document.hidden) timer = window.setTimeout(refresh, delay);
    }
  };
  const onVisibility = () => {
    window.clearTimeout(timer);
    void refresh();
  };
  document.addEventListener('visibilitychange', onVisibility);
  void refresh();
  return () => {
    abort.abort();
    window.clearTimeout(timer);
    document.removeEventListener('visibilitychange', onVisibility);
  };
}

/** 主窗口同一时刻只有一个实时画布，OCR 和搜图标签优先使用页面画布。 */
export function mainPreviewSurface(page: Page, monitorOpen: boolean): 'page' | 'monitor' | null {
  if (page === 'ocr' || page === 'label') return 'page';
  return monitorOpen ? 'monitor' : null;
}

/** 为一个可见画布订阅 /live，返回取消函数。未连接或画布收起时不创建请求和定时器。 */
export function startLivePreview(enabled: boolean, video: VideoState) {
  const { status, sourceId, sourceWidth, sourceHeight, previewUrl } = video;
  if (!enabled || status !== 'connected' || !isTauriLiveUrl(previewUrl) || !sourceId || !sourceWidth || !sourceHeight) return;
  let shownUrl: string | undefined;
  const clear = () => {
    if (!shownUrl) return;
    if (getState().frame?.url === shownUrl) setState(() => ({ frame: null }));
    URL.revokeObjectURL(shownUrl);
    shownUrl = undefined;
  };
  const stop = pollVisiblePreview(async (signal) => {
    const current = getState().frame;
    const after = current?.sourceId === sourceId ? current.frameSequence : undefined;
    const url = new URL(previewUrl);
    if (after !== undefined) url.searchParams.set('after', after);
    const response = await fetch(url, { signal });
    if (signal.aborted) return 'expired';
    if (response.status === 409) { clear(); return 'expired'; }
    if (response.status === 204) return 'ready';
    if (!response.ok) return 'retry';
    const identity = liveFrameIdentity(response.headers);
    if (!identity) return 'retry';
    if (after !== undefined && BigInt(after) >= BigInt(identity.frameSequence)) return 'ready';
    const blob = await response.blob();
    const state = getState();
    if (signal.aborted || state.devices.video.sourceId !== sourceId || state.devices.video.previewUrl !== previewUrl) return 'expired';
    if (!document.hidden) {
      const oldUrl = shownUrl;
      const url = URL.createObjectURL(blob);
      shownUrl = url;
      setState(() => ({ frame: { ...identity, sourceId, sourceWidth, sourceHeight, ts: Date.now(), url } }));
      if (oldUrl) URL.revokeObjectURL(oldUrl);
    }
    return 'ready';
  });
  return () => { stop(); clear(); };
}

export function useTauriPreview(enabled: boolean) {
  const { status, sourceId, sourceWidth, sourceHeight, previewUrl } = useStore(s => s.devices.video);
  useEffect(() => {
    if (isTauri) return startLivePreview(enabled, { status, sourceId, sourceWidth, sourceHeight, previewUrl });
  }, [enabled, status, sourceId, sourceWidth, sourceHeight, previewUrl]);
}
