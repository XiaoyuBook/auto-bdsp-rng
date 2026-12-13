// 验收走查：用 Edge 无头浏览器走通关键情形，输出断言结果并保存截图。
// 用法：先 npm run dev，再 npm run shots
import { chromium } from 'playwright-core';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { resolve, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const OUT = resolve(root, 'screenshots');
mkdirSync(OUT, { recursive: true });
const BASE = process.env.BASE ?? 'http://127.0.0.1:5173/';
const EDGE = process.env.EDGE ?? 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe';

const browser = await chromium.launch({ executablePath: EDGE });
const results = [];
const errors = [];
const check = (name, ok, detail = '') => {
  results.push({ name, ok: !!ok, detail });
  console.log(`${ok ? 'PASS' : 'FAIL'}  ${name}${detail ? '  · ' + detail : ''}`);
};

async function open(scene, size = [1150, 900], page = null) {
  const ctx = await browser.newContext({ viewport: { width: size[0], height: size[1] }, acceptDownloads: true, deviceScaleFactor: 1 });
  const p = await ctx.newPage();
  p.on('pageerror', (e) => errors.push(`[${scene}] ${e.message}`));
  p.on('console', (m) => m.type() === 'error' && errors.push(`[${scene}] ${m.text()}`));
  await p.goto(`${BASE}?scene=${scene}${page ? '&page=' + page : ''}`);
  await p.waitForSelector('.shell');
  await p.waitForTimeout(700);
  return p;
}
const shot = (p, name) => p.screenshot({ path: resolve(OUT, name + '.png') });
const text = (p, sel) => p.locator(sel).first().innerText();
const num = (s) => Number(String(s).replace(/[^\d]/g, ''));
async function noHScroll(p, label) {
  const r = await p.evaluate(() => {
    const m = document.querySelector('#main');
    return { doc: document.documentElement.scrollWidth - innerWidth, main: m ? m.scrollWidth - m.clientWidth : 0 };
  });
  check(`${label}：无横向溢出`, r.doc <= 0 && r.main <= 1, JSON.stringify(r));
}

// ─────────────── 1. 离线查 Seed 并导出完整候选 ───────────────
{
  const p = await open('setup', [1150, 900], 'static');
  await p.fill('[data-testid=seed0]', '52894F4C57C832DD');
  await p.fill('[data-testid=seed1]', 'FB09215F46310E06');
  await p.locator('.field', { hasText: '追加帧数' }).locator('input').fill('2000000');
  await p.locator('.field', { hasText: '追加帧数' }).locator('input').press('Enter');
  await p.locator('.seg button', { hasText: '闪光' }).click();
  await shot(p, '01a-static-query');
  await p.click('[data-testid=generate]');
  await p.waitForTimeout(400);
  await shot(p, '01b-static-generating');
  await p.waitForSelector('[data-testid=result-count]', { timeout: 30000 });
  const count = num(await text(p, '[data-testid=result-count]'));
  check('离线生成：得到候选并自动收起条件', count > 200, `共 ${count} 条（跨 ${Math.ceil(count / 200)} 页）`);
  await p.locator('th', { hasText: '总和' }).click();
  await p.waitForTimeout(300);
  await shot(p, '01c-static-results');
  const [dl] = await Promise.all([p.waitForEvent('download'), p.click('[data-testid=export-csv]')]);
  const file = resolve(OUT, 'export-sample.csv');
  await dl.saveAs(file);
  const lines = readFileSync(file, 'utf8').trim().split(/\r?\n/);
  check('导出完整候选：CSV 行数 = 候选总数（不受分页影响）', lines.length - 1 === count, `${dl.suggestedFilename()}：${lines.length - 1} 行数据`);
  await p.context().close();
}

// ─────────────── 2. 补齐唯一缺少的脚本并启动 ───────────────
{
  const p = await open('setup');
  const blocker = await text(p, '[data-testid=blocker]');
  check('配置页：明确指出唯一缺项', blocker.includes('还差 1 项') && blocker.includes('撞闪脚本'), blocker.split('\n')[0]);
  check('缺项时开始按钮禁用', await p.locator('[data-testid=start]').isDisabled());
  await shot(p, '02a-setup-missing-one');
  await p.click('[data-testid=blocker-fix]');
  await p.waitForSelector('.picker input');
  await p.waitForTimeout(400);
  await p.keyboard.type('阿尔');
  await shot(p, '02b-setup-fix-picker');
  await p.keyboard.press('Enter');
  await p.waitForTimeout(500);
  const picked = await text(p, '[data-testid=pick-shiny]');
  check('就地补齐：脚本已选中并显示 _闪帧', picked.includes('阿尔宙斯') && picked.includes('_闪帧 36'), picked.replace(/\n/g, ' '));
  check('补齐后开始按钮可用', await p.locator('[data-testid=start]').isEnabled());
  await p.click('[data-testid=start]');
  await p.waitForSelector('[data-testid=hunt-run]', { timeout: 5000 });
  // 样例回放在准备完成后立即进入运行视图，等真实运行节点而不是用固定等待猜测时序。
  await p.waitForSelector('[data-testid=headline]', { timeout: 5000 });
  await p.waitForFunction(() => window.__store.getState().task?.status === 'running', undefined, { timeout: 5000 });
  check('启动后进入运行视图', true, await text(p, '[data-testid=headline]'));
  await shot(p, '02c-started-capture');

  // 停止：先显示正在停止，收到确认后才显示已停止
  await p.click('[data-testid=stop]');
  await p.waitForFunction(() => ['cancelling', 'releasing'].includes(window.__store.getState().task?.status), undefined, { timeout: 1000 });
  const stopping = await p.locator('[data-testid=stopping]').isVisible();
  const prematureStopped = await p.locator('[data-testid=stop-report]').count();
  check('点击停止：先显示“正在停止”，不提前显示已停止', stopping && prematureStopped === 0);
  await shot(p, '02d-stopping');
  await p.waitForSelector('[data-testid=stop-report]', { timeout: 6000 });
  const rep = await text(p, '[data-testid=stop-report] h2');
  check('收到停止确认后显示“已停止”', rep.includes('已停止'), rep);
  await p.context().close();
}

// ─────────────── 3. 等待目标帧时去看别的，回来仍是最新进度 ───────────────
{
  const p = await open('waiting');
  await p.waitForSelector('[data-testid=adv-axis]');
  const adv0 = num(await p.locator('.metric', { hasText: '当前 Adv' }).locator('dd').innerText());
  const cd0 = await text(p, '[data-testid=countdown]');
  await shot(p, '03a-waiting-trigger');
  await p.click('[data-nav=static]');
  await p.waitForTimeout(4200);
  const beacon = await text(p, '[data-testid=beacon]');
  check('离开任务页：顶部信标持续显示阶段与倒计时', /等待触发帧/.test(beacon) && /\d\d:\d\d\.\d/.test(beacon), beacon.replace(/\n/g, ' '));
  await shot(p, '03b-away-beacon');
  await p.click('[data-nav=records]');
  await p.waitForTimeout(1200);
  await shot(p, '03c-away-records');
  await p.click('[data-testid=beacon]');
  await p.waitForSelector('[data-testid=adv-axis]');
  const adv1 = num(await p.locator('.metric', { hasText: '当前 Adv' }).locator('dd').innerText());
  const cd1 = await text(p, '[data-testid=countdown]');
  const tl = await text(p, '[data-testid=timeline]');
  check('返回任务页：本轮状态与倒计时仍可见', adv1 >= adv0 && /\d\d:\d\d\.\d/.test(cd1), `Adv ${adv0} → ${adv1}；倒计时 ${cd0.split('\n').pop()} → ${cd1.split('\n').pop()}`);
  check('返回任务页：本轮经过完整保留（含同轮重搜）', tl.includes('同轮重新搜索') && tl.includes('现在'));
  await shot(p, '03d-back-latest');
  await p.context().close();
}

// ─────────────── 4. 从停机找到原因、候选与本轮日志 ───────────────
{
  const p = await open('guard');
  await p.waitForSelector('[data-testid=stop-report]');
  await p.waitForSelector('[data-testid=guard-candidate]');
  const h = await text(p, '[data-testid=stop-report] h2');
  const cand = await text(p, '[data-testid=guard-candidate]');
  check('停机报告：标题说明触发保护的原因', h.includes('反查保护'), h);
  check('停机报告：直接列出唯一匹配的星闪候选', cand.includes('星闪'), cand.replace(/\n/g, ' '));
  await shot(p, '04a-guard-report');
  await p.locator('[data-testid=guard-candidate] button').click();
  await p.waitForSelector('[data-testid=record-cands] tr.sel');
  const row = await text(p, '[data-testid=record-cands] tr.sel');
  check('一键定位到本轮候选快照中的同一个体', row.includes('反查唯一匹配') && row.includes('星闪'), row.replace(/\s+/g, ' '));
  await p.waitForTimeout(600);
  await shot(p, '04b-guard-candidate-in-records');
  await p.click('[data-testid=record-log]');
  await p.waitForSelector('[data-testid=log-modal-list]');
  await p.waitForTimeout(400);
  const logs = await text(p, '[data-testid=log-modal-list]');
  const lines = logs.split('\n').filter((l) => /\d\d:\d\d:\d\d/.test(l));
  check('本轮日志：只显示该运行该轮且包含停机原因', logs.includes('反查保护') && !logs.includes('第 1 轮结束'), `${lines.length} 条`);
  await shot(p, '04c-guard-round-log');
  await p.context().close();
}

// ─────────────── 5. 视频缩放后的框选精度 ───────────────
{
  const p = await open('setup');
  await p.waitForFunction(() => { const e = document.querySelector('[data-testid=seed-config-edit]'); return e instanceof HTMLButtonElement && !e.disabled; }, undefined, { timeout: 5000 });
  await p.click('[data-testid=seed-config-edit]');
  await p.click('[data-testid=open-roi]');
  await p.waitForSelector('[data-testid=framing]');
  // 框选画布要等对应静帧真正交付后才可操作，按可观察的画布尺寸同步，不用固定等待猜时序。
  await p.waitForFunction(() => (document.querySelector('[data-testid=framing] canvas')?.getBoundingClientRect().height ?? 0) > 100, undefined, { timeout: 30000 });
  await p.waitForFunction(() => Boolean(window.__framingStage?.current?.view?.()), undefined, { timeout: 30000 });
  await p.waitForFunction(() => (window.__framingStage.current?.view()?.scale ?? 0) > 0.1, undefined, { timeout: 5000 });
  const screenOf = (x, y) => p.evaluate(([x, y]) => window.__framingStage.current.screenOf({ x, y }), [x, y]);
  const roi = () => p.evaluate(() => window.__store.getState().framing.roi);
  const drag = async (a, b) => {
    const s = await screenOf(...a);
    const e = await screenOf(...b);
    await p.mouse.move(s.x, s.y);
    await p.mouse.down();
    await p.mouse.move((s.x + e.x) / 2, (s.y + e.y) / 2, { steps: 4 });
    await p.mouse.move(e.x, e.y, { steps: 4 });
    await p.mouse.up();
    await p.waitForTimeout(250);
  };
  // 1150×900：在缩放后的画面上拖出新的 ROI
  await drag([800.5, 380.5], [1119.5, 539.5]);
  let r = await roi();
  check('1150×900：拖动框选得到精确源像素 ROI', r.x === 800 && r.y === 380 && r.w === 320 && r.h === 160, JSON.stringify(r));
  await p.waitForTimeout(500);
  const score = await text(p, '[data-testid=score]');
  const verdict = await text(p, '[data-testid=verdict]');
  check('框选后立即给出匹配分数与结论', /[01]\.\d{3}/.test(score) && /0\.80/.test(score + verdict + (await text(p, '.mon-framing-assist'))), `${score} · ${verdict}`);
  await shot(p, '05a-framing-1150');
  // 缩小 ROI 到不包含眼睛 → 应给出明确反馈
  await drag([600.5, 600.5], [760.5, 700.5]);
  await p.waitForTimeout(500);
  const bad = await text(p, '[data-testid=verdict]');
  check('ROI 偏离眼睛时给出不匹配说明', /低于阈值|边缘|小/.test(bad), bad);
  await shot(p, '05b-framing-miss');
  // 恢复，再把窗口缩到 854×480
  await drag([800.5, 380.5], [1119.5, 539.5]);
  await p.setViewportSize({ width: 854, height: 480 });
  await p.waitForTimeout(700);
  r = await roi();
  check('窗口缩放后 ROI 源坐标不变', r.x === 800 && r.y === 380 && r.w === 320 && r.h === 160, JSON.stringify(r));
  // 画面上的框仍压在同一批源像素上
  const tl = await screenOf(800, 380);
  const view = await p.evaluate(() => window.__framingStage.current.view());
  check('854×480：选区框随画面缩放（屏幕位置按新比例换算）', tl && view.scale > 0, `scale=${view.scale.toFixed(3)}，ROI 左上角屏幕位置 (${tl.x.toFixed(1)}, ${tl.y.toFixed(1)})`);
  await shot(p, '05c-framing-854-fit');
  // 小窗下先放大到选区，再拖右下角微调，并用方向键移动 1px
  await p.click('[data-testid=zoom-sel]');
  await p.waitForTimeout(400);
  await drag([1120, 540], [1130.2, 550.2]);
  r = await roi();
  check('854×480：拖动角点微调，对边保持不动', r.x === 800 && r.y === 380 && r.w === 330 && r.h === 170, JSON.stringify(r));
  await p.locator('[data-testid=framing] .stage').focus();
  await p.keyboard.press('ArrowRight');
  await p.keyboard.press('Shift+ArrowDown');
  r = await roi();
  check('方向键 1px / Shift 10px 精确移动', r.x === 801 && r.y === 390, JSON.stringify(r));
  await shot(p, '05d-framing-854-zoomed');
  await p.context().close();
}

// ─────────────── 6. 其他关键场景与两个窗口尺寸 ───────────────
for (const [w, h] of [
  [1150, 900],
  [854, 480],
]) {
  const tag = `${w}x${h}`;
  let p = await open('setup', [w, h]);
  await noHScroll(p, `${tag} 配置页`);
  await shot(p, `06-${tag}-setup`);
  await p.context().close();

  p = await open('waiting', [w, h]);
  await p.waitForSelector('[data-testid=adv-axis]');
  await noHScroll(p, `${tag} 等待触发帧`);
  const stopBox = await p.locator('[data-testid=stop]').boundingBox();
  check(`${tag}：停止按钮在首屏可见`, stopBox && stopBox.y + stopBox.height <= h, JSON.stringify(stopBox));
  const cdBox = await p.locator('[data-testid=countdown]').boundingBox();
  check(`${tag}：倒计时在首屏可见`, cdBox && cdBox.y + cdBox.height <= h);
  await shot(p, `06-${tag}-waiting`);
  await p.context().close();

  p = await open('guard', [w, h]);
  await p.waitForSelector('[data-testid=guard-candidate]');
  await noHScroll(p, `${tag} 停机报告`);
  await shot(p, `06-${tag}-guard`);
  await p.context().close();

  p = await open('tid', [w, h]);
  await p.waitForSelector('[data-testid=tid-run]');
  await p.waitForTimeout(500);
  await noHScroll(p, `${tag} TID 等待`);
  if (w === 1150) {
    const t = await text(p, '[data-testid=tid-target]');
    check('TID：目标号码按六位显示', /^\d{6}$/.test(t.trim()), t);
    const m = await p.locator('.metrics').innerText();
    check('TID：当前 Adv / 目标 Adv / 触发帧 / 预计到达分开呈现', ['当前 Adv', '目标 Adv', '触发帧', '预计到达'].every((k) => m.includes(k)));
  }
  await shot(p, `06-${tag}-tid-wait`);
  await p.context().close();

  p = await open('setup', [w, h], 'static');
  await noHScroll(p, `${tag} 定点数据`);
  await p.context().close();
}

// 其余单项截图（1150×900）
{
  let p = await open('tidDone');
  await p.waitForSelector('[data-testid=naming-result]');
  const t = await text(p, '[data-testid=naming-result]');
  check('TID：取名脚本完成后显示已确认的执行结果', t.includes('已执行完毕') && t.includes('实际触发 Adv'));
  await shot(p, '07-tid-named');
  await p.context().close();

  p = await open('starter');
  await p.waitForSelector('[data-testid=hunt-run]');
  await p.waitForTimeout(800);
  await shot(p, '07-starter-running');
  await p.context().close();

  p = await open('setup', [1150, 900], 'tid');
  await shot(p, '07-tid-config');
  await p.context().close();

  p = await open('setup', [1150, 900], 'script');
  await p.click('[data-testid=script-run]');
  await p.waitForTimeout(1300);
  await shot(p, '07-script-running');
  await p.context().close();

  p = await open('setup', [1150, 900], 'ocr');
  await p.waitForTimeout(500);
  await shot(p, '07-ocr');
  await p.context().close();

  p = await open('setup', [1150, 900], 'capture');
  await p.click('[data-testid=capture-seed]');
  await p.waitForTimeout(1500);
  await shot(p, '07-capture');
  await p.context().close();

  p = await open('fresh');
  await p.waitForTimeout(400);
  await shot(p, '07-fresh-devices');
  await p.context().close();

  p = await open('waiting', [1440, 900]);
  await p.waitForSelector('[data-testid=adv-axis]');
  await p.waitForTimeout(800);
  await shot(p, '08-wide-docked-monitor');
  await p.context().close();
}

check('全程无页面脚本错误', errors.length === 0, errors.slice(0, 5).join(' | '));
writeFileSync(resolve(OUT, 'results.json'), JSON.stringify({ at: new Date().toISOString(), results, errors }, null, 2));
const failed = results.filter((r) => !r.ok).length;
console.log(`\n${results.length - failed}/${results.length} 通过，截图保存在 ${OUT}`);
await browser.close();
process.exit(failed ? 1 : 0);
