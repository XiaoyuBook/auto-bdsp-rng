// 精灵图标是 68×56 的像素图，实际图案只占其中一块且位置各不相同。
// 显示时先裁到不透明区域，再按整数倍放大并居中，像素才不会被拉得大小不一。

export interface Bounds { x: number; y: number; w: number; h: number }

/** RGBA 像素中 alpha 大于 0 的最小外接矩形；全透明时返回 null。 */
export function alphaBounds(data: ArrayLike<number>, width: number, height: number): Bounds | null {
  let minX = width, minY = height, maxX = -1, maxY = -1;
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      if (data[(y * width + x) * 4 + 3] > 0) {
        if (x < minX) minX = x;
        if (x > maxX) maxX = x;
        if (y < minY) minY = y;
        if (y > maxY) maxY = y;
      }
    }
  }
  return maxX < 0 ? null : { x: minX, y: minY, w: maxX - minX + 1, h: maxY - minY + 1 };
}

export interface PixelFit {
  /** 放大倍数。放得下时为不小于 1 的整数，图案比显示框还大时才按比例缩小。 */
  scale: number;
  /** 绘制位置与尺寸，单位为画布像素（已乘设备像素比），均为整数。 */
  dx: number;
  dy: number;
  dw: number;
  dh: number;
}

/**
 * 把 `art` 大小的图案放进 `boxW × boxH` 的画布（画布像素）。
 * `fill` 为图案最多占显示框的比例，留出一圈呼吸空间。
 */
export function fitPixelArt(art: { w: number; h: number }, boxW: number, boxH: number, fill = 1): PixelFit {
  const maxW = Math.max(1, Math.floor(boxW * fill));
  const maxH = Math.max(1, Math.floor(boxH * fill));
  const ratio = Math.min(maxW / art.w, maxH / art.h);
  const scale = ratio >= 1 ? Math.floor(ratio) : ratio;
  const dw = Math.max(1, Math.round(art.w * scale));
  const dh = Math.max(1, Math.round(art.h * scale));
  return { scale, dw, dh, dx: Math.floor((boxW - dw) / 2), dy: Math.floor((boxH - dh) / 2) };
}
