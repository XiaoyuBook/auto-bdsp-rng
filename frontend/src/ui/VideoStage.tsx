import { forwardRef, useCallback, useEffect, useImperativeHandle, useRef, useState } from 'react';
import type { PreviewFrame, Rect } from '../contract/types';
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
  /** 返回源像素在当前视图中的屏幕位置（测试/验收用） */
  screenOf(p: Pt): Pt | null;
}

interface Props {
  frame: PreviewFrame | null;
  rects: StageRect[];
  /** 允许在空白处拖出新的矩形（替换 editable 矩形） */
  drawable?: boolean;
  onRectChange?: (id: string, r: Rect, final: boolean) => void;
  onCursor?: (p: Pt | null) => void;
  onViewChange?: (v: View, fit: boolean) => void;
  /** 交互启用：查看模式只支持缩放平移 */
  interactive?: boolean;
  dim?: boolean;
  children?: React.ReactNode;
  className?: string;
  ariaLabel?: string;
}

const CURSORS: Record<string, string> = { n: 'ns-resize', s: 'ns-resize', e: 'ew-resize', w: 'ew-resize', ne: 'nesw-resize', sw: 'nesw-resize', nw: 'nwse-resize', se: 'nwse-resize', move: 'move' };

export const VideoStage = forwardRef<StageHandle, Props>(function VideoStage(
  { frame, rects, drawable, onRectChange, onCursor, onViewChange, interactive = true, dim, children, className, ariaLabel },
  ref,
) {
  const wrap = useRef<HTMLDivElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const img = useRef<HTMLImageElement | null>(null);
  const [imgReady, setImgReady] = useState(0);
  const [size, setSize] = useState({ w: 0, h: 0 });
  const view = useRef<View | null>(null);
  const isFit = useRef(true);
  const drag = useRef<null | { kind: 'pan' | 'draw' | 'move' | 'resize'; id?: string; handle?: Handle; start: Pt; startSrc: Pt; startRect?: Rect; startView: View }>(null);
  const [cursor, setCursor] = useState('crosshair');
  const raf = useRef(0);
  const spaceDown = useRef(false);
  const lastRects = useRef(rects);
  lastRects.current = rects;

  const sw = frame?.sourceWidth ?? 1920;
  const sh = frame?.sourceHeight ?? 1080;

  // 加载帧
  useEffect(() => {
    if (!frame) return;
    const im = new Image();
    im.onload = () => {
      img.current = im;
      setImgReady((n) => n + 1);
    };
    im.src = frame.url;
  }, [frame?.url]);

  // 尺寸
  useEffect(() => {
    const el = wrap.current;
    if (!el) return;
    const ro = new ResizeObserver(([e]) => setSize({ w: Math.round(e.contentRect.width), h: Math.round(e.contentRect.height) }));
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
    draw();
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [size.w, size.h, sw, sh]);
  const prevSize = useRef(size);

  const draw = useCallback(() => {
    cancelAnimationFrame(raf.current);
    raf.current = requestAnimationFrame(() => {
      const c = canvas.current;
      const v = view.current;
      if (!c || !v || !size.w) return;
      const dpr = window.devicePixelRatio || 1;
      if (c.width !== Math.round(size.w * dpr) || c.height !== Math.round(size.h * dpr)) {
        c.width = Math.round(size.w * dpr);
        c.height = Math.round(size.h * dpr);
      }
      const g = c.getContext('2d')!;
      g.setTransform(dpr, 0, 0, dpr, 0, 0);
      g.clearRect(0, 0, size.w, size.h);
      g.fillStyle = '#05070a';
      g.fillRect(0, 0, size.w, size.h);
      const im = img.current;
      if (im && frame) {
        // 放大到每源像素 ≥ 4 屏幕像素时关闭平滑，看清像素边界
        g.imageSmoothingEnabled = v.scale * (sw / im.naturalWidth) < 4 / (sw / im.naturalWidth) ? true : false;
        g.imageSmoothingEnabled = v.scale < 3;
        g.drawImage(im, v.ox, v.oy, sw * v.scale, sh * v.scale);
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
        const s = rectToScreen(v, r.rect);
        if (r.fill) {
          g.fillStyle = r.fill;
          g.fillRect(s.x, s.y, s.w, s.h);
        }
        g.strokeStyle = r.color;
        g.lineWidth = r.thin ? 1 : r.editable ? 2 : 1.5;
        g.setLineDash(r.dashed ? [5, 4] : []);
        // 让描边落在选区外侧：选区内的像素保持可见
        const o = g.lineWidth / 2;
        g.strokeRect(s.x - o, s.y - o, s.w + o * 2, s.h + o * 2);
        g.setLineDash([]);
        if (r.label) {
          g.font = '500 11px MiSans, "Microsoft YaHei UI", sans-serif';
          const tw = g.measureText(r.label).width + 10;
          const ly = s.y - 18 < 2 ? s.y + s.h + 2 : s.y - 18;
          g.fillStyle = r.color;
          g.fillRect(s.x - o, ly, tw, 16);
          g.fillStyle = '#05070a';
          g.fillText(r.label, s.x - o + 5, ly + 12);
        }
        if (r.editable && interactive) {
          const pts: Array<[number, number]> = [
            [s.x, s.y], [s.x + s.w / 2, s.y], [s.x + s.w, s.y], [s.x + s.w, s.y + s.h / 2],
            [s.x + s.w, s.y + s.h], [s.x + s.w / 2, s.y + s.h], [s.x, s.y + s.h], [s.x, s.y + s.h / 2],
          ];
          for (const [x, y] of pts) {
            g.fillStyle = '#05070a';
            g.fillRect(x - 4.5, y - 4.5, 9, 9);
            g.fillStyle = r.color;
            g.fillRect(x - 3, y - 3, 6, 6);
          }
        }
      }
    });
  }, [size.w, size.h, frame, sw, sh, dim, interactive]);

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
    screenOf(p) {
      const v = view.current;
      if (!v || !wrap.current) return null;
      const b = wrap.current.getBoundingClientRect();
      return { x: b.left + p.x * v.scale + v.ox, y: b.top + p.y * v.scale + v.oy };
    },
  }));

  const editable = rects.find((r) => r.editable);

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
    if (editable) {
      const h = hitHandle(view.current, editable.rect, p);
      if (h === 'move') {
        drag.current = { kind: 'move', id: editable.id, startRect: editable.rect, ...base };
        return;
      }
      if (h) {
        drag.current = { kind: 'resize', id: editable.id, handle: h, startRect: editable.rect, ...base };
        return;
      }
      if (drawable) {
        drag.current = { kind: 'draw', id: editable.id, ...base };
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
      if (spaceDown.current) return setCursor('grab');
      const h = editable ? hitHandle(view.current, editable.rect, p) : null;
      setCursor(h ? CURSORS[h] : drawable ? 'crosshair' : 'grab');
      return;
    }
    if (d.kind === 'pan') {
      setView({ ...d.startView, ox: d.startView.ox + p.x - d.start.x, oy: d.startView.oy + p.y - d.start.y }, isFit.current && false);
      return;
    }
    if (!d.id) return;
    let r: Rect;
    if (d.kind === 'draw') r = rectFromPoints(d.startSrc, src, sw, sh);
    else if (d.kind === 'move') r = moveRect(d.startRect!, Math.round(src.x - d.startSrc.x), Math.round(src.y - d.startSrc.y), sw, sh);
    else r = resizeRect(d.startRect!, d.handle!, src, sw, sh);
    onRectChange?.(d.id, r, false);
  };

  const onPointerUp = (e: React.PointerEvent) => {
    const d = drag.current;
    drag.current = null;
    setCursor(drawable ? 'crosshair' : 'grab');
    if (!d || !view.current || !d.id) return;
    const src = toSource(view.current, local(e));
    let r: Rect;
    if (d.kind === 'draw') {
      // 单击（未拖动）不改变选区
      if (Math.hypot(local(e).x - d.start.x, local(e).y - d.start.y) < 3) return;
      r = rectFromPoints(d.startSrc, src, sw, sh);
    } else if (d.kind === 'move') r = moveRect(d.startRect!, Math.round(src.x - d.startSrc.x), Math.round(src.y - d.startSrc.y), sw, sh);
    else r = resizeRect(d.startRect!, d.handle!, src, sw, sh);
    onRectChange?.(d.id, r, true);
  };

  const onKeyDown = (e: React.KeyboardEvent) => {
    if (e.key === ' ') {
      spaceDown.current = true;
      setCursor('grab');
      e.preventDefault();
      return;
    }
    if (!editable || !interactive) return;
    const step = e.shiftKey ? 10 : 1;
    const r = editable.rect;
    const k = e.key;
    if (!['ArrowLeft', 'ArrowRight', 'ArrowUp', 'ArrowDown'].includes(k)) return;
    e.preventDefault();
    const dx = k === 'ArrowLeft' ? -step : k === 'ArrowRight' ? step : 0;
    const dy = k === 'ArrowUp' ? -step : k === 'ArrowDown' ? step : 0;
    // Alt：调整尺寸（右/下边）
    const n = e.altKey ? resizeRect(r, 'se', { x: r.x + r.w + dx, y: r.y + r.h + dy }, sw, sh) : moveRect(r, dx, dy, sw, sh);
    onRectChange?.(editable.id, n, true);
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
      onPointerLeave={() => onCursor?.(null)}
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
      <canvas ref={canvas} />
      {children}
    </div>
  );
});

/** 放大镜：以源像素为单位，绘制光标附近的真实像素与选区边界 */
export function Loupe({ frame, at, rect, size = 15 }: { frame: PreviewFrame | null; at: Pt | null; rect?: Rect; size?: number }) {
  const ref = useRef<HTMLCanvasElement>(null);
  const imgRef = useRef<HTMLImageElement | null>(null);
  const [, setReady] = useState(0);
  useEffect(() => {
    if (!frame) return;
    const im = new Image();
    im.onload = () => {
      imgRef.current = im;
      setReady((n) => n + 1);
    };
    im.src = frame.url;
  }, [frame?.url]);
  useEffect(() => {
    const c = ref.current;
    const im = imgRef.current;
    if (!c || !frame) return;
    const W = c.clientWidth;
    const H = c.clientHeight;
    const dpr = window.devicePixelRatio || 1;
    c.width = W * dpr;
    c.height = H * dpr;
    const g = c.getContext('2d')!;
    g.setTransform(dpr, 0, 0, dpr, 0, 0);
    g.fillStyle = '#000';
    g.fillRect(0, 0, W, H);
    if (!im || !at) {
      g.fillStyle = '#6f7b8a';
      g.font = '12px MiSans, sans-serif';
      g.textAlign = 'center';
      g.fillText('把光标移到画面上查看像素', W / 2, H / 2 + 4);
      return;
    }
    const cells = size;
    const px = W / cells;
    const rows = Math.ceil(H / px);
    const cx = Math.floor(at.x);
    const cy = Math.floor(at.y);
    const x0 = cx - Math.floor(cells / 2);
    const y0 = cy - Math.floor(rows / 2);
    const k = im.naturalWidth / frame.sourceWidth;
    g.imageSmoothingEnabled = false;
    g.drawImage(im, x0 * k, y0 * k, cells * k, rows * k, 0, 0, cells * px, rows * px);
    g.strokeStyle = 'rgba(255,255,255,0.1)';
    g.beginPath();
    for (let i = 0; i <= cells; i++) {
      g.moveTo(i * px + 0.5, 0);
      g.lineTo(i * px + 0.5, H);
    }
    for (let j = 0; j <= rows; j++) {
      g.moveTo(0, j * px + 0.5);
      g.lineTo(W, j * px + 0.5);
    }
    g.stroke();
    if (rect) {
      g.strokeStyle = '#4fd8c4';
      g.lineWidth = 2;
      g.strokeRect((rect.x - x0) * px, (rect.y - y0) * px, rect.w * px, rect.h * px);
    }
    g.strokeStyle = '#fff';
    g.lineWidth = 1.5;
    g.strokeRect((cx - x0) * px, (cy - y0) * px, px, px);
  });
  return <canvas ref={ref} className="loupe" />;
}
