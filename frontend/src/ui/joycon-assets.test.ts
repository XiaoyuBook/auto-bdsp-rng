import { expect, it } from 'vitest';

// 前端 tsconfig 不带 Node 类型；测试在 Node 里运行，按需取 fs 读原始字节。
const { readFileSync } = await import('node:fs' as string) as { readFileSync(path: URL): Uint8Array };

/** 最小 PNG 解码：只支持 8 位 RGBA、非隔行，返回逐像素 RGBA。 */
async function decodeRgbaPng(bytes: Uint8Array) {
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  let offset = 8;
  let width = 0;
  let height = 0;
  const idat: Uint8Array[] = [];
  while (offset < bytes.length) {
    const length = view.getUint32(offset);
    const type = String.fromCharCode(...bytes.subarray(offset + 4, offset + 8));
    const body = bytes.subarray(offset + 8, offset + 8 + length);
    if (type === 'IHDR') {
      width = view.getUint32(offset + 8);
      height = view.getUint32(offset + 12);
      expect([body[8], body[9], body[12]], '只支持 8 位 RGBA 非隔行').toEqual([8, 6, 0]);
    } else if (type === 'IDAT') idat.push(body);
    offset += 12 + length;
  }
  const zipped = new Uint8Array(idat.reduce((n, part) => n + part.length, 0));
  idat.reduce((at, part) => { zipped.set(part, at); return at + part.length; }, 0);
  const raw = new Uint8Array(await new Response(new Blob([zipped]).stream().pipeThrough(new DecompressionStream('deflate'))).arrayBuffer());
  const stride = width * 4;
  const out = new Uint8Array(height * stride);
  for (let y = 0; y < height; y++) {
    const filter = raw[y * (stride + 1)];
    for (let i = 0; i < stride; i++) {
      const x = raw[y * (stride + 1) + 1 + i];
      const a = i >= 4 ? out[y * stride + i - 4] : 0;
      const b = y > 0 ? out[(y - 1) * stride + i] : 0;
      const c = i >= 4 && y > 0 ? out[(y - 1) * stride + i - 4] : 0;
      const p = a + b - c;
      const pa = Math.abs(p - a); const pb = Math.abs(p - b); const pc = Math.abs(p - c);
      const paeth = pa <= pb && pa <= pc ? a : pb <= pc ? b : c;
      const predictor = [0, a, b, (a + b) >> 1, paeth][filter];
      out[y * stride + i] = (x + predictor) & 0xff;
    }
  }
  return { width, height, pixel: (x: number, y: number) => Array.from(out.subarray((y * width + x) * 4, (y * width + x) * 4 + 4)) };
}

const body = await decodeRgbaPng(readFileSync(new URL('../assets/vpad/JoyCon.png', import.meta.url)));

/** 紧贴全透明像素的可见像素：手柄外轮廓的最外一圈。 */
function outerEdge() {
  const edge: Array<[number, number]> = [];
  for (let y = 0; y < body.height; y++) {
    for (let x = 0; x < body.width; x++) {
      if (body.pixel(x, y)[3] === 0) continue;
      const touches = [[1, 0], [-1, 0], [0, 1], [0, -1]].some(([dx, dy]) => {
        const nx = x + dx; const ny = y + dy;
        return nx < 0 || ny < 0 || nx >= body.width || ny >= body.height || body.pixel(nx, ny)[3] === 0;
      });
      if (touches) edge.push([x, y]);
    }
  }
  return edge;
}

const over = ([r, g, b, a]: number[], bg: number[]) => [r, g, b].map((c, i) => (c * a + bg[i] * (255 - a)) / 255);
const luma = ([r, g, b]: number[]) => 0.2126 * r + 0.7152 * g + 0.0722 * b;

function seeded(seed: number) {
  let s = seed >>> 0;
  return () => ((s = (Math.imul(s, 1664525) + 1013904223) >>> 0) / 2 ** 32);
}

// 原反例：外缘残留了白底抗锯齿的不透明浅灰 (200,200,200,255)，深色画面上露出一圈白边与台阶。
it('手柄机身外缘在任意底色上都不比底色更亮（无白边）', () => {
  const edge = outerEdge();
  expect(edge.length).toBeGreaterThan(200);
  expect(luma(over(body.pixel(19, 3), [0, 0, 0]))).toBeLessThanOrEqual(1);
  const random = seeded(20261219);
  const backgrounds = [[0, 0, 0], [30, 31, 35], [255, 255, 255],
    ...Array.from({ length: 200 }, () => [0, 0, 0].map(() => Math.floor(random() * 256)))];
  for (const bg of backgrounds) {
    for (const [x, y] of edge) {
      const shown = over(body.pixel(x, y), bg);
      expect(luma(shown), `底色 ${bg} 像素 (${x},${y}) ${body.pixel(x, y)}`).toBeLessThanOrEqual(luma(bg) + 1);
    }
  }
});

it('手柄机身外缘带有半透明过渡，而不是只有全透明与不透明两档', () => {
  const partial = outerEdge().filter(([x, y]) => { const a = body.pixel(x, y)[3]; return a > 0 && a < 255; });
  expect(partial.length).toBeGreaterThan(100);
  // 过渡像素是纯黑加透明度（还原白底上的黑轮廓抗锯齿），白底合成与原图一致。
  for (const [x, y] of partial) expect(body.pixel(x, y).slice(0, 3)).toEqual([0, 0, 0]);
});
