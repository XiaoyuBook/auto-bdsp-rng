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
  console.log('Hunt UI checks passed.');
} finally {
  await browser.close();
}
