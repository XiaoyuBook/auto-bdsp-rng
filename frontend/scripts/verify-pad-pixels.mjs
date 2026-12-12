// 先构建前端，再运行 node frontend/scripts/verify-pad-pixels.mjs；可用 EDGE 指定 Chromium 路径。
import assert from 'node:assert/strict';
import { readdir } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright-core';

const dist = new URL('../dist/', import.meta.url);
const assets = await readdir(new URL('assets/', dist));
const executablePath = process.env.EDGE ?? 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe';
const browser = await chromium.launch({ executablePath });
try {
  // 给浏览器提供实际发布的 HTML、脚本和样式。只从构建产物读取，整个测试无需启动服务器。
  const context = await browser.newContext({ viewport: { width: 100, height: 100 } });
  await context.route('**/*', (route) => {
    const { pathname } = new URL(route.request().url());
    const file = pathname === '/' ? 'index.html' : pathname.slice(1);
    if (file !== 'index.html' && !assets.some(name => file === `assets/${name}`)) return route.abort();
    return route.fulfill({ path: fileURLToPath(new URL(file, dist)) });
  });
  // 生产构建不暴露内部 store。测试通过最小 Tauri 事件桥驱动真实宿主连接路径，覆盖启用和待机两种状态。
  await context.addInitScript(() => {
    let receive;
    const snapshot = {
      sessionEpoch: 'pixel-check',
      watermarks: {},
      cursors: {},
      snapshot: [
        { type: 'hello', sample: false, version: 'pixel-check' },
        { type: 'devices', devices: { video: { status: 'disconnected' }, easycon: { status: 'connected', port: 'pixel-check' }, cameras: [], ports: ['pixel-check'] } },
        { type: 'controller.keyboard', state: { available: true, enabled: false } },
      ],
    };
    window.__TAURI_INTERNALS__ = {
      invoke(command) {
        if (command === 'host_snapshot') return Promise.resolve(snapshot);
        return Promise.resolve(null);
      },
    };
    window.__TAURI__ = {
      event: {
        listen(_name, handler) {
          receive = handler;
          return Promise.resolve(() => { receive = undefined; });
        },
      },
    };
    window.__padSetKeyboard = (enabled) => receive?.({ payload: { type: 'controller.keyboard', state: { available: true, enabled } } });
  });
  const page = await context.newPage();
  await page.goto('https://pad.test/#/pad');
  await page.getByTestId('pad-overlay').waitFor();
  const colors = [];
  for (const enabled of [true, false]) {
    await page.evaluate(enabled => window.__padSetKeyboard(enabled), enabled);
    await page.locator(`[data-testid="pad-overlay"][data-active="${enabled}"]`).waitFor();
    const png = await page.screenshot({ omitBackground: true });
    const pixels = await page.evaluate(async data => {
      const image = new Image();
      image.src = `data:image/png;base64,${data}`;
      await image.decode();
      const ctx = document.createElement('canvas').getContext('2d');
      ctx.drawImage(image, 0, 0);
      const rgba = (x, y) => Array.from(ctx.getImageData(x, y, 1, 1).data);
      const dataRGBA = ctx.getImageData(0, 0, 100, 100).data;
      let antialiased = 0;
      for (let i = 3; i < dataRGBA.length; i += 4) if (dataRGBA[i] > 0 && dataRGBA[i] < 255) antialiased++;
      return {
        body: [rgba(12, 48), rgba(50, 48), rgba(88, 48)],
        corners: [rgba(0, 0), rgba(99, 0), rgba(0, 99), rgba(99, 99)],
        antialiased,
      };
    }, png.toString('base64'));
    assert.deepEqual(pixels.corners.map(p => p[3]), [0, 0, 0, 0], '轮廓外应能看见桌面');
    assert.deepEqual(pixels.body.map(p => p[3]), [255, 255, 255], '左壳、中央握把、右壳应完全盖住其下的标题文字');
    assert.ok(pixels.antialiased > 0, '边缘应保留抗锯齿');
    colors.push(pixels.body[0]);
    console.log(`PASS ${enabled ? '启用' : '待机'}，左壳 RGBA=${pixels.body[0]}，边缘半透明像素 ${pixels.antialiased}`);
  }
  assert.ok(colors[0][2] > colors[1][2], '待机蓝壳应比启用时更暗');
  assert.ok(colors[0][2] - colors[0][0] > colors[1][2] - colors[1][0], '待机外壳应降低饱和度');
} finally {
  await browser.close();
}
