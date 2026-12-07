import { forwardRef, useCallback, useEffect, useImperativeHandle, useRef, useState } from 'react';
import type { PreviewFrame, Rect } from '../contract/types';
import { isTauriLiveUrl } from '../desktop/preview';
import { clampPan, fitContain, hitHandle, moveRect, rectFromPoints, rectToScreen, resizeRect, toSource, zoomAt, type Handle, type Pt, type View } from '../lib/geometry';

export interface StageRect {
  id: string;
  rect: Rect;
  color: string;
  label?: string;
  dashed?: boolean;
  fill?: string;
  editable?: boolean;
  thin?: boolean;
}

export interface StageHandle {
  fit(): void;
  zoomTo(rect: Rect, pad?: number): void;
  zoomBy(f: number): void;
  view(): View | null;
  displayedFrame(): PreviewFrame | null;
  /** 返回源像素在当前视图中的屏幕位置（测试/验收用） */
  screenOf(p: Pt): Pt | null;
}

interface Props {
  frame: PreviewFrame | null;
  /** 原生 MJPEG 实时预览流地址；传入时在未定格/未拖拽状态下优先显示原生流畅流 */
  streamUrl?: string;
  /** 源画面分辨率（首帧 PNG 到达前也可用于适配与流定位） */
  sourceWidth?: number;
  sourceHeight?: number;
  rects: StageRect[];
  /** 允许在空白处拖出新的矩形（替换 editable 矩形） */
  drawable?: boolean;
  onRectChange?: (id: string, r: Rect, final: boolean, frame: PreviewFrame) => void;
  onRectStart?: (frame: PreviewFrame) => void;
  onRectCancel?: (sourceLost?: boolean) => void;
  onCursor?: (p: Pt | null) => void;
  onViewChange?: (v: View, fit: boolean) => void;
  /** 交互启用：查看模式只支持缩放平移 */
  interactive?: boolean;
  dim?: boolean;
  children?: React.ReactNode;
  className?: string;
  ariaLabel?: string;
}

type DecodedFrame = { frame: PreviewFrame; image: HTMLImageElement };

const CURSORS: Record<string, string> = { n: 'ns-resize', s: 'ns-resize', e: 'ew-resize', w: 'ew-resize', ne: 'nesw-resize', sw: 'nesw-resize', nw: 'nwse-resize', se: 'nwse-resize', move: 'move' };
let nextStreamInstance = 1;

export const VideoStage = forwardRef<StageHandle, Props>(function VideoStage(
  { frame, streamUrl: previewUrl, sourceWidth, sourceHeight, rects, drawable, onRectChange, onRectStart, onRectCancel, onCursor, onViewChange, interactive = true, dim, children, className, ariaLabel },
  ref,
) {
  // Tauri 的 JPEG 由窗口统一轮询并通过 frame 传入。这里继续处理 Electron 的连续流。
  const streamUrl = isTauriLiveUrl(previewUrl) ? undefined : previewUrl;
  const wrap = useRef<HTMLDivElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const streamImg = useRef<HTMLImageElement>(null);
  const instanceId = useRef(nextStreamInstance++);
  const streamReadyRef = useRef(false);
  const [streamReady, setStreamReady] = useState(false);
  const [streamFailed, setStreamFailed] = useState(false);
  const [retrySeq, setRetrySeq] = useState(0);
  const retryTimer = useRef<number | undefined>(undefined);
  const decoded = useRef<DecodedFrame | null>(null);
  const painted = useRef<DecodedFrame | null>(null);
  const [imgReady, setImgReady] = useState(0);
  const [size, setSize] = useState({ w: 0, h: 0 });
  const view = useRef<View | null>(null);
  const isFit = useRef(true);
  const drag = useRef<null | { kind: 'pan' | 'draw' | 'move' | 'resize'; id?: string; handle?: Handle; start: Pt; startSrc: Pt; startRect?: Rect; startView: View; pinned?: DecodedFrame }>(null);
  const hoverHandle = useRef<Handle | 'move' | null>(null);
  const [cursor, setCursor] = useState('crosshair');
  const spaceDown = useRef(false);
  const lastRects = useRef(rects);
  lastRects.current = rects;

  const sw = frame?.sourceWidth ?? sourceWidth ?? 1920;
  const sh = frame?.sourceHeight ?? sourceHeight ?? 1080;

  useEffect(() => {
    window.clearTimeout(retryTimer.current);
    streamReadyRef.current = false;
    setStreamReady(false);
    setStreamFailed(false);
    setRetrySeq(0);
  }, [streamUrl]);

  const resolvedStreamUrl = streamUrl && !streamFailed
    ? `${streamUrl}${streamUrl.includes('?') ? '&' : '?'}v=${instanceId.current}-${retrySeq}`
    : undefined;

  useEffect(() => {
    const el = streamImg.current;
    if (!el || !resolvedStreamUrl) return;
    streamReadyRef.current = false;
    setStreamReady(false);
    el.src = resolvedStreamUrl;
    return () => {
      window.clearTimeout(retryTimer.current);
      streamReadyRef.current = false;
      el.src = '';
      el.removeAttribute('src');
    };
  }, [resolvedStreamUrl]);

  const handleStreamLoad = () => {
    if (!resolvedStreamUrl) return;
    if (!streamReadyRef.current) {
      streamReadyRef.current = true;
      setStreamReady(true);
    }
  };

  const handleStreamError = () => {
    if (!resolvedStreamUrl || !streamImg.current?.getAttribute('src')) return;
    streamReadyRef.current = false;
    setStreamReady(false);
    if (retrySeq < 3) {
      window.clearTimeout(retryTimer.current);
      retryTimer.current = window.setTimeout(() => setRetrySeq((n) => n + 1), 800);
    } else {
      setStreamFailed(true);
    }
  };

  // 加载定格/回退帧（非交互视图在原生流就绪后跳过冗余 PNG 解码）
  const needStill = interactive || !resolvedStreamUrl || !streamReady || streamFailed;
  useEffect(() => {
    if (!frame) {
      decoded.current = null;
      return;
    }
    if (!needStill) return;
    if (decoded.current?.frame.url === frame.url) {
      decoded.current = { ...decoded.current, frame };
      return;
    }
    const image = new Image();
    image.onload = () => {
      decoded.current = { frame, image };
      setImgReady((n) => n + 1);
    };
    image.src = frame.url;
    return () => { image.onload = null; };
  }, [frame, needStill]);

  // 尺寸
  useEffect(() => {
    const el = wrap.current;
    if (!el) return;
    const ro = new ResizeObserver(([e]) => {
      const w = Math.round(e.contentRect.width);
      const h = Math.round(e.contentRect.height);
      setSize((old) => old.w === w && old.h === h ? old : { w, h });
    });
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  // 窗口尺寸变化：适配模式下重新适配；放大模式下保持视口中心对应的源像素不变
  useEffect(() => {
    if (!size.w || !size.h) return;
    const v = view.current;
    if (!v || isFit.current) {
      view.current = fitContain(sw, sh, size.w, size.h);
      isFit.current = true;
    } else {
      const c = toSource(v, { x: prevSize.current.w / 2, y: prevSize.current.h / 2 });
      const minScale = fitContain(sw, sh, size.w, size.h).scale;
      const scale = Math.max(minScale, v.scale);
      view.current = clampPan({ scale, ox: size.w / 2 - c.x * scale, oy: size.h / 2 - c.y * scale }, sw, sh, size.w, size.h);
    }
    prevSize.current = size;
    onViewChange?.(view.current, isFit.current);
    // 由下方绘制 effect 使用更新后的视图，避免同一尺寸提交重复绘制。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [size.w, size.h, sw, sh]);
  const prevSize = useRef(size);

  // Paint when React commits a frame or view change. A separate window can
  // occlude this canvas and pause compositor animation callbacks in Electron.
  // 同源的新图在 image.onload 后再绘制，避免更换 URL 时先重画上一帧。
  const hasFrame = frame !== null;
  const frameSource = frame?.sourceId;
  const draw = useCallback(() => {
    const c = canvas.current;
    const v = view.current;
    if (!c || !v || !size.w || !size.h) return;
    const candidate = drag.current?.pinned ?? decoded.current;
    const shown = hasFrame && candidate
      && candidate.frame.sourceId === frameSource
      && candidate.frame.sourceWidth === sw && candidate.frame.sourceHeight === sh ? candidate : null;
    painted.current = shown;

    const useLiveStream = Boolean(resolvedStreamUrl && streamReadyRef.current && !streamFailed && !drag.current?.pinned);
    const imgEl = streamImg.current;
    if (imgEl) {
      imgEl.style.width = `${sw * v.scale}px`;
      imgEl.style.height = `${sh * v.scale}px`;
      imgEl.style.transform = `translate3d(${v.ox}px, ${v.oy}px, 0)`;
      imgEl.style.imageRendering = v.scale >= 3 ? 'pixelated' : 'auto';
      imgEl.style.opacity = useLiveStream ? '1' : '0';
    }

    // 实时视频流由独立 <img> 合成且无任何叠加层时，跳过画布缓冲区重分配，减少窗口缩放时的 GPU 纹理重建。
    const hasVisibleRects = lastRects.current.some((r) => r.rect.w > 0 && r.rect.h > 0);
    const needsCanvas = !useLiveStream || dim || v.scale >= 10 || hasVisibleRects;
    if (!needsCanvas) {
      if (c.width !== 0) c.width = 0;
      if (c.height !== 0) c.height = 0;
      return;
    }

    const dpr = window.devicePixelRatio || 1;
    const width = Math.round(size.w * dpr);
    const height = Math.round(size.h * dpr);
    // Canvas 即使写入相同尺寸也会重置缓冲区，只改动实际变化的轴。
    if (c.width !== width) c.width = width;
    if (c.height !== height) c.height = height;
    const g = c.getContext('2d')!;
    g.setTransform(dpr, 0, 0, dpr, 0, 0);

    g.clearRect(0, 0, size.w, size.h);
    if (!useLiveStream) {
      g.fillStyle = '#05070a';
      g.fillRect(0, 0, size.w, size.h);
      if (shown) {
        const im = shown.image;
        // 放大到每源像素 ≥ 4 屏幕像素时关闭平滑，看清像素边界
        g.imageSmoothingEnabled = v.scale < 3;
        g.drawImage(im, v.ox, v.oy, sw * v.scale, sh * v.scale);
      }
    }
    if (useLiveStream || shown) {
      if (dim) {
        g.fillStyle = 'rgba(5,7,10,0.55)';
        g.fillRect(v.ox, v.oy, sw * v.scale, sh * v.scale);
      }
      // 像素网格
      if (v.scale >= 10) {
        g.strokeStyle = 'rgba(255,255,255,0.08)';
        g.lineWidth = 1;
        g.beginPath();
        const x0 = Math.max(0, Math.floor(-v.ox / v.scale));
        const x1 = Math.min(sw, Math.ceil((size.w - v.ox) / v.scale));
        const y0 = Math.max(0, Math.floor(-v.oy / v.scale));
        const y1 = Math.min(sh, Math.ceil((size.h - v.oy) / v.scale));
        for (let x = x0; x <= x1; x++) {
          const sx = Math.round(x * v.scale + v.ox) + 0.5;
          g.moveTo(sx, y0 * v.scale + v.oy);
          g.lineTo(sx, y1 * v.scale + v.oy);
        }
        for (let y = y0; y <= y1; y++) {
          const sy = Math.round(y * v.scale + v.oy) + 0.5;
          g.moveTo(x0 * v.scale + v.ox, sy);
          g.lineTo(x1 * v.scale + v.ox, sy);
        }
        g.stroke();
      }
    }
    // 矩形
    for (const r of lastRects.current) {
      if (r.rect.w <= 0 || r.rect.h <= 0) continue;
      const s = rectToScreen(v, r.rect);
      if (r.fill) {
        g.fillStyle = r.fill;
        g.fillRect(s.x, s.y, s.w, s.h);
      }
      if (r.editable && interactive) {
        const dragging = !!drag.current && drag.current.kind !== 'pan';
        const activeH = drag.current?.kind === 'resize' ? drag.current.handle : (!dragging ? hoverHandle.current : null);
        // 1px 暗影外轮廓 + 1px 主题细线，完全落在选区外侧，不遮挡选区内像素
        g.setLineDash([]);
        g.strokeStyle = 'rgba(0, 0, 0, 0.72)';
        g.lineWidth = 1;
        g.strokeRect(s.x - 1.5, s.y - 1.5, s.w + 3, s.h + 3);
        g.strokeStyle = r.color;
        g.lineWidth = 1;
        g.strokeRect(s.x - 0.5, s.y - 0.5, s.w + 1, s.h + 1);
        // 非拖拽且选框尺寸足够时，只画外置极细 L 角标，去掉遮挡眼睛的 8 个实心方块
        if (!dragging && Math.min(s.w, s.h) >= 24) {
          const L = Math.min(8, Math.floor(Math.min(s.w, s.h) * 0.22));
          g.strokeStyle = r.color;
          g.lineWidth = 2;
          g.beginPath();
          g.moveTo(s.x - 1, s.y - 1 + L); g.lineTo(s.x - 1, s.y - 1); g.lineTo(s.x - 1 + L, s.y - 1);
          g.moveTo(s.x + s.w + 1 - L, s.y - 1); g.lineTo(s.x + s.w + 1, s.y - 1); g.lineTo(s.x + s.w + 1, s.y - 1 + L);
          g.moveTo(s.x + s.w + 1, s.y + s.h + 1 - L); g.lineTo(s.x + s.w + 1, s.y + s.h + 1); g.lineTo(s.x + s.w + 1 - L, s.y + s.h + 1);
          g.moveTo(s.x - 1 + L, s.y + s.h + 1); g.lineTo(s.x - 1, s.y + s.h + 1); g.lineTo(s.x - 1, s.y + s.h + 1 - L);
          g.stroke();
        }
        // 悬停或拖动某条边/角时，仅高亮当前操作的边/角
        if (activeH && activeH !== 'move') {
          g.strokeStyle = '#ffffff';
          g.lineWidth = 2.5;
          g.beginPath();
          if (activeH === 'n') { g.moveTo(s.x, s.y - 1); g.lineTo(s.x + s.w, s.y - 1); }
          else if (activeH === 's') { g.moveTo(s.x, s.y + s.h + 1); g.lineTo(s.x + s.w, s.y + s.h + 1); }
          else if (activeH === 'w') { g.moveTo(s.x - 1, s.y); g.lineTo(s.x - 1, s.y + s.h); }
          else if (activeH === 'e') { g.moveTo(s.x + s.w + 1, s.y); g.lineTo(s.x + s.w + 1, s.y + s.h); }
          else {
            const cx = activeH.includes('w') ? s.x - 1 : s.x + s.w + 1;
            const cy = activeH.includes('n') ? s.y - 1 : s.y + s.h + 1;
            const dx = activeH.includes('w') ? 10 : -10;
            const dy = activeH.includes('n') ? 10 : -10;
            g.moveTo(cx, cy + dy); g.lineTo(cx, cy); g.lineTo(cx + dx, cy);
          }
          g.stroke();
        }
      } else {
        g.strokeStyle = r.color;
        g.lineWidth = r.thin ? 1 : 1.5;
        g.setLineDash(r.dashed ? [5, 4] : []);
        const o = g.lineWidth / 2;
        g.strokeRect(s.x - o, s.y - o, s.w + o * 2, s.h + o * 2);
        g.setLineDash([]);
      }
      if (r.label) {
        g.font = '500 11px MiSans, "Microsoft YaHei UI", sans-serif';
        const tw = g.measureText(r.label).width + 10;
        const o = r.editable && interactive ? 1 : (r.thin ? 0.5 : 0.75);
        const ly = s.y - 18 < 2 ? s.y + s.h + 2 : s.y - 18;
        g.fillStyle = r.color;
        g.fillRect(s.x - o, ly, tw, 16);
        g.fillStyle = '#05070a';
        g.fillText(r.label, s.x - o + 5, ly + 12);
      }
    }
  }, [size.w, size.h, hasFrame, frameSource, sw, sh, dim, interactive, resolvedStreamUrl, streamReady, streamFailed]);

  useEffect(draw, [draw, imgReady, rects]);

  const local = (e: { clientX: number; clientY: number }): Pt => {
    const b = wrap.current!.getBoundingClientRect();
    return { x: e.clientX - b.left, y: e.clientY - b.top };
  };

  const setView = (v: View, fit = false) => {
    view.current = clampPan(v, sw, sh, size.w, size.h);
    isFit.current = fit;
    onViewChange?.(view.current, fit);
    draw();
  };

  useImperativeHandle(ref, () => ({
    fit() {
      if (!size.w) return;
      setView(fitContain(sw, sh, size.w, size.h), true);
    },
    zoomTo(r: Rect, pad = 0.6) {
      if (!size.w) return;
      const scale = Math.min(size.w / (r.w * (1 + pad * 2)), size.h / (r.h * (1 + pad * 2)), 24);
      const minScale = fitContain(sw, sh, size.w, size.h).scale;
      const s = Math.max(minScale, scale);
      setView({ scale: s, ox: size.w / 2 - (r.x + r.w / 2) * s, oy: size.h / 2 - (r.y + r.h / 2) * s });
    },
    zoomBy(f: number) {
      const v = view.current;
      if (!v) return;
      const minScale = fitContain(sw, sh, size.w, size.h).scale;
      const z = zoomAt(v, f, { x: size.w / 2, y: size.h / 2 }, minScale, 40);
      setView(z, z.scale <= minScale + 1e-9);
    },
    view: () => view.current,
    displayedFrame: () => currentDisplayed()?.frame ?? null,
    screenOf(p) {
      const v = view.current;
      if (!v || !wrap.current) return null;
      const b = wrap.current.getBoundingClientRect();
      return { x: b.left + p.x * v.scale + v.ox, y: b.top + p.y * v.scale + v.oy };
    },
  }));

  function currentDisplayed() {
    const shown = painted.current;
    return frame && shown && shown.frame.sourceId === frame.sourceId
      && shown.frame.sourceWidth === sw && shown.frame.sourceHeight === sh ? shown : null;
  }

  const editable = rects.find((r) => r.editable);
  const pinDrag = (next: NonNullable<typeof drag.current>) => {
    drag.current = next;
    if (next.pinned) onRectStart?.(next.pinned.frame);
    draw();
  };

  const onWheel = (e: React.WheelEvent) => {
    if (!view.current) return;
    const p = local(e);
    const minScale = fitContain(sw, sh, size.w, size.h).scale;
    const f = Math.exp(-e.deltaY * 0.0018);
    const z = zoomAt(view.current, f, p, minScale, 40);
    setView(z, z.scale <= minScale + 1e-9);
  };

  const onPointerDown = (e: React.PointerEvent) => {
    if (!view.current) return;
    wrap.current?.focus();
    const p = local(e);
    const src = toSource(view.current, p);
    const base = { start: p, startSrc: src, startView: view.current };
    (e.target as HTMLElement).setPointerCapture(e.pointerId);
    if (e.button === 1 || e.button === 2 || spaceDown.current || !interactive) {
      drag.current = { kind: 'pan', ...base };
      setCursor('grabbing');
      return;
    }
    if (e.button !== 0) return;
    const pinned = currentDisplayed();
    if (editable && pinned) {
      const h = hitHandle(view.current, editable.rect, p);
      if (h === 'move') {
        pinDrag({ kind: 'move', id: editable.id, startRect: editable.rect, pinned, ...base });
        return;
      }
      if (h) {
        pinDrag({ kind: 'resize', id: editable.id, handle: h, startRect: editable.rect, pinned, ...base });
        return;
      }
      if (drawable) {
        pinDrag({ kind: 'draw', id: editable.id, pinned, ...base });
        return;
      }
    }
    drag.current = { kind: 'pan', ...base };
    setCursor('grabbing');
  };

  const onPointerMove = (e: React.PointerEvent) => {
    if (!view.current) return;
    const p = local(e);
    const src = toSource(view.current, p);
    onCursor?.(src.x >= 0 && src.y >= 0 && src.x < sw && src.y < sh ? src : null);
    const d = drag.current;
    if (!d) {
      if (!interactive) return setCursor('grab');
      if (spaceDown.current) {
        if (hoverHandle.current) { hoverHandle.current = null; draw(); }
        return setCursor('grab');
      }
      const h = editable ? hitHandle(view.current, editable.rect, p) : null;
      if (h !== hoverHandle.current) {
        hoverHandle.current = h;
        draw();
      }
      setCursor(h ? CURSORS[h] : drawable ? 'crosshair' : 'grab');
      return;
    }
    if (d.kind === 'pan') {
      setView({ ...d.startView, ox: d.startView.ox + p.x - d.start.x, oy: d.startView.oy + p.y - d.start.y }, isFit.current && false);
      return;
    }
    if (!d.id || !d.pinned || d.pinned.frame.sourceId !== frame?.sourceId) return;
    let r: Rect;
    if (d.kind === 'draw') r = rectFromPoints(d.startSrc, src, sw, sh);
    else if (d.kind === 'move') r = moveRect(d.startRect!, Math.round(src.x - d.startSrc.x), Math.round(src.y - d.startSrc.y), sw, sh);
    else r = resizeRect(d.startRect!, d.handle!, src, sw, sh);
    onRectChange?.(d.id, r, false, d.pinned.frame);
  };

  const onPointerUp = (e: React.PointerEvent) => {
    const d = drag.current;
    drag.current = null;
    setCursor(drawable ? 'crosshair' : 'grab');
    draw();
    if (!d || !view.current || !d.id || !d.pinned) return;
    if (!frame || d.pinned.frame.sourceId !== frame.sourceId || d.pinned.frame.sourceWidth !== sw || d.pinned.frame.sourceHeight !== sh) {
      onRectCancel?.(true);
      return;
    }
    const src = toSource(view.current, local(e));
    let r: Rect;
    if (d.kind === 'draw') {
      // 单击（未拖动）不改变选区
      if (Math.hypot(local(e).x - d.start.x, local(e).y - d.start.y) < 3) {
        onRectCancel?.();
        return;
      }
      r = rectFromPoints(d.startSrc, src, sw, sh);
    } else if (d.kind === 'move') r = moveRect(d.startRect!, Math.round(src.x - d.startSrc.x), Math.round(src.y - d.startSrc.y), sw, sh);
    else r = resizeRect(d.startRect!, d.handle!, src, sw, sh);
    onRectChange?.(d.id, r, true, d.pinned.frame);
  };

  const cancelInteraction = () => {
    if (!drag.current) return;
    if (drag.current.id) onRectCancel?.();
    drag.current = null;
    setCursor(drawable ? 'crosshair' : 'grab');
    draw();
  };

  const onKeyDown = (e: React.KeyboardEvent) => {
    if (e.key === ' ') {
      spaceDown.current = true;
      setCursor('grab');
      e.preventDefault();
      return;
    }
    const shown = currentDisplayed();
    if (!editable || !interactive || !shown || drag.current) return;
    const step = e.shiftKey ? 10 : 1;
    const r = editable.rect;
    const k = e.key;
    if (!['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown'].includes(k)) return;
    e.preventDefault();
    const dx = k === 'ArrowLeft' ? -step : k === 'ArrowRight' ? step : 0;
    const dy = k === 'ArrowUp' ? -step : k === 'ArrowDown' ? step : 0;
    // Alt：调整尺寸（右/下边）
    const n = e.altKey ? resizeRect(r, 'se', { x: r.x + r.w + dx, y: r.y + r.h + dy }, sw, sh) : moveRect(r, dx, dy, sw, sh);
    onRectStart?.(shown.frame);
    onRectChange?.(editable.id, n, true, shown.frame);
  };

  return (
    <div
      ref={wrap}
      className={'stage ' + (className ?? '')}
      style={{ cursor }}
      tabIndex={0}
      aria-label={ariaLabel ?? '视频画面'}
      onWheel={onWheel}
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
      onPointerUp={onPointerUp}
      onPointerCancel={cancelInteraction}
      onLostPointerCapture={cancelInteraction}
      onBlur={() => { spaceDown.current = false; }}
      onPointerLeave={() => {
        onCursor?.(null);
        if (hoverHandle.current) { hoverHandle.current = null; draw(); }
      }}
      onContextMenu={(e) => e.preventDefault()}
      onKeyDown={onKeyDown}
      onKeyUp={(e) => {
        if (e.key === ' ') spaceDown.current = false;
      }}
      onDoubleClick={() => {
        if (!size.w) return;
        setView(fitContain(sw, sh, size.w, size.h), true);
      }}
    >
      {streamUrl && (
        <img
          ref={streamImg}
          className="stage-stream"
          alt=""
          draggable={false}
          onLoad={handleStreamLoad}
          onError={handleStreamError}
        />
      )}
      <canvas ref={canvas} />
      {children}
    </div>
  );
});
