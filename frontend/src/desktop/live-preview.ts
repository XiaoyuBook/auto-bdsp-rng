import { useLayoutEffect } from 'react';
import { api, getState, setState, toast, useStore, type Page } from '../store';
import type { VideoState } from '../contract/types';
import { FrameEdit } from '../lib/frame-edit';
import { errorText } from '../lib/frames';
import { isTauri } from './backend';
import { isTauriLiveUrl } from './preview';

/** 帧号、序号和代数都是独立的 u64。WGC 同代也会变尺寸，选框坐标必须对应这张原图。 */
export function liveFrameIdentity(headers: Headers, sourceId: string) {
  const frameId = headers.get('X-Frame-Key');
  const frameSequence = headers.get('X-Frame-Seq');
  const width = headers.get('X-Source-Width');
  const height = headers.get('X-Source-Height');
  const valid = (value: string | null): value is string => value !== null
    && /^[1-9]\d{0,19}$/.test(value) && BigInt(value) <= 0xffffffffffffffffn;
  if (!valid(frameId) || !valid(frameSequence) || !valid(sourceId) || headers.get('X-Stream-Gen') !== sourceId
    || !valid(width) || !valid(height) || Number(width) > 0xffffffff || Number(height) > 0xffffffff) return null;
  return { frameId, frameSequence, sourceId, sourceWidth: Number(width), sourceHeight: Number(height) };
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
    } catch (error) {
      // 首帧未就绪或临时请求错误时退避，避免空转。
      if (!abort.signal.aborted) console.warn('实时预览取图失败，将重试', error);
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

type PreviewSurface = 'ocr' | 'label' | 'monitor' | 'preview' | null;

/** 实时预览支持的 JPEG 最长边档位（像素，升序），与后端 video_hub 一致。 */
export const PREVIEW_MAX_EDGE_TIERS = [480, 640, 800, 960, 1280] as const;
export type PreviewMaxEdge = (typeof PREVIEW_MAX_EDGE_TIERS)[number];

/** 将画布 CSS 尺寸乘以设备像素比后的最长边向上取整到固定档位，超过 1280 按 1280；无效尺寸返回 undefined。 */
export function previewMaxEdgeForSize(
  width: number,
  height: number,
  dpr = typeof window !== 'undefined' && Number.isFinite(window.devicePixelRatio) && window.devicePixelRatio > 0
    ? window.devicePixelRatio
    : 1,
): PreviewMaxEdge | undefined {
  if (!Number.isFinite(width) || !Number.isFinite(height) || width <= 0 || height <= 0) return undefined;
  const scale = Number.isFinite(dpr) && dpr > 0 ? dpr : 1;
  const edge = Math.max(width, height) * scale;
  for (const tier of PREVIEW_MAX_EDGE_TIERS) {
    if (edge <= tier) return tier;
  }
  return PREVIEW_MAX_EDGE_TIERS[PREVIEW_MAX_EDGE_TIERS.length - 1];
}

type PreviewSurfaceSize = { width: number; height: number };

type PreviewSurfaceCacheEntry = {
  el: Element;
  size: PreviewSurfaceSize | undefined;
  observer: ResizeObserver;
};

// 仅作性能缓存（R.1 例外）：按预览面由本模块唯一写入，元素替换、移除或预览停止时断开并作废。
const surfaceSizeCache = new Map<'monitor' | 'preview', PreviewSurfaceCacheEntry>();

function normalizeSurfaceSize(width: number, height: number): PreviewSurfaceSize | undefined {
  if (!Number.isFinite(width) || !Number.isFinite(height) || width <= 0 || height <= 0) {
    return undefined;
  }
  return { width, height };
}

function readElementSize(el: Element): PreviewSurfaceSize | undefined {
  if (typeof el.getBoundingClientRect !== 'function') return undefined;
  const rect = el.getBoundingClientRect();
  return normalizeSurfaceSize(rect.width, rect.height);
}

/** 优先读取 ResizeObserverEntry.borderBoxSize；未提供时返回 null，由调用方回退到 getBoundingClientRect。 */
function readBorderBoxSize(entry: ResizeObserverEntry): PreviewSurfaceSize | undefined | null {
  const raw = entry.borderBoxSize as ResizeObserverSize | readonly ResizeObserverSize[] | undefined;
  const box = Array.isArray(raw) ? raw[0] : raw;
  if (!box || typeof box.inlineSize !== 'number' || typeof box.blockSize !== 'number') return null;
  return normalizeSurfaceSize(box.inlineSize, box.blockSize);
}

function clearSurfaceSizeCache(surface: PreviewSurface) {
  if (surface !== 'monitor' && surface !== 'preview') return;
  const cached = surfaceSizeCache.get(surface);
  if (!cached) return;
  cached.observer.disconnect();
  surfaceSizeCache.delete(surface);
}

/** 读取当前非编辑实时预览容器的 CSS 尺寸（像素）。支持 ResizeObserver 时按元素缓存，无法获取或尺寸为 0 时返回 undefined。 */
export function measurePreviewSurface(surface: PreviewSurface): PreviewSurfaceSize | undefined {
  if (surface !== 'monitor' && surface !== 'preview') return undefined;
  if (typeof document === 'undefined' || typeof document.querySelector !== 'function') {
    clearSurfaceSizeCache(surface);
    return undefined;
  }
  const el = surface === 'monitor'
    ? (document.querySelector('.mon-video .stage') ?? document.querySelector('.mon-video'))
    : document.querySelector('.stage');
  if (!el || typeof el.getBoundingClientRect !== 'function') {
    clearSurfaceSizeCache(surface);
    return undefined;
  }
  if (typeof ResizeObserver !== 'function') {
    clearSurfaceSizeCache(surface);
    return readElementSize(el);
  }
  const existing = surfaceSizeCache.get(surface);
  if (existing && existing.el === el) return existing.size;
  clearSurfaceSizeCache(surface);
  const entry: PreviewSurfaceCacheEntry = {
    el,
    size: readElementSize(el),
    observer: null as unknown as ResizeObserver,
  };
  const observer = new ResizeObserver((entries) => {
    const matched = entries.find((item) => item.target === el) ?? entries[entries.length - 1];
    if (!matched) return;
    const fromBox = readBorderBoxSize(matched);
    entry.size = fromBox === null ? readElementSize(el) : fromBox;
  });
  entry.observer = observer;
  surfaceSizeCache.set(surface, entry);
  observer.observe(el);
  return entry.size;
}

/** 主窗口同一时刻只有一个实时画布，切换编辑页也需要重新取得受保护的首帧。 */
export function mainPreviewSurface(page: Page, monitorOpen: boolean): PreviewSurface {
  if (page === 'ocr' || page === 'label') return page;
  return monitorOpen ? 'monitor' : null;
}

const pendingIdleEnds = new WeakMap<object, Promise<void>>();

// SPEC-27/30：同窗新会话立即建立，旧会话等自己的业务引用落定后再结束。
export function editSession(sourceId: string) {
  const backend = api();
  const frames = new FrameEdit();
  let opening: Promise<{ sessionId: string } | undefined> | undefined;
  let requestId = 0n;
  let closed = false;
  return {
    frames,
    async prepare(url: URL) {
      if (!opening) {
        if (closed) return;
        const pendingIdleEnd = pendingIdleEnds.get(backend) ?? Promise.resolve();
        opening = (async () => {
          await pendingIdleEnd;
          // SPEC-27：关闭发生在旧会话结束回执期间时，不创建没有实际用途的后端会话。
          if (closed) return undefined;
          return backend.request('devices.beginFrameEdit', { sourceId });
        })();
      }
      const session = await opening.catch(error => {
        opening = undefined;
        throw error; // 沿用预览轮询的失败退避，下次重新申请。
      });
      if (!session || closed) return;
      const { sessionId } = session;
      url.searchParams.set('sessionId', sessionId);
      url.searchParams.set('requestId', String(++requestId));
      // 保留清单只含十进制帧号，用协议约定的字面逗号分隔。
      url.search += `&keep=${frames.keep()}`;
    },
    close() {
      if (closed) return;
      closed = true;
      const idle = frames.close();
      const session = opening;
      if (!session) return;
      const end = async () => {
        let identity: { sessionId: string } | undefined;
        try {
          identity = await session;
        } catch {
          // SPEC-27：会话尚未建立时没有可结束的后端资源，begin 的失败交给预览轮询退避。
          return;
        }
        if (!identity) return;
        if (idle) await idle;
        try {
          await backend.request('devices.endFrameEdit', identity);
        } catch (error) {
          const code = (error as { code?: string } | undefined)?.code;
          if (code === 'FRAME_EXPIRED' || code === 'SHUTTING_DOWN'
            || errorText(error) === 'FRAME_EXPIRED' || errorText(error) === 'SHUTTING_DOWN') return;
          toast(`无法结束画面编辑：${errorText(error)}`, 'error');
        }
      };
      if (idle) {
        // SPEC-27：有在途业务引用的旧会话不得阻塞新页首帧。
        void end();
      } else {
        // SPEC-27：空闲旧会话必须等 endFrameEdit 回执后，新会话才可进入后端。
        const pendingIdleEnd = pendingIdleEnds.get(backend) ?? Promise.resolve();
        pendingIdleEnds.set(backend, pendingIdleEnd.then(end, end));
      }
    },
  };
}

/** 为一个可见画布订阅 /live，返回取消函数。未连接或画布收起时不创建请求和定时器。 */
export function startLivePreview(surface: PreviewSurface, video: VideoState) {
  const { status, sourceId, previewUrl } = video;
  if (!surface || status !== 'connected' || !isTauriLiveUrl(previewUrl) || !sourceId) return;
  const edit = surface === 'ocr' || surface === 'label' ? editSession(sourceId) : undefined;
  if (edit && getState().frame) setState(() => ({ frame: null }));
  let shownUrl: string | undefined;
  const clear = () => {
    clearSurfaceSizeCache(surface);
    edit?.close();
    if (!shownUrl) return;
    if (getState().frame?.url === shownUrl) setState(() => ({ frame: null }));
    URL.revokeObjectURL(shownUrl);
    shownUrl = undefined;
  };
  const stop = pollVisiblePreview(async (signal) => {
    const expired = () => {
      const current = getState().devices.video;
      return signal.aborted || current.status !== 'connected' || current.sourceId !== sourceId || current.previewUrl !== previewUrl;
    };
    const current = getState().frame;
    if (!current && shownUrl) edit?.frames.clear();
    const after = current && current.url === shownUrl && (!edit || edit.frames.candidate === current)
      ? current.frameSequence : undefined;
    const url = new URL(previewUrl);
    if (after !== undefined) url.searchParams.set('after', after);
    if (edit) {
      await edit.prepare(url);
    } else {
      const size = measurePreviewSurface(surface);
      const maxEdge = size ? previewMaxEdgeForSize(size.width, size.height) : undefined;
      if (maxEdge !== undefined) url.searchParams.set('maxEdge', String(maxEdge));
    }
    if (expired()) { clear(); return 'expired'; }
    const response = await fetch(url, { signal });
    if (expired() || response.status === 409) { clear(); return 'expired'; }
    if (response.status === 204) return 'ready';
    if (response.status !== 200) return 'retry';
    const identity = liveFrameIdentity(response.headers, sourceId);
    if (!identity) return 'retry';
    // SPEC-27/30：慢解码仍继续轮询和确认。丢弃的响应不能推进游标，否则静止后取不回最后一张。
    if (edit?.frames.decoding || (after !== undefined && BigInt(after) >= BigInt(identity.frameSequence))) return 'ready';
    const blob = await response.blob();
    if (expired()) { clear(); return 'expired'; }
    if (!document.hidden) {
      const oldUrl = shownUrl;
      const frame = { ...identity, ts: Date.now(), url: URL.createObjectURL(blob) };
      shownUrl = frame.url;
      edit?.frames.accept(frame);
      setState(() => ({ frame }));
      if (oldUrl) URL.revokeObjectURL(oldUrl);
    }
    return 'ready';
  });
  return () => { stop(); clear(); };
}

export function useTauriPreview(surface: PreviewSurface) {
  const { status, sourceId, previewUrl } = useStore(s => s.devices.video);
  useLayoutEffect(() => {
    if (isTauri) return startLivePreview(surface, { status, sourceId, previewUrl });
  }, [surface, status, sourceId, previewUrl]);
}
