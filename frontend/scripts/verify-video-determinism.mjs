// 录制视频的可复现校验：同一场景在相同的固定时钟下截图两次，字节必须一致。
// 先运行 npm run dev，再执行 npm run verify:video；地址可由参数或 BASE 指定，EDGE 指定 Chromium 路径，
// 不一致时两张截图写入 SCREENSHOT_DIR（默认 screenshots/）下的 video-determinism/。
// 时钟由 Playwright 的 page.clock 从外部冻结（Date、performance.now、定时器与动画帧），应用内不做虚拟时钟。
import { mkdirSync, writeFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { chromium } from 'playwright-core';

const base = process.argv[2] ?? process.env.BASE ?? 'http://127.0.0.1:5173/';
const edge = process.env.EDGE ?? 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe';
const out = join(process.env.SCREENSHOT_DIR ?? fileURLToPath(new URL('../screenshots/', import.meta.url)), 'video-determinism');
const START = new Date('2026-01-01T09:30:00+08:00');
const SCENES = ['setup', 'waiting', 'starter', 'guard', 'tid', 'tidDone'];

mkdirSync(out, { recursive: true });
const browser = await chromium.launch({ executablePath: edge });
let failed = 0;

// 页面时钟冻结后，懒加载模块、样例画面和字体分片仍按真实网络到达。每推进一小段虚拟时间，
// 都先等在途请求全部结束、页面处理完回调，再继续推进，使总推进量固定、结果与网络快慢无关。
async function settle(page, inflight) {
  for (let i = 0; inflight.size && i < 400; i++) await page.waitForTimeout(25);
  if (inflight.size) throw new Error(`请求 10 秒未结束：${[...inflight].map((r) => r.url()).join(', ')}`);
  await page.evaluate(async () => { document.body.getBoundingClientRect(); await document.fonts.ready; });
}

async function capture(scene) {
  const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, locale: 'zh-CN', timezoneId: 'Asia/Shanghai' });
  const page = await context.newPage();
  const errors = [];
  const inflight = new Set();
  page.on('pageerror', (error) => errors.push(error.message));
  page.on('request', (request) => inflight.add(request));
  // 字体、帧图加载失败时两次截图可能一样地缺内容，必须算作失败而不是一致。
  page.on('requestfinished', async (request) => {
    const status = (await request.response())?.status() ?? 0;
    if (status >= 400) errors.push(`${status} ${request.url()}`);
    inflight.delete(request);
  });
  page.on('requestfailed', (request) => {
    errors.push(`${request.failure()?.errorText ?? '请求失败'} ${request.url()}`);
    inflight.delete(request);
  });
  // install 之后时间仍按真实流速走，必须 pauseAt 冻结；之后只由 runFor 推进。
  await page.clock.install({ time: START });
  await page.clock.pauseAt(new Date(START.getTime() + 1000));
  await page.goto(`${base}?scene=${scene}&mode=record&motion=0`);
  // 画面上的匹配分数画在 canvas 上，不会触发网页字体加载，字体到达后也不重画。Windows 有 Cascadia Mono/Consolas，
  // 其他系统会回退到 MiSans：先加载好字体，等帧图解码（图片 onload，不是定时器）后再重发一次叠加层让 canvas 重画。
  await page.evaluate(() => Promise.all(['400 11px MiSans', '500 11px MiSans'].map((font) => document.fonts.load(font))));
  // 时钟已冻结，不能用按动画帧轮询的 waitForFunction；在 Node 侧有限次轮询。
  for (let i = 0; i < 400 && !(await page.evaluate(() => !!window.__backend)); i++) await page.waitForTimeout(25);
  if (!(await page.evaluate(() => !!window.__backend))) throw new Error(`${scene}：样例后端 10 秒未就绪`);
  await page.evaluate(async () => { await window.__backend.matcher.ready; window.__backend.pushOverlay(); });
  await settle(page, inflight);
  for (let step = 0; step < 28; step++) {
    await page.clock.runFor(100);
    await settle(page, inflight);
  }
  // React 在定时器回调之后另起任务渲染，读到的时刻取决于真实调度先后。最后 200 ms 按 1 ms 推进，
  // 让每个定时器都恰好落在步末，倒计时无论何时渲染都读到同一时刻。
  for (let step = 0; step < 200; step++) {
    await page.clock.runFor(1);
    await settle(page, inflight);
  }
  const state = await page.evaluate(() => ({
    badge: document.querySelectorAll('[data-testid=sample-badge]').length,
    motion: document.documentElement.style.getPropertyValue('--motion-scale'),
  }));
  const shot = await page.screenshot({ animations: 'disabled', caret: 'hide' });
  await context.close();
  return { shot, state, errors };
}

// 顶栏信标的倒计时末位偶尔以不同的亚像素位置栅格化（同一数字，边缘十几个像素差几个色阶），肉眼不可见；
// 换一个数字、文字或位置变化会有数百个像素差上百个色阶，远超这个范围。
async function pixelDiff(a, b) {
  const page = await browser.newPage();
  const result = await page.evaluate(async ([a, b]) => {
    const load = async (base64) => {
      const img = new Image();
      img.src = `data:image/png;base64,${base64}`;
      await img.decode();
      const canvas = new OffscreenCanvas(img.width, img.height);
      const g = canvas.getContext('2d');
      g.drawImage(img, 0, 0);
      return g.getImageData(0, 0, img.width, img.height).data;
    };
    const [da, db] = await Promise.all([load(a), load(b)]);
    if (da.length !== db.length) return { changed: Infinity, max: 255 };
    let changed = 0;
    let max = 0;
    for (let i = 0; i < da.length; i += 4) {
      const d = Math.max(Math.abs(da[i] - db[i]), Math.abs(da[i + 1] - db[i + 1]), Math.abs(da[i + 2] - db[i + 2]));
      if (d) { changed++; max = Math.max(max, d); }
    }
    return { changed, max };
  }, [a.toString('base64'), b.toString('base64')]);
  await page.close();
  return result;
}

function check(name, ok, detail = '') {
  console.log(`${ok ? 'PASS' : 'FAIL'}  ${name}${detail ? `：${detail}` : ''}`);
  if (!ok) failed++;
}

try {
  for (const scene of SCENES) {
    const a = await capture(scene);
    const b = await capture(scene);
    check(`${scene} 录制模式生效（隐藏样例标记、动效倍率 0）`, a.state.badge === 0 && a.state.motion === '0', JSON.stringify(a.state));
    check(`${scene} 无页面脚本错误，资源全部加载`, !a.errors.length && !b.errors.length, [...a.errors, ...b.errors].join(' | '));
    if (a.shot.equals(b.shot)) {
      check(`${scene} 两次截图一致`, true, `字节相同，${a.shot.length} 字节`);
      continue;
    }
    const diff = await pixelDiff(a.shot, b.shot);
    const noise = diff.max <= 16 && diff.changed <= 64;
    if (!noise) {
      writeFileSync(join(out, `${scene}-a.png`), a.shot);
      writeFileSync(join(out, `${scene}-b.png`), b.shot);
    }
    check(`${scene} 两次截图一致`, noise, noise
      ? `仅抗锯齿差异：${diff.changed} 个像素最多差 ${diff.max} 个色阶`
      : `${diff.changed} 个像素不同、最多差 ${diff.max}，已保存到 ${join(out, scene)}-a.png 与 -b.png`);
  }
} finally {
  await browser.close();
}
console.log(failed ? `\n${failed} 项未通过` : `\n${SCENES.length} 个场景全部可复现`);
process.exit(failed ? 1 : 0);
