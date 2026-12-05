import type { Rect } from '../contract/types';

/**
 * 视频视口坐标系。
 * screen = source * scale + (ox, oy)
 * - source：源画面像素（后端采集分辨率，例如 1920×1080），ROI/OCR 均以此为准。
 * - screen：视口内 CSS 像素（不含 DPR，绘制时再乘 devicePixelRatio）。
 * 预览图本身的分辨率（例如 1280×720）只影响清晰度，不参与坐标换算。
 */
export interface View {
  scale: number;
  ox: number;
  oy: number;
}
export interface Pt {
  x: number;
  y: number;
}

export function fitContain(sw: number, sh: number, vw: number, vh: number, pad = 0): View {
  const aw = Math.max(1, vw - pad * 2);
  const ah = Math.max(1, vh - pad * 2);
  const scale = Math.min(aw / sw, ah / sh);
  return { scale, ox: (vw - sw * scale) / 2, oy: (vh - sh * scale) / 2 };
}

export function toSource(v: View, p: Pt): Pt {
  return { x: (p.x - v.ox) / v.scale, y: (p.y - v.oy) / v.scale };
}

export function toScreen(v: View, p: Pt): Pt {
  return { x: p.x * v.scale + v.ox, y: p.y * v.scale + v.oy };
}

export function rectToScreen(v: View, r: Rect): Rect {
  return { x: r.x * v.scale + v.ox, y: r.y * v.scale + v.oy, w: r.w * v.scale, h: r.h * v.scale };
}

/** 以屏幕上的 anchor 为不动点缩放 */
export function zoomAt(v: View, factor: number, anchor: Pt, minScale: number, maxScale: number): View {
  const scale = Math.min(maxScale, Math.max(minScale, v.scale * factor));
  const k = scale / v.scale;
  return { scale, ox: anchor.x - (anchor.x - v.ox) * k, oy: anchor.y - (anchor.y - v.oy) * k };
}

/**
 * 平移时把画面限制在视口内：画面比视口小则居中，比视口大则不能露出空白。
 */
export function clampPan(v: View, sw: number, sh: number, vw: number, vh: number): View {
  const w = sw * v.scale;
  const h = sh * v.scale;
  const ox = w <= vw ? (vw - w) / 2 : Math.min(0, Math.max(vw - w, v.ox));
  const oy = h <= vh ? (vh - h) / 2 : Math.min(0, Math.max(vh - h, v.oy));
  return { scale: v.scale, ox, oy };
}

const clamp = (n: number, lo: number, hi: number) => Math.min(hi, Math.max(lo, n));

/**
 * 由两点（源坐标，可为小数）生成整数源像素矩形。
 * 起点像素与终点像素都包含在内：拖过的每个像素都被选中。
 */
export function rectFromPoints(a: Pt, b: Pt, sw: number, sh: number): Rect {
  const x0 = clamp(Math.floor(Math.min(a.x, b.x)), 0, sw - 1);
  const y0 = clamp(Math.floor(Math.min(a.y, b.y)), 0, sh - 1);
  const x1 = clamp(Math.ceil(Math.max(a.x, b.x)), x0 + 1, sw);
  const y1 = clamp(Math.ceil(Math.max(a.y, b.y)), y0 + 1, sh);
  return { x: x0, y: y0, w: x1 - x0, h: y1 - y0 };
}

export function clampRect(r: Rect, sw: number, sh: number, min = 1): Rect {
  const w = clamp(Math.round(r.w), min, sw);
  const h = clamp(Math.round(r.h), min, sh);
  const x = clamp(Math.round(r.x), 0, sw - w);
  const y = clamp(Math.round(r.y), 0, sh - h);
  return { x, y, w, h };
}

export function moveRect(r: Rect, dx: number, dy: number, sw: number, sh: number): Rect {
  return clampRect({ ...r, x: r.x + dx, y: r.y + dy }, sw, sh);
}

export type Handle = 'n' | 's' | 'e' | 'w' | 'ne' | 'nw' | 'se' | 'sw';

/** 拖动控制点：对边固定，p 为源坐标 */
export function resizeRect(r: Rect, h: Handle, p: Pt, sw: number, sh: number, min = 2): Rect {
  let x0 = r.x;
  let y0 = r.y;
  let x1 = r.x + r.w;
  let y1 = r.y + r.h;
  const px = clamp(Math.round(p.x), 0, sw);
  const py = clamp(Math.round(p.y), 0, sh);
  if (h.includes('w')) x0 = Math.min(px, x1 - min);
  if (h.includes('e')) x1 = Math.max(px, x0 + min);
  if (h.includes('n')) y0 = Math.min(py, y1 - min);
  if (h.includes('s')) y1 = Math.max(py, y0 + min);
  return clampRect({ x: x0, y: y0, w: x1 - x0, h: y1 - y0 }, sw, sh, min);
}

/** 屏幕坐标命中矩形的哪个控制点（tol 为屏幕像素；小选框自动收窄容差避免遮挡内部拖动） */
export function hitHandle(v: View, r: Rect, p: Pt, tol = 7): Handle | 'move' | null {
  if (r.w <= 0 || r.h <= 0) return null;
  const s = rectToScreen(v, r);
  const edgeTol = Math.min(tol, Math.max(3, Math.min(s.w, s.h) * 0.25));
  const nearL = Math.abs(p.x - s.x) <= edgeTol;
  const nearR = Math.abs(p.x - (s.x + s.w)) <= edgeTol;
  const nearT = Math.abs(p.y - s.y) <= edgeTol;
  const nearB = Math.abs(p.y - (s.y + s.h)) <= edgeTol;
  const inX = p.x >= s.x - edgeTol && p.x <= s.x + s.w + edgeTol;
  const inY = p.y >= s.y - edgeTol && p.y <= s.y + s.h + edgeTol;
  if (!inX || !inY) return null;
  if (nearT && nearL) return 'nw';
  if (nearT && nearR) return 'ne';
  if (nearB && nearL) return 'sw';
  if (nearB && nearR) return 'se';
  if (nearT) return 'n';
  if (nearB) return 's';
  if (nearL) return 'w';
  if (nearR) return 'e';
  if (p.x > s.x && p.x < s.x + s.w && p.y > s.y && p.y < s.y + s.h) return 'move';
  return null;
}

export function area(r: Rect) {
  return Math.max(0, r.w) * Math.max(0, r.h);
}

export function intersect(a: Rect, b: Rect): Rect {
  const x = Math.max(a.x, b.x);
  const y = Math.max(a.y, b.y);
  const x1 = Math.min(a.x + a.w, b.x + b.w);
  const y1 = Math.min(a.y + a.h, b.y + b.h);
  return { x, y, w: Math.max(0, x1 - x), h: Math.max(0, y1 - y) };
}

export function iou(a: Rect, b: Rect) {
  const i = area(intersect(a, b));
  const u = area(a) + area(b) - i;
  return u > 0 ? i / u : 0;
}

/** inner 有多少比例落在 outer 内 */
export function coverage(inner: Rect, outer: Rect) {
  const a = area(inner);
  return a > 0 ? area(intersect(inner, outer)) / a : 0;
}

/** 预览图像素 → 源像素（预览可能被后端缩小编码） */
export function previewToSourceScale(previewW: number, sourceW: number) {
  return sourceW / previewW;
}
