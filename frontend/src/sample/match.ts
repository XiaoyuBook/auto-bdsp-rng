/**
 * 样例匹配器：在浏览器里对样例帧做归一化互相关（与 cv2.TM_CCOEFF_NORMED 同义），
 * 让开发预览中的 ROI / 模板调整得到真实可验证的反馈。真实环境中由后端计算并通过 overlay 事件下发。
 *
 * 模板按「来源帧 + 源像素矩形」保存；每份配置、每个草稿各自一份，互不影响。
 */
import type { Rect } from '../contract/types';

const DS = 4; // 源像素 → 匹配网格的降采样倍率

export interface Template {
  rect: Rect;
  url: string;
  data: Float32Array;
  w: number;
  h: number;
  norm: number;
}

export class SampleMatcher {
  private gray: Float32Array | null = null;
  private gw = 0;
  private gh = 0;
  private img: HTMLImageElement | null = null;
  ready: Promise<void>;

  constructor(
    url: string,
    private sw: number,
    sh: number,
  ) {
    this.ready = new Promise((resolve) => {
      const img = new Image();
      img.onload = () => {
        this.gw = Math.round(sw / DS);
        this.gh = Math.round(sh / DS);
        const c = document.createElement('canvas');
        c.width = this.gw;
        c.height = this.gh;
        const ctx = c.getContext('2d', { willReadFrequently: true })!;
        ctx.drawImage(img, 0, 0, this.gw, this.gh);
        const d = ctx.getImageData(0, 0, this.gw, this.gh).data;
        this.gray = new Float32Array(this.gw * this.gh);
        for (let i = 0; i < this.gray.length; i++) this.gray[i] = 0.299 * d[i * 4] + 0.587 * d[i * 4 + 1] + 0.114 * d[i * 4 + 2];
        this.img = img;
        resolve();
      };
      // 中文注释：开发样例资源缺失时也要结束初始化，配置列表等非画面功能不能永久等待。
      img.onerror = () => resolve();
      img.onabort = () => resolve();
      img.src = url;
    });
  }

  /** 从原始帧裁出模板：缩略图按源像素 1:1 输出，只含游戏像素 */
  makeTemplate(r: Rect): Template | null {
    if (!this.gray || !this.img) return null;
    const x0 = Math.round(r.x / DS);
    const y0 = Math.round(r.y / DS);
    const w = Math.max(2, Math.round(r.w / DS));
    const h = Math.max(2, Math.round(r.h / DS));
    const data = new Float32Array(w * h);
    let sum = 0;
    for (let y = 0; y < h; y++)
      for (let x = 0; x < w; x++) {
        const v = this.gray[Math.min(this.gh - 1, y0 + y) * this.gw + Math.min(this.gw - 1, x0 + x)];
        data[y * w + x] = v;
        sum += v;
      }
    const mean = sum / data.length;
    let n = 0;
    for (let i = 0; i < data.length; i++) {
      data[i] -= mean;
      n += data[i] * data[i];
    }
    const c = document.createElement('canvas');
    c.width = r.w;
    c.height = r.h;
    const k = this.img.naturalWidth / this.sw;
    const g = c.getContext('2d')!;
    g.imageSmoothingEnabled = false;
    g.drawImage(this.img, r.x * k, r.y * k, r.w * k, r.h * k, 0, 0, r.w, r.h);
    return { rect: { ...r }, url: c.toDataURL('image/png'), data, w, h, norm: Math.sqrt(n) };
  }

  /** 返回 ROI 内最佳匹配分数与位置（源像素）。无法计算时 score 缺省并给出原因 */
  match(roi: Rect, t: Template | null | undefined): { score?: number; at?: Rect; reason?: string } {
    if (!this.gray) return { reason: '等待视频首帧' };
    if (!t) return { reason: '尚未截取眼睛模板' };
    const rx = Math.max(0, Math.floor(roi.x / DS));
    const ry = Math.max(0, Math.floor(roi.y / DS));
    const rw = Math.min(this.gw - rx, Math.floor(roi.w / DS));
    const rh = Math.min(this.gh - ry, Math.floor(roi.h / DS));
    if (rw < t.w || rh < t.h) return { reason: 'ROI 比眼睛模板小，无法匹配' };
    const step = (rw - t.w) * (rh - t.h) > 40000 ? 2 : 1;
    let best = -1;
    let bx = 0;
    let by = 0;
    const g = this.gray;
    const W = this.gw;
    const n = t.w * t.h;
    for (let oy = 0; oy <= rh - t.h; oy += step)
      for (let ox = 0; ox <= rw - t.w; ox += step) {
        let s = 0;
        let s2 = 0;
        let st = 0;
        for (let y = 0; y < t.h; y++) {
          const row = (ry + oy + y) * W + rx + ox;
          const trow = y * t.w;
          for (let x = 0; x < t.w; x++) {
            const v = g[row + x];
            s += v;
            s2 += v * v;
            st += v * t.data[trow + x];
          }
        }
        const varI = s2 - (s * s) / n;
        if (varI <= 1e-6 || t.norm <= 1e-6) continue;
        const ncc = st / (Math.sqrt(varI) * t.norm);
        if (ncc > best) {
          best = ncc;
          bx = ox;
          by = oy;
        }
      }
    return {
      score: Math.max(0, Math.min(1, best)),
      at: { x: (rx + bx) * DS, y: (ry + by) * DS, w: t.w * DS, h: t.h * DS },
    };
  }
}
