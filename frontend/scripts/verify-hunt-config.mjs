// 用 Playwright 操作配置和运行页。先启动 npm.cmd --prefix frontend run dev。
import assert from 'node:assert/strict';
import { chromium } from 'playwright-core';

const browser = await chromium.launch(process.env.EDGE ? { executablePath: process.env.EDGE } : { channel: 'msedge' });
const base = process.argv[2] ?? 'http://127.0.0.1:5173/';
const open = async () => {
  const page = await browser.newPage({ viewport: { width: 1150, height: 900 } });
  await page.goto(`${base}?scene=setup&page=hunt`);
  await page.getByTestId('target-name').waitFor();
  return page;
};
const button = (page, name) => page.getByRole('button', { name, exact: true });
const configButton = (page) => button(page, '保存配置');
const toggle = (page) => page.getByTestId('starter-toggle').getByRole('checkbox');
const delayButton = (page) => page.getByTestId('delay-btn');
const dialog = (page) => page.getByRole('dialog');
const value = (page, id) => page.locator(id).inputValue();
const save = async (page) => {
  await configButton(page).click();
  await page.waitForFunction(() => [...document.querySelectorAll('button')].some((node) =>
    node.textContent?.trim() === '保存配置' && node.disabled) && !document.body.textContent?.includes('有未保存的修改'));
};
const species = async (page, id) => {
  await page.getByTestId('change-species').click();
  const search = page.getByRole('combobox', { name: '更换目标精灵' });
  await search.fill(String(id));
  await search.press('Enter');
};
const openDelay = async (page, frames) => {
  await delayButton(page).getByText(String(frames), { exact: true }).waitFor();
  await delayButton(page).click();
  assert.equal(await value(page, '#hunt-base-delay'), String(frames));
};
const resetPage = async (page) => {
  await page.locator('[data-nav=static]').click();
  await page.locator('[data-nav=hunt]').click();
  await page.getByTestId('target-name').waitFor();
};

try {
  const page = await open();
  await species(page, 387);
  await toggle(page).check();
  await openDelay(page, 66);
  await page.locator('#hunt-base-delay').fill('74');
  await button(dialog(page), '确定').click();
  await save(page);
  await species(page, 390);
  await openDelay(page, 66);
  await button(dialog(page), '取消').click();
  await save(page);
  await resetPage(page);
  await openDelay(page, 66);
  await button(dialog(page), '取消').click();
  await species(page, 387);
  await openDelay(page, 74);
  await button(dialog(page), '取消').click();
  await page.close();

  const initialized = await open();
  await species(initialized, 387);
  await toggle(initialized).check();
  await save(initialized);
  await initialized.evaluate(() => {
    window.__backend.delaySamples.push({ species: 387, starter: true, round: Date.now(), value: 65 });
  });
  await toggle(initialized).uncheck();
  await save(initialized);
  await toggle(initialized).check();
  await openDelay(initialized, 66);
  await dialog(initialized).getByRole('cell', { name: '65', exact: true }).waitFor();
  await initialized.close();

  const run = await open();
  await run.evaluate(() => {
    const backend = window.__backend;
    // SPEC-9C：当前配置分别保存普通和托管阈值，不能指望退役的单阈值迁移替测试补字段。
    backend.hunt = { ...backend.hunt, target: { ...backend.hunt.target, species: 387 }, starterAuto: true,
      start: 'capture', loop: { kind: 'count', count: 2 }, shinyThresholdSec: 4, starterShinyThresholdSec: 6.5 };
  });
  await resetPage(run);
  assert.equal(await value(run, '#hunt-shiny-threshold'), '6.5');
  await toggle(run).uncheck();
  assert.equal(await value(run, '#hunt-shiny-threshold'), '4');
  await run.locator('#hunt-shiny-threshold').fill('0');
  await run.locator('#hunt-shiny-threshold').press('Tab');
  await toggle(run).check();
  await save(run);
  assert.equal(await value(run, '#hunt-shiny-threshold'), '6.5');
  const saved = await run.evaluate(() => window.__backend.request('hunt.getConfig', {}));
  assert.deepEqual([saved.target.species, saved.starterAuto, saved.shinyThresholdSec, saved.starterShinyThresholdSec], [387, true, 0, 6.5]);
  await run.getByTestId('start').click();
  const frozen = run.getByTestId('frozen').locator('dd');
  await frozen.nth(0).getByText('66', { exact: false }).waitFor();
  await button(run, '调整 delay 策略（下轮生效）').click();
  await run.locator('#hunt-base-delay').fill('72');
  await button(dialog(run), '保存').click();
  await dialog(run).waitFor({ state: 'hidden' });
  assert.match(await frozen.nth(0).innerText(), /^66\b/);
  assert.match(await frozen.nth(1).innerText(), /^72\b/);
  await run.getByTestId('stop').click();
  await button(run, '返回配置').click();
  await openDelay(run, 72);
  await button(dialog(run), '取消').click();
  await toggle(run).uncheck();
  assert.equal(await value(run, '#hunt-shiny-threshold'), '0');
  await save(run);
  await toggle(run).check();
  await openDelay(run, 72);
  await run.close();
  // 对齐：原反例为 1411 宽（实机 150% 缩放）时数字框比选择框宽、两列标题错开、开始按钮被挤到下一行；
  // 选「指定次数」后多出的轮数框又把启动检查挤成省略号。目标横幅右半要与下方右列同宽对齐。
  for (const width of [900, 1150, 1411, 2000, 2600]) {
    const view = await browser.newPage({ viewport: { width, height: 900 } });
    await view.goto(`${base}?scene=setup&page=hunt`);
    await view.getByTestId('target-name').waitFor();
    await view.selectOption('#hunt-sync-mode', 'sync');
    await view.getByTestId('loop-btn').click();
    await view.locator('[data-loop=count]').click();
    assert.equal(await view.locator('#hunt-loop-count').evaluate((input) => input === document.activeElement), true, '选「指定次数」后直接输入轮数');
    await view.locator('#hunt-loop-count').press('Enter');
    await view.locator('.ab-loop-pop').waitFor({ state: 'detached' });
    const layout = await view.evaluate(() => {
      const box = (el) => el.getBoundingClientRect();
      const edges = (el) => [Math.round(box(el).left), Math.round(box(el).right)];
      const cards = [...document.querySelectorAll('.hunt-cfg .cfg-cols .grp')].map((grp) => ({
        line: Math.round(box(grp).right - 14),
        controls: [...grp.querySelectorAll('.lrow > .sel, .lrow > .inp, .lrow > .row, .slot > .lbl + *')].filter((el) => box(el).width > 0).map(edges),
        ends: [...grp.querySelectorAll('.lrow > .switch, .lrow-chev')].map((el) => Math.round(box(el).right)),
      }));
      const heads = Object.fromEntries([...document.querySelectorAll('.hunt-cfg .gsec-t')].map((el) => [el.textContent.replace(/[^\u4e00-\u9fa5]/g, '').slice(0, 5), Math.round(box(el).top)]));
      const cols = [...document.querySelectorAll('.hunt-cfg .cfg-col')].map((el) => [Math.round(box(el).left), Math.round(box(el).bottom)]);
      const start = box(document.querySelector('[data-testid=start]'));
      const seg = box(document.querySelector('.hunt-bar .ab-opts'));
      const cut = [...document.querySelectorAll('.hunt-bar .ab-t b, .hunt-bar .ab-t small')].filter((el) => el.scrollWidth > el.clientWidth + 1).map((el) => el.textContent);
      return {
        cards, heads, cols, cut,
        side: [...document.querySelectorAll('.tgt-side .lrow > .sel')].map(edges),
        script: edges(document.querySelector('[data-slot=seed] > .lbl + *')),
        start: [Math.round(start.right), Math.round(start.top), Math.round(start.bottom)], seg: [Math.round(seg.top), Math.round(seg.bottom)],
        save: Math.round(box(document.querySelector('.hunt-cfg .page-hero .btn:last-child')).right), right: Math.round(box(document.querySelector('.hunt-cfg .cfg-cols')).right),
      };
    });
    for (const card of layout.cards) {
      for (const [, right] of card.controls) assert.ok(Math.abs(right - card.line) <= 1, `${width}: 控件右缘 ${right} 应在 ${card.line}`);
      assert.equal(new Set(card.controls.map(([left]) => left)).size <= 1, true, `${width}: 同一卡片控件左缘 ${JSON.stringify(card.controls)}`);
      for (const right of card.ends) assert.ok(Math.abs(right - card.line) <= 1, `${width}: 开关或箭头右缘 ${right} 应在 ${card.line}`);
    }
    assert.equal(layout.start[0], layout.right, `${width}: 开始按钮右缘对齐卡片`);
    assert.equal(layout.save, layout.right, `${width}: 保存按钮右缘对齐卡片`);
    assert.deepEqual(layout.cut, [], `${width}: 启动检查文字不应被截断`);
    const [left, right] = layout.cols;
    if (left[0] === right[0]) { await view.close(); continue; }
    // 两列：时序与判闪对脚本、眼睛识别对过场与续搜，各自标题同高，两列底边齐平。
    assert.equal(layout.heads['时序与判闪'], layout.heads['脚本'], `${width}: 时序与判闪、脚本标题应同高`);
    assert.equal(layout.heads['眼睛识别'], layout.heads['过场与续搜'], `${width}: 眼睛识别、过场与续搜标题应同高`);
    assert.ok(Math.abs(left[1] - right[1]) <= 1, `${width}: 两列底边 ${left[1]} 与 ${right[1]} 应齐平`);
    assert.equal(layout.side.length, 2, `${width}: 队首同步与同步性格应在目标横幅右半`);
    for (const edge of layout.side) for (const k of [0, 1]) assert.ok(Math.abs(edge[k] - layout.script[k]) <= 1, `${width}: 横幅右半控件 ${edge} 应与右列控件 ${layout.script} 对齐`);
    assert.ok(layout.start[1] < layout.seg[1] && layout.start[2] > layout.seg[0], `${width}: 开始按钮与起点在同一行`);
    await view.close();
  }
  console.log('Hunt UI checks passed.');
} finally {
  await browser.close();
}
