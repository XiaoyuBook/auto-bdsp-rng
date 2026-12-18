// 验收走查：用 Edge 无头浏览器走通关键情形，输出断言结果并保存截图。
// 用法：先 npm run dev，再 npm run shots
import { chromium } from 'playwright-core';
import { mkdirSync, readFileSync, writeFileSync } from 'node:fs';
import { resolve, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';
import { roiFocused, stableMatch } from './framing-check.mjs';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const OUT = process.env.SCREENSHOT_DIR ?? resolve(root, 'screenshots');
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
  await p.evaluate(() => document.fonts.ready);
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
  const table = p.locator('[data-testid=static-table] tbody');
  await p.waitForFunction(() => document.querySelectorAll('[data-testid=static-table] tbody tr').length === 200);
  const sums = await table.locator('tr').evaluateAll((rows) => rows.map((row) => Number(row.cells[10].innerText)));
  check('点击总和后按整列排序', new Set(sums).size > 1 && [1, -1].some((dir) => sums.every((n, i) => !i || (n - sums[i - 1]) * dir >= 0)));
  await shot(p, '01c-static-results');
  await p.getByRole('button', { name: '末页' }).click();
  const lastRow = table.locator(`tr[data-i="${count - 1}"]`);
  await lastRow.click();
  const ec = await lastRow.locator('td').nth(14).innerText();
  check('末页可选中最后一个候选', await lastRow.getAttribute('aria-selected') === 'true' && (await table.locator('tr').count()) === count % 200);
  await p.getByRole('button', { name: '首页' }).click();
  await table.locator('tr[data-i="0"]').waitFor();
  const find = p.getByPlaceholder('Adv / PID / EC 前缀');
  await find.fill(ec);
  await find.press('Enter');
  await lastRow.waitFor();
  check('从首页按 EC 前缀跨页定位同一候选', await lastRow.getAttribute('aria-selected') === 'true' && (await lastRow.innerText()).includes(ec));
  await shot(p, '01d-static-selected');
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
  // 补齐按钮在启动检查浮层里，悬停按钮后浮层出现。
  await p.hover('[data-testid=launch-check]');
  await p.click('[data-testid=blocker-fix]');
  await p.waitForSelector('.picker input');
  await p.waitForTimeout(400);
  await p.keyboard.type('阿尔');
  await shot(p, '02b-setup-fix-picker');
  await p.keyboard.press('Enter');
  await p.waitForTimeout(500);
  const picked = await text(p, '[data-testid=pick-shiny]');
  // SPEC-31：直接核对随包脚本，防止样例与截图断言共同沿用错误等待帧数。
  const flash = readFileSync(resolve(root, '../script/阿尔宙斯.txt'), 'utf8').match(/^\s*_闪帧\s*=\s*(\d+)/m)?.[1];
  check('就地补齐：脚本已选中并显示 _闪帧', flash && picked.includes('阿尔宙斯') && picked.match(/_闪帧\s+(\d+)/)?.[1] === flash, picked.replace(/\n/g, ' '));
  check('补齐后开始按钮可用', await p.locator('[data-testid=start]').isEnabled());
  // SPEC-9C: 启动请求必须携带草稿，拒绝时不能提前执行一次独立保存。
  await p.evaluate(() => {
    const backend = window.__backend;
    const request = backend.request.bind(backend);
    window.commits = [];
    backend.request = (command, payload) => {
      if (command === 'hunt.start' || command === 'hunt.saveConfig') window.commits.push([command, payload]);
      return request(command, payload);
    };
  });
  await p.click('[data-testid=start]');
  await p.waitForSelector('[data-testid=hunt-run]', { timeout: 5000 });
  // 样例回放在准备完成后立即进入运行视图，等真实运行节点而不是用固定等待猜测时序。
  await p.waitForSelector('[data-testid=headline]', { timeout: 5000 });
  await p.waitForFunction(() => window.__store.getState().task?.status === 'running', undefined, { timeout: 5000 });
  check('启动后进入运行视图', (await text(p, '[data-testid=headline]')).includes('捕获 Seed'), await text(p, '[data-testid=headline]'));
  check('启动一次提交当前脚本，无提前保存或隐式 Delay 更新', await p.evaluate(() => {
    const [[command, payload]] = window.commits;
    return window.commits.length === 1 && command === 'hunt.start' && payload.config.scripts.shiny === '阿尔宙斯.txt' && payload.delayUpdates.length === 0;
  }));
  await shot(p, '02c-started-capture');

  // 停止：先显示正在停止，收到确认后才显示已停止
  // 暂停浏览器计时器，明确检查停止回执到达前和到达后两种视图。
  await p.clock.install();
  await p.clock.pauseAt(new Date(Date.now() + 1000));
  await p.click('[data-testid=stop]');
  await p.waitForFunction(() => ['cancelling', 'releasing'].includes(window.__store.getState().task?.status), undefined, { timeout: 1000 });
  const stopping = await p.locator('[data-testid=stopping]').isVisible();
  const prematureStopped = await p.locator('[data-testid=stop-report]').count();
  check('点击停止：先显示“正在停止”，不提前显示已停止', stopping && prematureStopped === 0);
  await shot(p, '02d-stopping');
  await p.clock.runFor(100);
  await p.clock.resume();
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
  // 真实时钟推进由 Rust 场景测试验证，浏览器在离开任务页后接收第二份固定事件。
  await p.evaluate(() => window.__backend.replayWaitingProgress());
  const beacon = await text(p, '[data-testid=beacon]');
  check('离开任务页：顶部信标持续显示阶段与倒计时', /等待触发帧/.test(beacon) && /\d\d:\d\d\.\d/.test(beacon), beacon.replace(/\n/g, ' '));
  await shot(p, '03b-away-beacon');
  await p.click('[data-nav=records]');
  await p.locator('[data-nav=records]').waitFor();
  await shot(p, '03c-away-records');
  await p.click('[data-testid=beacon]');
  await p.waitForSelector('[data-testid=adv-axis]');
  const adv1 = num(await p.locator('.metric', { hasText: '当前 Adv' }).locator('dd').innerText());
  const cd1 = await text(p, '[data-testid=countdown]');
  const tl = await text(p, '[data-testid=timeline]');
  check('返回任务页：当前 Adv 已推进、倒计时已减少', adv0 === 2180 && adv1 === 2260 && adv1 > adv0 && /\d\d:\d\d\.\d/.test(cd1) && cd1.slice(-7) < cd0.slice(-7), `Adv ${adv0} → ${adv1}；倒计时 ${cd0.split('\n').pop()} → ${cd1.split('\n').pop()}`);
  check('返回任务页：本轮经过完整保留（含同轮重搜）', tl.includes('同轮重新搜索') && tl.includes('现在'));
  await shot(p, '03d-back-latest');
  await p.context().close();
}

// SPEC-03/07/14：触发点可能紧邻起点，也可能与起点或目标重合。直接核对两端和触发
// 数字、标签的实际位置及条带宽度。能看到进度轴并不代表它显示了正确的等待区间。
for (const [scene, label] of [['waiting', '启动撞闪脚本'], ['tid', '运行取名脚本']]) {
  const p = await open(scene, [854, 480]);
  const axis = p.getByTestId('adv-axis');
  await axis.waitFor();
  const failures = [];
  for (const [start, gap, delay] of [[199881, 4, 116], [80, 1, 100], [81, 0, 100], [0, 20, 0], [3, 0, 0], [999999997, 1, 2]]) {
    const trigger = start + gap;
    const target = trigger + delay;
    await p.evaluate(({ start, trigger, target, delay }) => {
      const b = window.__backend;
      const { runId, summary, progress } = b.run;
      b.emit({ type: 'progress.clear', runId });
      b.emit({ type: 'round.updated', summary: { ...summary, frozen: { ...summary.frozen, delay, scriptWaitFrames: 0 } } });
      b.emit({ type: 'progress', progress: { ...progress, targetAdv: target, triggerAdv: trigger, currentAdv: start, at: Date.now() } });
    }, { start, trigger, target, delay });
    await p.waitForFunction((adv) => Number(document.querySelector('.axis-mark.tgt .num')?.textContent.replace(/\D/g, '')) === adv, target);
    const marks = await axis.evaluate((el) => {
      const labels = [...el.querySelectorAll('.axis-mark.bottom')];
      const boxes = labels.map((e) => e.getBoundingClientRect());
      const bottom = el.querySelector('.axis-track').getBoundingClientRect().bottom;
      return {
        adv: labels.map((e) => Number(e.querySelector('.num').textContent.replace(/\D/g, ''))),
        separated: boxes.every((box, i) => i === 0 || boxes[i - 1].right <= box.left),
        // 条带超出轨道下沿 3px，标签也应与放大的条带分开。
        below: labels.every((e) => e.querySelector('span:last-child').getBoundingClientRect().top >= bottom + 3),
        delayWidth: el.querySelector('.axis-seg.delay')?.getBoundingClientRect().width ?? 0,
        text: el.innerText,
        legend: el.parentElement.querySelector('.axis-legend').innerText,
      };
    });
    const expected = gap && delay ? [start, trigger, target] : [start, target];
    if (!marks.separated || !marks.below || (marks.delayWidth > 0) !== (delay > 0)
      || marks.adv.join() !== expected.join() || !marks.text.includes(label)
      || !marks.legend.includes(`delay ${delay}（${scene === 'tid' ? '取名脚本提前触发的帧数' : '按键到遭遇的延迟'}）`)) failures.push({ start, trigger, target, marks });
  }
  check(`${scene} 短等待与同帧标记无重叠，延迟图例匹配任务且零值不画条带`, !failures.length, JSON.stringify(failures));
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
// SPEC-15：首帧到达时监看栏可能仍无可用尺寸。让浏览器先在隐藏画布上完成抓拍，
// 再恢复布局，核对实际绘图和中心。旧版用固定延时聚焦，偶尔会丢掉请求或偏移半幅。
{
  const p = await open('setup');
  const hidden = await p.addStyleTag({ content: '[data-testid=framing] .stage { display: none !important }' });
  await p.click('[data-testid=seed-config-edit]');
  await p.click('[data-testid=open-roi]');
  await p.getByTestId('framing-retake').waitFor();
  await p.waitForFunction(() => !document.querySelector('[data-testid=framing-retake]').disabled && !!window.__framingStage?.current);
  // 让旧的 40ms 聚焦回调有机会在尺寸为零时执行。恢复布局后只按实际渲染结果同步。
  await p.waitForTimeout(100);
  await hidden.evaluate((e) => e.remove());
  await p.waitForFunction(() => !!window.__framingStage?.current?.displayedFrame());
  check('延后显示的眼睛画布按原始 ROI 放大并居中', await p.evaluate(roiFocused), JSON.stringify(await p.evaluate(() => window.__framingStage.current.view())));
  await p.getByTestId('framing-cancel').click();
  await p.getByTestId('seed-cancel').click();
  // 搜图同用源像素画布。在隐藏时连选两个标签，显示后只应对最后一次选择聚焦。
  const hideLabel = await p.addStyleTag({ content: '.label-stage .stage { display: none !important }' });
  await p.evaluate(() => {
    const draw = CanvasRenderingContext2D.prototype.drawImage;
    CanvasRenderingContext2D.prototype.drawImage = function (img, ...args) {
      if (this.canvas.closest('.label-stage') && args.length === 4) window.labelImage = args;
      return draw.call(this, img, ...args);
    };
  });
  await p.click('[data-nav=label]');
  await p.getByRole('option', { name: /上吧嘴/ }).click();
  await p.getByRole('option', { name: /站在艾姆利多面前/ }).click();
  await p.waitForFunction(() => document.querySelector('#label-name')?.value === '站在艾姆利多面前');
  await p.evaluate(() => new Promise((done) => requestAnimationFrame(() => requestAnimationFrame(done))));
  await hideLabel.evaluate((e) => e.remove());
  await p.waitForFunction(() => !!window.labelImage);
  const label = await p.evaluate(() => {
    const [x, y, width] = window.labelImage;
    const c = document.querySelector('.label-stage canvas');
    // 样例搜索范围 (872,305,177,105)，每侧留 80%，该范围未触及图像边界。
    const scale = width / 1920;
    return [Math.min(c.width - 177 * 2.6 * scale, c.height - 105 * 2.6 * scale),
      x + 960.5 * scale - c.width / 2, y + 357.5 * scale - c.height / 2];
  });
  check('隐藏时换搜图标签，显示后按最后一次选择聚焦', label.every((v) => Math.abs(v) <= 1), JSON.stringify(label));
  await p.context().close();
}

{
  const p = await open('setup');
  await p.waitForFunction(() => { const e = document.querySelector('[data-testid=seed-config-edit]'); return e instanceof HTMLButtonElement && !e.disabled; }, undefined, { timeout: 5000 });
  await p.click('[data-testid=seed-config-edit]');
  await p.click('[data-testid=open-roi]');
  await p.waitForSelector('[data-testid=framing]');
  // 框选画布要等对应静帧真正交付后才可操作，按可观察的画布尺寸同步，不用固定等待猜时序。
  await p.waitForFunction(() => (document.querySelector('[data-testid=framing] canvas')?.getBoundingClientRect().height ?? 0) > 100, undefined, { timeout: 30000 });
  await p.waitForFunction(() => Boolean(window.__framingStage?.current?.view?.()), undefined, { timeout: 30000 });
  await p.waitForFunction(roiFocused, undefined, { timeout: 5000 });
  const initialView = await p.evaluate(() => window.__framingStage.current.view());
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
  const threshold = await text(p, '[data-testid=score] + span');
  check('框选后立即给出匹配分数与结论', stableMatch(score, threshold, verdict), `${score} ${threshold} · ${verdict}`);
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
  // SPEC-15：放大模式缩窗保持源中心 (965,456)。新选区不会悄悄接管旧视角。
  const bounds = await p.locator('[data-testid=framing] canvas').boundingBox();
  check('854×480：缩窗保留中心源像素和缩放比例', tl && view.scale > 0 && view.scale === initialView.scale
    && Math.abs(tl.x - (bounds.x + bounds.width / 2 + (800 - 965) * view.scale)) <= 1
    && Math.abs(tl.y - (bounds.y + bounds.height / 2 + (380 - 456) * view.scale)) <= 1,
    `scale=${view.scale.toFixed(3)}，ROI 左上角屏幕位置 (${tl.x.toFixed(1)}, ${tl.y.toFixed(1)})`);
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
  await p.locator('[data-testid=adv-axis]').waitFor();
  check('御三家正在运行并显示选择倒计时', (await text(p, '[data-testid=headline]')).includes('等待选择时机') && await p.locator('[data-testid=countdown]').isVisible());
  await shot(p, '07-starter-running');
  await p.context().close();

  for (const [scene, selector, expected] of [['capture', 'headline', '眨眼 17/40'], ['ocr', 'headline', 'OCR 判闪'], ['starterUnknown', 'stop-report', '未识别到战斗按钮']]) {
    p = await open(scene);
    const value = await text(p, `[data-testid=${selector}]`);
    check(`场景 ${scene} 显示${expected}`, value.includes(expected));
    await shot(p, `07-${scene}-scene`);
    await p.context().close();
  }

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

// 连续切换终态、同编号的运行态与设备断开，旧订阅和录制定时器均应立即释放。
{
  const p = await open('setup');
  let from = 'setup';
  for (const [scene, status] of [['guard', 'stopped'], ['waiting', 'running'], ['fresh', null], ['setup', null]]) {
    // SPEC-LOCK/29：已连接的空闲场景要先录到计时器，任务预留和设备断开时则须拒绝录制。
    const recording = await p.evaluate(async () => {
      window.previousBackend = window.__backend;
      let error = '';
      try {
        await window.previousBackend.request('scripts.record', { action: 'start' });
      } catch (err) {
        error = err.message;
      }
      return { error, active: window.previousBackend.recordTimer !== 0, status: window.previousBackend.script.recording };
    });
    const blocked = from === 'waiting' || from === 'fresh';
    check(`切换前 ${from} 录制${blocked ? '被拒且无计时器' : '已启动并计时'}`, blocked
      ? recording.error === '请连接伊机控并结束自动脚本后再录制。' && !recording.active && recording.status === 'off'
      : !recording.error && recording.active && recording.status === 'on', JSON.stringify(recording));
    await p.locator('[data-testid=sample-badge]').click();
    await p.locator(`[data-scene="${scene}"]`).click();
    await p.waitForFunction(() => window.__backend && window.__backend !== window.previousBackend);
    const result = await p.evaluate(() => {
      const old = window.previousBackend;
      const state = window.__store.getState();
      return { released: !old.listeners.size && !old.timers.size && old.recordTimer === 0, onlyOne: window.__backend.listeners.size === 1,
        status: state.task?.status ?? null, connected: state.devices.video.status === 'connected' };
    });
    check(`切换 ${scene} 重置任务、设备与订阅`, result.released && result.onlyOne && result.status === status && result.connected === (scene !== 'fresh'));
    from = scene;
  }
  await p.context().close();
}

// 真实 React 挂载与异步导入之间的人为交错，避免只测试手动调用 dispose。
{
  const ctx = await browser.newContext();
  const p = await ctx.newPage();
  p.on('pageerror', (e) => errors.push(`[StrictMode] ${e.message}`));
  p.on('console', (m) => m.type() === 'error' && errors.push(`[StrictMode] ${m.text()}`));
  await p.route('**/src/main.tsx*', (route) => route.fulfill({ contentType: 'application/javascript', body: `import '/scripts/strict-mode.jsx';` }));
  let release;
  const gate = new Promise((done) => { release = done; });
  await p.route('**/src/sample/backend.ts*', async (route) => { await gate; await route.continue(); });
  await p.goto(BASE);
  await p.waitForFunction(() => typeof window.mount === 'function');
  const pending = p.waitForRequest('**/src/sample/backend.ts*');
  await p.evaluate(() => window.mount());
  const url = (await pending).url();
  await p.evaluate(() => window.unmount());
  release();
  check('异步加载完成前卸载不会再建立样例连接', await p.evaluate(async (url) => {
    await import(url);
    return !window.__backend && !window.__store;
  }, url));
  for (let cycle = 1; cycle <= 2; cycle++) {
    await p.evaluate(() => window.mount());
    await p.locator('[data-testid=sample-badge]').waitFor();
    const healthy = await p.evaluate(async () => {
      const sample = window.__backend;
      await sample.request('scripts.record', { action: 'start' });
      const active = sample.listeners.size === 1 && sample.recordTimer !== 0;
      window.unmount();
      return active && !window.__backend && !window.__store && !sample.listeners.size && !sample.timers.size && sample.recordTimer === 0;
    });
    check(`StrictMode 第 ${cycle} 次挂载仅有一个订阅，卸载释放订阅与录制定时器`, healthy);
  }
  await ctx.close();
}

check('全程无页面脚本错误', errors.length === 0, errors.slice(0, 5).join(' | '));
writeFileSync(resolve(OUT, 'results.json'), JSON.stringify({ at: new Date().toISOString(), results, errors }, null, 2));
const failed = results.filter((r) => !r.ok).length;
console.log(`\n${results.length - failed}/${results.length} 通过，截图保存在 ${OUT}`);
await browser.close();
process.exit(failed ? 1 : 0);
