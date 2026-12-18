import { forwardRef, useCallback, useEffect, useImperativeHandle, useLayoutEffect, useRef, useState } from 'react';
import type { PreviewFrame, Rect } from '../contract/types';
import { canPaint, clearPaint, confirmPaint, finishDecode, holdFrame } from '../lib/frame-edit';
import { clampPan, fitContain, hitHandle, moveRect, rectFromPoints, rectToScreen, resizeRect, toSource, zoomAt, type Handle, type Pt, type View } from '../lib/geometry';

// 服务端渲染（测试中的 renderToStaticMarkup）不执行布局副作用，改用 useEffect 避免 React 刷屏警告；浏览器中仍是同步布局副作用。
const useStageLayoutEffect = typeof window === 'undefined' ? useEffect : useLayoutEffect;

export interface StageRect {
  id: string;
  rect: Rect;
  color: string;
  label?: string;
  /** 标签底色；缺省时沿用框体颜色 color */
  labelColor?: string;
  /** 标签使用等宽数字字体，避免实时置信度刷新时宽度抖动 */
  labelMono?: boolean;
  dashed?: boolean;
  fill?: string;
  editable?: boolean;
  thin?: boolean;
  /** 非编辑框的线宽（像素）；缺省沿用 thin ? 1 : 1.5 */
  lineWidth?: number;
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

/** 一次聚焦请求。rect 用源像素，pad 是每侧留白相对该边的比例。空矩形适配全图。 */
export interface StageFocus { rect: Rect; pad: number }

interface Props {
  /** 新对象触发一次聚焦。画布尚无尺寸时只保留最新请求，编辑和手动缩放期间保持引用不变。 */
  focus?: StageFocus;
  frame: PreviewFrame | null;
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

export const VideoStage = forwardRef<StageHandle, Props>(function VideoStage(
  { frame, focus, sourceWidth, sourceHeight, rects, drawable, onRectChange, onRectStart, onRectCancel, onCursor, onViewChange, interactive = true, dim, children, className, ariaLabel },
  ref,
) {
  const wrap = useRef<HTMLDivElement>(null);
  const canvas = useRef<HTMLCanvasElement>(null);
  const decoded = useRef<DecodedFrame | null>(null);
  const painted = useRef<DecodedFrame | null>(null);
  const drawTarget = useRef<{ frame: PreviewFrame | null; draw: () => void }>();
  const [size, setSize] = useState({ w: 0, h: 0 });
  const view = useRef<View | null>(null);
  const isFit = useRef(true);
  const drag = useRef<null | {
    kind: 'pan' | 'draw' | 'move' | 'resize'; id?: string; handle?: Handle; start: Pt; startSrc: Pt;
    startRect?: Rect; startView: View; pinned?: DecodedFrame; release?: () => void; cancelled?: boolean;
  }>(null);
  const hoverHandle = useRef<Handle | 'move' | null>(null);
  const [cursor, setCursor] = useState('crosshair');
  const spaceDown = useRef(false);
  const lastRects = useRef(rects);
  lastRects.current = rects;

  const sw = frame?.sourceWidth ?? sourceWidth ?? 1920;
  const sh = frame?.sourceHeight ?? sourceHeight ?? 1080;

  useStageLayoutEffect(() => () => { drag.current?.release?.(); }, []);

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

  // 自动聚焦与手动「选框」共用源像素换算，靠边时限制平移，避免露出画面外的空白。
  function focusedView(r: Rect, pad: number): View {
    const scale = Math.min(size.w / (r.w * (1 + pad * 2)), size.h / (r.h * (1 + pad * 2)), 24);
    const s = Math.max(fitContain(sw, sh, size.w, size.h).scale, scale);
    return { scale: s, ox: size.w / 2 - (r.x + r.w / 2) * s, oy: size.h / 2 - (r.y + r.h / 2) * s };
  }

  const prevSize = useRef(size);
  const appliedFocus = useRef<StageFocus>();
  // SPEC-15/27：先提交视图和对应尺寸，再开放指针与缩放操作。否则首帧聚焦后还会按旧的
  // 零尺寸平移半幅。后续调整窗口只保持当前中心的源像素，不重复执行已消费的聚焦请求。
  useStageLayoutEffect(() => {
    if (!size.w || !size.h) return;
    const v = view.current;
    const requested = focus && focus !== appliedFocus.current;
    if (requested && focus.rect.w > 0 && focus.rect.h > 0) {
      view.current = clampPan(focusedView(focus.rect, focus.pad), sw, sh, size.w, size.h);
      isFit.current = false;
    } else if (!v || isFit.current || requested) {
      view.current = fitContain(sw, sh, size.w, size.h);
      isFit.current = true;
    } else {
      const c = toSource(v, { x: prevSize.current.w / 2, y: prevSize.current.h / 2 });
      const minScale = fitContain(sw, sh, size.w, size.h).scale;
      const scale = Math.max(minScale, v.scale);
      view.current = clampPan({ scale, ox: size.w / 2 - c.x * scale, oy: size.h / 2 - c.y * scale }, sw, sh, size.w, size.h);
    }
    appliedFocus.current = focus;
    prevSize.current = size;
    onViewChange?.(view.current, isFit.current);
    // 由下方绘制 effect 使用更新后的视图，避免同一尺寸提交重复绘制。
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [size.w, size.h, sw, sh, focus]);

  // 同源的新图在解码就绪后再绘制，避免更换 URL 时先重画上一帧。
  const hasFrame = frame !== null;
  const frameSource = frame?.sourceId;
  const draw = useCallback(() => {
    const c = canvas.current;
    const v = view.current;
    if (!c || !v || !size.w || !size.h) return;
    // SPEC-27/30：松手和布局变化时，解码缓存只能指向唯一候选；候选在途就重绘已显示图。
    const candidate = drag.current?.cancelled ? null : drag.current?.pinned ?? decoded.current ?? painted.current;
    const shown = hasFrame && candidate
      && canPaint(candidate.frame)
      && candidate.frame.sourceId === frameSource
      && candidate.frame.sourceWidth === sw && candidate.frame.sourceHeight === sh ? candidate : null;

    const dpr = window.devicePixelRatio || 1;
    const width = Math.round(size.w * dpr);
    const height = Math.round(size.h * dpr);
    // Canvas 即使写入相同尺寸也会重置缓冲区，只改动实际变化的轴。
    if (c.width !== width) c.width = width;
    if (c.height !== height) c.height = height;
    const g = c.getContext('2d')!;
    g.setTransform(dpr, 0, 0, dpr, 0, 0);

    if (painted.current) clearPaint(painted.current.frame);
    painted.current = null;
    g.clearRect(0, 0, size.w, size.h);
    g.fillStyle = '#05070a';
    g.fillRect(0, 0, size.w, size.h);
    if (shown) {
      const im = shown.image;
      // 放大到每源像素 ≥ 4 屏幕像素时关闭平滑，看清像素边界
      g.imageSmoothingEnabled = v.scale < 3;
      g.drawImage(im, v.ox, v.oy, sw * v.scale, sh * v.scale);
      // SPEC-15/27/30：解码完成时可能仍在拖动。只有实际绘制成功的原图才能交给按钮。
      painted.current = shown;
      confirmPaint(shown.frame);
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
        g.lineWidth = r.lineWidth ?? (r.thin ? 1 : 1.5);
        g.setLineDash(r.dashed ? [5, 4] : []);
        const o = g.lineWidth / 2;
        g.strokeRect(s.x - o, s.y - o, s.w + o * 2, s.h + o * 2);
        g.setLineDash([]);
      }
      if (r.label) {
        g.font = r.labelMono
          ? '500 11px "Cascadia Mono", Consolas, MiSans, monospace'
          : '500 11px MiSans, "Microsoft YaHei UI", sans-serif';
        const tw = g.measureText(r.label).width + 10;
        const o = r.editable && interactive ? 1 : (r.lineWidth ?? (r.thin ? 1 : 1.5)) / 2;
        const lx = Math.max(2, Math.min(size.w - tw - 2, s.x - o));
        const ly = s.y - 18 < 2 ? s.y + s.h + 2 : s.y - 18;
        g.fillStyle = r.labelColor ?? r.color;
        g.fillRect(lx, ly, tw, 16);
        g.fillStyle = '#05070a';
        g.fillText(r.label, lx + 5, ly + 12);
      }
    }
  }, [size.w, size.h, hasFrame, frameSource, sw, sh, dim, interactive]);

  // 解码期间可能调整视图。只向回调暴露已提交的帧与绘制函数，拖拽时仍由 draw 优先使用定格图。
  useStageLayoutEffect(() => { drawTarget.current = { frame, draw }; }, [frame, draw]);
  useStageLayoutEffect(() => {
    // SPEC-15/27：换源或尺寸改变后原坐标系失效，即使松手前恢复原尺寸也不得提交。
    const d = drag.current;
    const origin = d?.pinned?.frame;
    if (d && origin && (!frame || !canPaint(origin) || origin.sourceId !== frame.sourceId
      || origin.sourceWidth !== sw || origin.sourceHeight !== sh)) {
      d.release?.();
      d.release = d.pinned = undefined;
      d.cancelled = true;
      onRectCancel?.(true);
    }
    if (!frame) return;
    const image = new Image();
    let cancelled = false;
    let settled = false;
    let loaded = false;
    let errored = false;
    let useFallback = typeof image.decode !== 'function';
    const commit = () => {
      // SPEC-27/30：即使旧回调或异步 decode 晚到，在新候选提交或画布卸载后也不能覆盖当前帧。
      if (cancelled || settled || drawTarget.current?.frame !== frame || !canPaint(frame)) return;
      settled = true;
      image.onload = image.onerror = null;
      finishDecode(frame, true);
      decoded.current = { frame, image };
      drawTarget.current.draw();
    };
    const fail = () => {
      if (cancelled || settled) return;
      settled = true;
      image.onload = image.onerror = null;
      finishDecode(frame, false);
    };
    image.onload = () => {
      if (cancelled || !image.onload) return;
      loaded = true;
      if (useFallback) commit();
    };
    image.onerror = () => {
      if (cancelled || !image.onerror) return;
      errored = true;
      if (useFallback) fail();
    };
    image.src = frame.url;
    if (!useFallback) {
      // 优先通过 image.decode() 在后台完成图像解码，避免 drawImage 时阻塞主线程。
      void image.decode().then(
        () => { commit(); },
        () => {
          if (cancelled || settled) return;
          // decode 被拒时回退到 onload/onerror 路径；若加载事件已先到达则立即落定。
          useFallback = true;
          if (loaded) commit();
          else if (errored) fail();
          else if (image.complete) {
            if (image.naturalWidth > 0) commit();
            else fail();
          }
        },
      );
    }
    return () => {
      cancelled = true;
      image.onload = image.onerror = null;
      decoded.current = null;
    };
  }, [frame]);
  useEffect(draw, [draw, rects, focus]);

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
      setView(focusedView(r, pad));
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
    return frame && shown && canPaint(shown.frame) && shown.frame.sourceId === frame.sourceId
      && shown.frame.sourceWidth === sw && shown.frame.sourceHeight === sh ? shown : null;
  }

  const editable = rects.find((r) => r.editable);
  const pinDrag = (next: NonNullable<typeof drag.current>) => {
    drag.current = next;
    if (next.pinned) {
      next.release = holdFrame(next.pinned.frame);
      onRectStart?.(next.pinned.frame);
    }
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
    if (drag.current) cancelInteraction();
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

  const commitDrag = (e: React.PointerEvent, d: NonNullable<typeof drag.current>) => {
    if (!view.current || !d.id || !d.pinned) return;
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

  const onPointerUp = (e: React.PointerEvent) => {
    const d = drag.current;
    drag.current = null;
    setCursor(drawable ? 'crosshair' : 'grab');
    try {
      draw();
      if (d) commitDrag(e, d);
    } finally {
      // SPEC-27/30：提交函数同步登记业务引用。单击、范围框、文字框或忙碌拒绝也要归还手势引用。
      d?.release?.();
    }
  };

  const cancelInteraction = () => {
    if (!drag.current) return;
    drag.current.release?.();
    if (drag.current.pinned) onRectCancel?.();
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
    const release = holdFrame(shown.frame);
    try {
      onRectStart?.(shown.frame);
      onRectChange?.(editable.id, n, true, shown.frame);
    } finally {
      release?.();
    }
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
      <canvas ref={canvas} />
      {children}
    </div>
  );
});
