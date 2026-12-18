// 第二轮整改验收：在 1920×1080、1150×900、854×480 下实际操作并截图
import { chromium } from 'playwright-core';
import { mkdirSync } from 'node:fs';
import { roiFocused } from './framing-check.mjs';
const EDGE = process.env.EDGE ?? 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe';
const BASE = process.argv[2] ?? process.env.BASE ?? 'http://127.0.0.1:5173/';
const OUT = `${process.env.SCREENSHOT_DIR ?? 'screenshots'}/r2`;
mkdirSync(OUT, { recursive: true });
const b = await chromium.launch({ executablePath: EDGE });
const results = [];
const errs = [];
const check = (name, ok, info = '') => {
  results.push({ name, ok: !!ok, info });
  console.log(`${ok ? 'PASS' : 'FAIL'}  ${name}${info ? '  ·  ' + info : ''}`);
};

async function open(w, h, q = '?scene=setup&page=hunt', clearLs = true) {
  const ctx = await b.newContext({ viewport: { width: w, height: h }, deviceScaleFactor: 1 });
  const p = await ctx.newPage();
  p.on('console', (m) => m.type() === 'error' && errs.push(`[${w}x${h}] ${m.text()}`));
  p.on('pageerror', (e) => errs.push(`[${w}x${h}] PAGEERROR ${e.message}`));
  await p.goto(BASE + q);
  if (clearLs) {
    await p.evaluate(() => localStorage.clear());
    await p.reload();
  }
  await p.waitForTimeout(1500);
  return { ctx, p };
}
const inView = async (p, sel) =>
  p.locator(sel).first().evaluate((el) => {
    const r = el.getBoundingClientRect();
    return r.width > 0 && r.height > 0 && r.top >= 0 && r.left >= 0 && r.bottom <= innerHeight + 0.5 && r.right <= innerWidth + 0.5;
  });
const noHScroll = (p) => p.evaluate(() => document.documentElement.scrollWidth <= innerWidth + 1);
const shot = (p, name) => p.screenshot({ path: `${OUT}/${name}.png` });
const state = (p, f) => p.evaluate(f);

// ═══════════ 1. 1150×900：目标条件组、TID 对齐、搜索选择器 ═══════════
{
  const { ctx, p } = await open(1150, 900);
  const name = await p.locator('[data-testid=target-name]').innerText();
  check('目标摘要读作「阿尔宙斯 · 2 组条件」', name.includes('阿尔宙斯 · 2 组条件'), name);
  check('两组条件均显示', (await p.locator('[data-testid=target-group]').count()) === 2);
  // 编辑第 1 组：加一个 IV 速度 31 与能力值
  await p.locator('[data-testid=edit-group]').first().click();
  await p.waitForTimeout(200);
  const modal = p.locator('[data-testid=filter-modal]');
  // 个体值和能力值默认未启用，先打开这两项。
  await p.locator('[data-filter=iv]').click();
  await p.locator('[data-filter=stat]').click();
  check('条件编辑区分 IV 与能力值范围', (await modal.innerText()).includes('个体值 IV') && (await modal.innerText()).includes('每项 0–31') && (await modal.innerText()).includes('1–999'));
  await p.getByLabel('速度 IV最小').fill('31');
  await p.getByLabel('速度 能力值最小').fill('300');
  await p.locator('[data-testid=nature-multi] input').fill('胆');
  await p.waitForTimeout(150);
  await shot(p, '01-filter-modal');
  await p.locator('[data-testid=group-ok]').click();
  await p.waitForTimeout(200);
  const g1 = await p.locator('[data-testid=target-group]').first().innerText();
  check('第 1 组摘要包含 IV 与能力值', g1.includes('个体值 IV') && g1.includes('速 31') && g1.includes('能力值') && g1.includes('≥300'), g1.replace(/\n/g, ' '));
  // 添加第 3 组然后删除
  await p.locator('[data-testid=add-group]').click();
  await p.locator('[data-testid=group-ok]').click();
  await p.waitForTimeout(150);
  check('添加条件组后为 3 组', (await p.locator('[data-testid=target-name]').innerText()).includes('3 组条件'));
  await p.locator('[data-testid=del-group]').nth(2).click();
  await p.waitForTimeout(150);
  check('删除后回到 2 组', (await p.locator('[data-testid=target-name]').innerText()).includes('2 组条件'));
  await p.waitForTimeout(500);
  const pre = await p.locator('[data-testid=preflight]').innerText();
  check('启动提示使用同一套摘要', pre.includes('阿尔宙斯 · 2 组条件'), pre.split('\n').slice(0, 3).join(' | '));
  await p.locator('[data-testid=target-editor]').scrollIntoViewIfNeeded();
  await shot(p, '02-target-groups');

  // 更换精灵：搜索「帕路」→ 回车
  await p.locator('[data-testid=change-species]').click();
  await p.keyboard.type('帕路');
  await p.waitForTimeout(120);
  await p.keyboard.press('Enter');
  await p.waitForTimeout(150);
  check('更换精灵（中文片段 + 回车）', (await p.locator('[data-testid=target-name]').innerText()).includes('帕路奇亚 · 2 组条件'));
  // 图鉴号 493 + Esc 取消 → 保留
  await p.locator('[data-testid=change-species]').click();
  await p.keyboard.type('493');
  await p.keyboard.press('Escape');
  await p.waitForTimeout(150);
  check('Esc 取消保留原值', (await p.locator('[data-testid=target-name]').innerText()).includes('帕路奇亚'));
  await p.locator('[data-testid=change-species]').click();
  await p.keyboard.type('493');
  await p.waitForTimeout(100);
  await p.keyboard.press('Enter');
  await p.waitForTimeout(150);
  check('按图鉴号 493 找到阿尔宙斯', (await p.locator('[data-testid=target-name]').innerText()).includes('阿尔宙斯'));

  // TID 对齐
  await p.evaluate(() => window.__store.setState(() => ({ nav: { page: 'tid', seq: Date.now() } })));
  await p.waitForTimeout(700);
  const tops = await p.evaluate(() => {
    const f = [...document.querySelectorAll('.field')].filter((x) => /搜索范围|delay/.test(x.querySelector('label')?.textContent ?? ''));
    return f.slice(0, 2).map((x) => { const r = x.querySelector('input').getBoundingClientRect(); return { top: r.top, h: r.height }; });
  });
  check('TID 搜索范围与 delay 输入框顶边对齐', tops.length === 2 && Math.abs(tops[0].top - tops[1].top) <= 1 && Math.abs(tops[0].h - tops[1].h) <= 1, JSON.stringify(tops));
  await p.locator('.fields').first().scrollIntoViewIfNeeded();
  await shot(p, '03-tid-align');

  // 个体值计算：性格搜索 + IME
  await p.evaluate(() => window.__store.setState(() => ({ nav: { page: 'iv', seq: Date.now() } })));
  await p.waitForTimeout(500);
  const nat = p.locator('[data-testid=iv-nature]');
  await nat.click();
  // 模拟输入法选字中的回车：keyCode 229 应被忽略
  await nat.evaluate((el) => el.dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', keyCode: 229, bubbles: true, isComposing: true })));
  await p.waitForTimeout(80);
  check('输入法选字时回车不确认', (await nat.getAttribute('aria-expanded')) === 'true');
  await p.keyboard.type('冷');
  await p.waitForTimeout(100);
  await shot(p, '04-iv-nature-search');
  await p.keyboard.press('Enter');
  await p.waitForTimeout(120);
  check('性格搜索「冷」→ 冷静', (await nat.inputValue()) === '冷静');
  await nat.click();
  await p.keyboard.type('无此性格');
  await p.waitForTimeout(80);
  const emptyShown = await p.locator('.ss-empty').count();
  await p.keyboard.press('Enter');
  await p.waitForTimeout(80);
  check('无匹配时保留原值', emptyShown === 1 && (await nat.inputValue()) === '冷静');
  await nat.click();
  await p.keyboard.press('Home');
  await p.keyboard.type('未知');
  await p.keyboard.press('Enter');
  await p.waitForTimeout(80);
  check('保留「未知性格」选项', (await nat.inputValue()) === '未知性格');
  const sp = p.locator('[data-testid=iv-species]');
  await sp.click();
  await p.keyboard.press('ArrowDown');
  await p.keyboard.press('ArrowDown');
  await p.keyboard.press('Enter');
  await p.waitForTimeout(80);
  check('宝可梦方向键移动 + 回车', (await sp.inputValue()) !== '阿尔宙斯', await sp.inputValue());

  // 定点数据：同步性格与筛选性格
  await p.evaluate(() => window.__store.setState(() => ({ nav: { page: 'static', seq: Date.now() } })));
  await p.waitForTimeout(500);
  const sn = p.locator('[data-testid=static-nature]');
  check('筛选性格默认「不限」', (await sn.inputValue()) === '不限');
  await p.locator('[data-testid=static-species]').click();
  await p.keyboard.type('骑拉');
  await p.keyboard.press('Enter');
  await p.locator('select.sel.grow').filter({ hasText: '同步' }).selectOption('synchronize');
  await p.waitForTimeout(150);
  check('同步性格使用搜索选择器', (await p.locator('[data-testid=static-sync]').count()) === 1);
  const st = await p.evaluate(() => {
    const row = [...document.querySelectorAll('.fields')][1];
    return [...row.querySelectorAll(':scope > .field')].map((f) => Math.round(f.querySelector('input,select,.seg')?.getBoundingClientRect().top ?? -1));
  });
  check('定点数据第二行控件顶边对齐', new Set(st).size === 1, JSON.stringify(st));
  await shot(p, '05-static-align');
  check('1150×900 无横向溢出', await noHScroll(p));
  await ctx.close();
}

// ═══════════ 2. 1920×1080：新增配置 → 画布 ROI + 模板 → 测试 → 保存 → 重选核对 ═══════════
{
  const { ctx, p } = await open(1920, 1080);
  const monW0 = await p.locator('.mon-wrap').evaluate((el) => el.getBoundingClientRect().width);
  check('宽屏监看栏按窗口给默认宽度', monW0 >= 320 && monW0 <= 720, `${Math.round(monW0)}px`);
  await p.locator('[data-testid=seed-config]').scrollIntoViewIfNeeded();
  const before = await state(p, () => window.__store.getState().seedConfigs.find((c) => c.id === 'config_cave.json'));
  await p.locator('[data-testid=seed-config-new]').click();
  await p.waitForTimeout(250);
  await p.locator('[data-testid=seed-name]').fill('config_lake.json');
  await p.waitForTimeout(100);
  await shot(p, '10-new-config');
  // 进入画布：框选眼睛范围
  await p.locator('[data-testid=open-roi]').click();
  await p.waitForFunction(() => (document.querySelector('[data-testid=framing] canvas')?.getBoundingClientRect().height ?? 0) > 100, undefined, { timeout: 5000 });
  await p.waitForFunction(() => Boolean(window.__framingStage?.current?.view?.()), undefined, { timeout: 30000 });
  await p.waitForFunction(roiFocused, undefined, { timeout: 5000 });
  const title = await p.locator('[data-testid=framing-title]').innerText();
  check('画布标题显示动作与配置名', title.includes('框选眼睛范围') && title.includes('config_lake.json'), title);
  check('打开画布时监看栏切换为画布', (await p.locator('[data-testid=framing]').count()) === 1 && (await p.locator('[data-testid=monitor]').count()) === 0);
  check('画布显示有效源像素区域', await p.evaluate(() => { const v = window.__framingStage.current.view(); const c = document.querySelector('[data-testid=framing] canvas').getBoundingClientRect(); return v.scale > 0 && c.width > 100 && c.height > 100; }));
  // 拖出新的 ROI
  await p.locator('[data-testid=framing] button[title^=完整画面]').click();
  const fitted = await p.evaluate(() => {
    const view = window.__framingStage.current.view();
    const rect = document.querySelector('[data-testid=framing] canvas').getBoundingClientRect();
    return Math.abs(view.scale * 1920 - rect.width) < 4 || Math.abs(view.scale * 1080 - rect.height) < 4;
  });
  check('点击全图后 1920×1080 原画等比适配画布', fitted);
  const s = await p.evaluate(() => { const st = window.__framingStage.current; return [st.screenOf({ x: 800, y: 370 }), st.screenOf({ x: 1110, y: 540 })]; });
  if (!s[0] || !s[1]) throw new Error('画布尚未建立源像素坐标映射');
  await p.mouse.move(s[0].x, s[0].y);
  await p.mouse.down();
  await p.mouse.move(s[1].x, s[1].y, { steps: 6 });
  await p.mouse.up();
  await p.waitForTimeout(400);
  const roi = await state(p, () => window.__store.getState().framing.roi);
  check('拖框得到的 ROI 与源像素一致（±3）', Math.abs(roi.x - 800) <= 3 && Math.abs(roi.y - 370) <= 3 && Math.abs(roi.w - 310) <= 4 && Math.abs(roi.h - 170) <= 4, JSON.stringify(roi));
  const sc = await p.locator('[data-testid=score]').first().innerText();
  check('画布内按草稿出分（非 0.000 假绿）', /^\d\.\d{3}$/.test(sc) && sc !== '0.000', sc);
  await shot(p, '11-canvas-roi');
  // 同一次打开中切到模板
  await p.locator('[data-testid=mode-template]').click();
  await p.waitForTimeout(300);
  const t2 = await p.locator('[data-testid=framing-title]').innerText();
  check('同一画布切换到「截取眼睛模板」', t2.includes('截取眼睛模板 · config_lake.json'), t2);
  await p.locator('[data-testid=zoom-sel]').click();
  await p.waitForTimeout(300);
  await p.waitForFunction(() => document.querySelector('[data-testid=tpl-new]') !== null, undefined, { timeout: 5000 });
  const tplOk = await p.locator('[data-testid=tpl-new]').evaluate((canvas) => ({ w: canvas.width, h: canvas.height }));
  const fr = await state(p, () => window.__store.getState().framing.tplRect);
  check('模板为原始像素（尺寸与选框一致）', tplOk.w === fr.w && tplOk.h === fr.h, `${tplOk.w}×${tplOk.h} vs ${fr.w}×${fr.h}`);
  await shot(p, '12-canvas-template');
  // 应用并返回
  await p.locator('[data-testid=framing-apply]').click();
  await p.waitForTimeout(500);
  check('应用后回到配置并回显 ROI', (await p.locator('[data-testid=seed-roi]').innerText()) === `${roi.w}×${roi.h}`);
  check('应用后回显新模板缩略图', (await p.locator('[data-testid=tpl-draft]').count()) === 1);
  check('退出画布后监看栏视频恢复', (await p.locator('[data-testid=monitor]').count()) === 1);
  // 改阈值 → 测试捕捉
  await p.locator('[data-testid=seed-threshold]').fill('0.82');
  await p.locator('[data-testid=seed-threshold]').press('Enter');
  await p.waitForTimeout(400);
  const ls = await p.locator('[data-testid=seed-score]').innerText();
  check('配置内按草稿实时出分', /^\d\.\d{3}$/.test(ls), ls);
  // 试测接口要求先保存配置，走查按正式入口提交后再调用。
  const seedEditor = p.getByTestId('seed-config-editor');
  await p.locator('[data-testid=seed-save]').click();
  // 保存会结束草稿编辑，重新打开已保存配置后再调用试测入口。
  await seedEditor.waitFor({ state: 'detached' });
  await p.locator('[data-testid=seed-config-edit]').click();
  await p.waitForFunction(() => { const e = document.querySelector('[data-testid=seed-test]'); return e instanceof HTMLButtonElement && !e.disabled; }, undefined, { timeout: 10000 });
  await p.locator('[data-testid=seed-test]').click();
  await p.locator('[data-testid=seed-test-result]').waitFor();
  check('测试捕捉完成', (await p.locator('[data-testid=seed-test-result]').count()) === 1);
  await shot(p, '13-config-draft-tested');
  // 试测不会修改草稿，保存或取消都要等编辑器关闭后再核对选择器。
  if (await p.locator('[data-testid=seed-save]').isEnabled()) {
    await p.locator('[data-testid=seed-save]').click();
  } else {
    await p.locator('[data-testid=seed-cancel]').click();
  }
  await seedEditor.waitFor({ state: 'detached' });
  const sel = await p.locator('[data-testid=seed-config-select]').inputValue();
  check('保存后自动选中新配置', sel === 'config_lake.json', sel);
  const saved = await state(p, () => window.__store.getState().seedConfigs.find((c) => c.id === 'config_lake.json'));
  check('新配置持久化 ROI、阈值、模板', saved && saved.roi.w === roi.w && saved.threshold === 0.82 && saved.templateSize?.w === fr.w, JSON.stringify({ roi: saved?.roi, th: saved?.threshold, t: saved?.templateSize }));
  const after = await state(p, () => window.__store.getState().seedConfigs.find((c) => c.id === 'config_cave.json'));
  check('起点配置 config_cave.json 未被修改', JSON.stringify(before) === JSON.stringify(after));
  // 切走再选回
  await p.locator('[data-testid=seed-config-select]').selectOption('config_cave.json');
  await p.waitForTimeout(200);
  await p.locator('[data-testid=seed-config-select]').selectOption('config_lake.json');
  await p.waitForTimeout(200);
  const sum = await p.locator('[data-testid=seed-summary]').innerText();
  check('重新选中核对摘要', sum.includes(`${roi.w}×${roi.h}`) && sum.includes('0.82'), sum.replace(/\n/g, ' '));
  // 手动测种页看到同一份配置
  await p.evaluate(() => window.__store.setState(() => ({ nav: { page: 'capture', seq: Date.now() } })));
  await p.waitForTimeout(500);
  const opts = await p.locator('[data-testid=capture-config-select] option').allInnerTexts();
  check('手动测种选择器可见新配置', opts.some((o) => o.includes('config_lake.json')));
  await shot(p, '14-capture-shared');

  // 监看栏拖动 → 刷新后保持
  await p.evaluate(() => window.__store.setState(() => ({ nav: { page: 'hunt', seq: Date.now() } })));
  await p.waitForTimeout(400);
  const rz = await p.locator('[data-testid=mon-resizer]').boundingBox();
  await p.mouse.move(rz.x + 4, rz.y + 200);
  await p.mouse.down();
  await p.mouse.move(rz.x - 150, rz.y + 200, { steps: 8 });
  await p.mouse.up();
  await p.waitForFunction(() => (window.__store?.getState().preferences?.monitorWidth ?? 0) > 600, undefined, { timeout: 5000 });
  const w1 = await p.locator('.mon-wrap').evaluate((el) => el.getBoundingClientRect().width);
  check('拖动分隔线加宽监看栏', w1 > monW0 + 100, `${Math.round(monW0)} → ${Math.round(w1)}`);
  await p.reload();
  await p.waitForFunction((width) => Math.abs((window.__store?.getState().preferences?.monitorWidth ?? 0) - width) <= 1, w1, { timeout: 10000 });
  const w2 = await p.locator('.mon-wrap').evaluate((el) => el.getBoundingClientRect().width);
  check('刷新后记住宽度', Math.abs(w2 - w1) <= 1, `${Math.round(w2)}px`);
  // 拖宽后打开画布，框选映射仍准确
  await p.locator('[data-testid=seed-config-edit]').click();
  await p.waitForTimeout(200);
  await p.locator('[data-testid=open-roi]').click();
  await p.waitForTimeout(500);
  const m2 = await p.evaluate(() => { const st = window.__framingStage.current; return [st.screenOf({ x: 700, y: 300 }), st.screenOf({ x: 1000, y: 500 })]; });
  await p.mouse.move(m2[0].x, m2[0].y);
  await p.mouse.down();
  await p.mouse.move(m2[1].x, m2[1].y, { steps: 5 });
  await p.mouse.up();
  await p.waitForTimeout(200);
  const r2 = await state(p, () => window.__store.getState().framing.roi);
  check('调宽监看栏后框选映射准确', Math.abs(r2.x - 700) <= 3 && Math.abs(r2.w - 300) <= 4, JSON.stringify(r2));
  await p.keyboard.press('Escape');
  await p.waitForTimeout(200);
  await p.locator('[data-testid=seed-cancel]').click();
  // 收起 → 展开
  await p.locator('[data-testid=mon-collapse]').click();
  await p.waitForTimeout(250);
  check('监看栏可收起', (await p.locator('.mon-wrap').count()) === 0 && (await p.locator('[data-testid=mon-expand]').count()) === 1);
  await shot(p, '15-mon-collapsed');
  await p.locator('[data-testid=mon-expand]').click();
  await p.waitForTimeout(250);
  const w3 = await p.locator('.mon-wrap').evaluate((el) => el.getBoundingClientRect().width);
  check('展开后恢复上次宽度', Math.abs(w3 - w1) <= 1);
  // OCR 页：只保留一份画面，保持侧栏宽度与可拖拽分隔线，日志顶栏单行不折行
  await p.evaluate(() => window.__store.setState(() => ({ nav: { page: 'ocr', seq: Date.now() } })));
  await p.waitForTimeout(400);
  const wOcr = await p.locator('.mon-wrap').evaluate((el) => el.getBoundingClientRect().width);
  const logTitleH = await p.locator('.mon-log-h b').evaluate((el) => el.getBoundingClientRect().height);
  check('OCR 大画布时监看栏仅日志且保留提示条与拖拽', (await p.locator('[data-testid=mon-log-only]').count()) === 1 && (await p.locator('[data-testid=mon-canvas-note]').count()) === 1 && (await p.locator('[data-testid=mon-resizer]').count()) === 1);
  check('OCR 大画布切页保持监看栏宽度且日志标题不折行', Math.abs(wOcr - w1) <= 1 && logTitleH <= 24, `width=${Math.round(wOcr)}px, titleH=${Math.round(logTitleH)}px`);
  await shot(p, '16-ocr-log-only');
  check('1920×1080 无横向溢出', await noHScroll(p));
  await ctx.close();
}

// ═══════════ 3. 取消路径：模板、阈值、已有草稿不被覆盖；阈值显示 ═══════════
{
  const { ctx, p } = await open(1150, 900, '?scene=setup&page=capture');
  await p.waitForTimeout(400);
  const cs0 = await p.locator('[data-testid=capture-score]').innerText();
  const th0 = await state(p, () => window.__store.getState().overlay.threshold);
  check('手动测种实时区显示阈值为配置值', th0 === 0.8, String(th0));
  const { savedTpl0, savedUrl0 } = await p.evaluate(() => { const c = window.__store.getState().seedConfigs.find((x) => x.id === 'config_cave.json'); return { savedTpl0: JSON.stringify(c.templateSize), savedUrl0: c.templateUrl }; });
  await p.locator('[data-testid=capture-config-edit]').click();
  await p.waitForTimeout(250);
  // 先做一个草稿：阈值 0.77
  await p.locator('[data-testid=seed-threshold]').fill('0.77');
  await p.locator('[data-testid=seed-threshold]').press('Enter');
  await p.waitForTimeout(200);
  const draft0 = await state(p, () => JSON.stringify({ c: window.__store.getState().seedEdit.cfg, t: window.__store.getState().seedEdit.template }));
  await p.locator('[data-testid=open-template]').click();
  await p.waitForFunction(() => (document.querySelector('[data-testid=framing] canvas')?.getBoundingClientRect().height ?? 0) > 100, undefined, { timeout: 5000 });
  // 模板和 ROI 在画布内调整，阈值保留进入画布前的 0.77 草稿。
  await p.locator('[data-testid=mode-template]').click();
  await p.waitForFunction(() => (window.__framingStage.current?.view()?.scale ?? 0) > 0.1, undefined, { timeout: 5000 });
  const templateWidth = p.locator('[data-testid=framing] .rect-inputs input').nth(2);
  const oldWidth = await templateWidth.inputValue();
  await templateWidth.fill('95');
  await templateWidth.press('Enter');
  await p.waitForFunction(() => window.__store.getState().framing?.tplRect?.w === 95);
  check('取消前确实修改了模板选区', oldWidth !== '95');
  await p.locator('[data-testid=mode-roi]').click();
  await p.locator('[data-testid=framing] .rect-inputs input').nth(2).fill('120');
  await p.locator('[data-testid=framing] .rect-inputs input').nth(2).press('Enter');
  await p.waitForFunction(() => window.__store.getState().framing?.roi.w === 120);
  await p.keyboard.press('Escape');
  await p.locator('[data-testid=framing]').waitFor({ state: 'detached' });
  const draft1 = await state(p, () => JSON.stringify({ c: window.__store.getState().seedEdit.cfg, t: window.__store.getState().seedEdit.template }));
  check('Esc 取消后草稿恢复为进入画布前', draft0 === draft1);
  check('取消后回到发起页面的配置编辑', (await p.locator('[data-testid=capture-config-editor]').count()) === 1);
  await p.waitForTimeout(300);
  const thd = await state(p, () => window.__store.getState().overlay.threshold);
  check('取消画布后实时区按草稿阈值 0.77', thd === 0.77, String(thd));
  // 用「取消」按钮的路径
  await p.locator('[data-testid=open-roi]').click();
  await p.waitForFunction(() => (document.querySelector('[data-testid=framing] canvas')?.getBoundingClientRect().height ?? 0) > 100, undefined, { timeout: 5000 });
  await p.locator('[data-testid=framing] .rect-inputs input').nth(2).fill('90');
  await p.locator('[data-testid=framing] .rect-inputs input').nth(2).press('Enter');
  await p.locator('[data-testid=framing-cancel]').click();
  await p.waitForTimeout(300);
  const draft2 = await state(p, () => JSON.stringify({ c: window.__store.getState().seedEdit.cfg, t: window.__store.getState().seedEdit.template }));
  check('「取消」按钮同样恢复草稿', draft0 === draft2);
  // 取消整个编辑 → 恢复有效配置
  await p.locator('[data-testid=seed-cancel]').click();
  await p.waitForTimeout(400);
  const o = await state(p, () => window.__store.getState().overlay);
  check('取消编辑后恢复有效配置阈值 0.80（不是 0.00）', o.threshold === 0.8 && !o.matchPreview, JSON.stringify({ th: o.threshold, pv: o.matchPreview }));
  const saved = await state(p, () => window.__store.getState().seedConfigs.find((c) => c.id === 'config_cave.json'));
  check('取消后已保存模板与阈值未变', saved.threshold === 0.8 && JSON.stringify(saved.templateSize) === savedTpl0 && saved.templateUrl === savedUrl0, JSON.stringify(saved.templateSize));
  const cs1 = await p.locator('[data-testid=capture-score]').innerText();
  const cls = await p.locator('[data-testid=capture-score]').getAttribute('class');
  check('分数正常显示并按阈值着色', /^\d\.\d{3}$/.test(cs1) && /good-t|bad-t/.test(cls), `${cs0} → ${cs1} ${cls}`);
  // 无模板时「待匹配」
  await p.evaluate(() => window.__backend.request('config.previewRoi', { configId: 'config_cave.json', roi: { x: 900, y: 420, w: 40, h: 20 }, threshold: 0.8 }));
  await p.waitForTimeout(300);
  const pend = await p.locator('[data-testid=capture-score]').innerText();
  const pendCls = await p.locator('[data-testid=capture-score]').getAttribute('class');
  check('无有效分数时显示「待匹配」且不着绿', pend === '待匹配' && !pendCls.includes('good-t'), `${pend} ${pendCls}`);
  await p.evaluate(() => window.__backend.request('config.previewRoi', { clear: true }));
  await shot(p, '20-capture-after-cancel');
  await ctx.close();
}

// ═══════════ 4. 御三家：锁定字段显示实际值 ═══════════
{
  const { ctx, p } = await open(1150, 900, '?scene=setup&page=hunt');
  await p.locator('[data-testid=change-species]').click();
  await p.keyboard.type('草苗');
  await p.keyboard.press('Enter');
  await p.waitForTimeout(200);
  await p.locator('[data-testid=starter-toggle] input').check();
  await p.waitForTimeout(300);
  await p.locator('[data-testid=seed-config-edit]').click();
  await p.waitForTimeout(300);
  const lv = await p.locator('[data-testid=seed-locked-values]').innerText();
  check('御三家锁定项显示实际数值', lv.includes('41') && lv.includes('48') && lv.includes('-1'), lv.replace(/\n/g, ' '));
  check('御三家时序固定，模板允许自行截取', (await p.locator('[data-testid=open-template]').count()) === 1 && (await p.locator('[data-testid=seed-locked-note]').count()) === 1);
  check('御三家「新增配置」不可用', await p.locator('[data-testid=seed-config-new]').isDisabled());
  await p.locator('[data-testid=seed-config-editor]').scrollIntoViewIfNeeded();
  await shot(p, '21-starter-locked');
  await p.locator('[data-testid=open-template]').click();
  await p.locator('[data-testid=tpl-new]').waitFor();
  check('御三家画布中可编辑模板', await p.locator('[data-testid=mode-template]').isEnabled());
  await p.locator('[data-testid=framing-apply]').click();
  await p.locator('[data-testid=tpl-draft]').waitFor();
  await p.locator('[data-testid=seed-save]').click();
  await p.locator('[data-testid=seed-config-editor]').waitFor({ state: 'detached' });
  check('保存御三家模板保留时序', await p.evaluate(() => {
    const cfg = window.__backend.seedConfigs.find((c) => c.kind === 'starter');
    return cfg.hasTemplate && cfg.advanced.advanceDelay === 41 && cfg.advanced.advanceDelay2 === 48 && cfg.advanced.timelineNpc === -1;
  }));
  // 兼容明确锁定模板的 IPC 回执，保留原有只读入口及画布两处断言。
  await p.evaluate(() => window.__store.setState((s) => ({ seedConfigs: s.seedConfigs.map((c) =>
    c.kind === 'starter' ? { ...c, locked: ['template', ...c.locked] } : c) })));
  await p.locator('[data-testid=seed-config-edit]').click();
  await p.locator('[data-testid=seed-locked-note]').waitFor();
  check('显式锁定模板时不提供截取入口', (await p.locator('[data-testid=open-template]').count()) === 0);
  await p.locator('[data-testid=open-roi]').click();
  check('显式锁定模板时禁用画布模板模式', await p.locator('[data-testid=mode-template]').isDisabled());
  await p.keyboard.press('Escape');
  await ctx.close();
}

// ═══════════ 5. 854×480：画布确认与配置保存直接可见 ═══════════
{
  const { ctx, p } = await open(854, 480, '?scene=setup&page=hunt');
  check('854×480 无横向溢出（配置页）', await noHScroll(p));
  await p.locator('[data-testid=seed-config-new]').scrollIntoViewIfNeeded();
  await p.locator('[data-testid=seed-config-new]').click();
  await p.waitForTimeout(500);
  check('小窗：「保存配置」在视口内', await inView(p, '[data-testid=seed-save]'));
  check('小窗：「框选眼睛范围」在视口内或可滚到', (await p.locator('[data-testid=open-roi]').count()) === 1);
  await shot(p, '30-small-config-save');
  await p.locator('[data-testid=open-template]').scrollIntoViewIfNeeded();
  await p.locator('[data-testid=open-template]').click();
  await p.waitForTimeout(500);
  check('小窗：「应用并返回」在视口内', await inView(p, '[data-testid=framing-apply]'));
  check('小窗：画布「取消」在视口内', await inView(p, '[data-testid=framing-cancel]'));
  check('854×480 无横向溢出（画布）', await noHScroll(p));
  await shot(p, '31-small-canvas');
  await p.locator('[data-testid=framing-apply]').click();
  await p.waitForTimeout(400);
  check('小窗：应用后「保存配置」仍在视口内', await inView(p, '[data-testid=seed-save]'));
  await shot(p, '32-small-after-apply');
  await p.evaluate(() => window.__store.setState(() => ({ nav: { page: 'tid', seq: Date.now() } })));
  await p.waitForTimeout(500);
  await p.locator('.fields').first().scrollIntoViewIfNeeded();
  check('854×480 TID 页无横向溢出', await noHScroll(p));
  await shot(p, '33-small-tid');
  await ctx.close();
}

// ═══════════ 6. 运行摘要 ═══════════
{
  const { ctx, p } = await open(1150, 900, '?scene=waiting&page=hunt');
  await p.waitForTimeout(800);
  const rt = await p.locator('[data-testid=run-target]').innerText().catch(() => '');
  const card = await p.locator('[data-testid=target-run]').innerText().catch(() => '');
  check('运行页显示同一套条件组摘要', rt.includes('2 组条件') && card.includes('阿尔宙斯 · 2 组条件') && card.includes('第 2 组'), rt);
  await p.locator('[data-testid=target-run]').scrollIntoViewIfNeeded();
  await shot(p, '40-run-target');
  await ctx.close();
}

console.log('\nconsole errors:', errs.length ? '\n' + errs.join('\n') : 'none');
const fails = results.filter((r) => !r.ok);
console.log(`\n${results.length - fails.length}/${results.length} passed`);
await b.close();
process.exit(fails.length || errs.length ? 1 : 0);
