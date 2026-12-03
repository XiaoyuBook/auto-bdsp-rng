/**
 * 样例匹配器：在浏览器里对样例帧做归一化互相关（与 cv2.TM_CCOEFF_NORMED 同义），
 * 让开发预览中的 ROI / 模板调整得到真实可验证的反馈。真实环境中由后端计算并通过 overlay 事件下发。
 */
import type { Rect } from '../contract/types';

const DS = 4; // 源像素 → 匹配网格的降采样倍率

export class SampleMatcher {
  private gray: Float32Array | null = null;
  private gw = 0;
  private gh = 0;
  private tpl: { data: Float32Array; w: number; h: number; mean: number; norm: number } | null = null;
  ready: Promise<void>;
  templateUrl = '';

  constructor(
    url: string,
    private sw: number,
    _sh: number,
    tplRect: Rect,
  ) {
    this.ready = new Promise((resolve) => {
      const img = new Image();
      img.onload = () => {
        this.gw = Math.round(sw / DS);
        this.gh = Math.round(_sh / DS);
        const c = document.createElement('canvas');
        c.width = this.gw;
        c.height = this.gh;
        const ctx = c.getContext('2d', { willReadFrequently: true })!;
        ctx.drawImage(img, 0, 0, this.gw, this.gh);
        const d = ctx.getImageData(0, 0, this.gw, this.gh).data;
        this.gray = new Float32Array(this.gw * this.gh);
        for (let i = 0; i < this.gray.length; i++) this.gray[i] = 0.299 * d[i * 4] + 0.587 * d[i * 4 + 1] + 0.114 * d[i * 4 + 2];
        this.img = img;
        this.setTemplate(tplRect);
        resolve();
      };
      img.src = url;
    });
  }
  private img: HTMLImageElement | null = null;

  setTemplate(r: Rect) {
    if (!this.gray) return;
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
    this.tpl = { data, w, h, mean, norm: Math.sqrt(n) };
    if (this.img) {
      const c = document.createElement('canvas');
      c.width = r.w;
      c.height = r.h;
      const sx = this.img.naturalWidth / this.sw;
      c.getContext('2d')!.drawImage(this.img, r.x * sx, r.y * sx, r.w * sx, r.h * sx, 0, 0, r.w, r.h);
      this.templateUrl = c.toDataURL('image/png');
    }
  }

  get templateSize() {
    return this.tpl ? { w: this.tpl.w * DS, h: this.tpl.h * DS } : { w: 0, h: 0 };
  }

  /** 返回 ROI 内最佳匹配分数与位置（源像素） */
  match(roi: Rect): { score: number; at?: Rect; reason?: string } {
    if (!this.gray || !this.tpl) return { score: 0, reason: '模板未就绪' };
    const t = this.tpl;
    const rx = Math.max(0, Math.floor(roi.x / DS));
    const ry = Math.max(0, Math.floor(roi.y / DS));
    const rw = Math.min(this.gw - rx, Math.floor(roi.w / DS));
    const rh = Math.min(this.gh - ry, Math.floor(roi.h / DS));
    if (rw < t.w || rh < t.h) return { score: 0, reason: 'ROI 比眼睛模板小' };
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
