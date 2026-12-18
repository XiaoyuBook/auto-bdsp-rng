// Start the project Vite server, then run this script with its local URL.
import assert from 'node:assert/strict';
import { chromium } from 'playwright-core';

const browser = await chromium.launch(process.env.EDGE ? { executablePath: process.env.EDGE } : { channel: 'msedge' });
const url = process.argv[2] ?? 'http://127.0.0.1:5173/';
const page = await browser.newPage({ viewport: { width: 1150, height: 900 } });
const dialog = page.getByRole('dialog');
const button = (name) => dialog.getByRole('button', { name, exact: true });
const base = page.locator('#hunt-base-delay');
const summary = page.getByTestId('delay-btn');
const preview = page.getByTestId('hunt-delay-preview');
const toggle = page.getByTestId('starter-toggle').getByRole('checkbox');
const delayText = (value) => summary.getByText(String(value), { exact: true }).waitFor();
const save = async () => {
  await page.getByRole('button', { name: '保存配置', exact: true }).click();
  await page.getByText('有未保存的修改', { exact: true }).waitFor({ state: 'hidden' });
};
const choose = async (id) => {
  await page.getByTestId('change-species').click();
  const search = page.getByRole('combobox', { name: '更换目标精灵' });
  await search.fill(String(id));
  await search.press('Enter');
};
const setDelay = async (value) => {
  await summary.click();
  await base.fill(String(value));
  await button('确定').click();
  await delayText(value);
  await save();
};
const reopen = async () => {
  await page.locator('[data-nav=static]').click();
  await page.locator('[data-nav=hunt]').click();
  await summary.waitFor();
};
// 搜索上限和反查窗口收在「搜索与校正」里，重新进入页面后需要再展开一次。
const expandSearch = async () => {
  const fold = page.getByTestId('search-fold');
  if (await fold.getAttribute('aria-expanded') !== 'true') await fold.click();
  await page.locator('#hunt-search-range').waitFor();
};

try {
  await page.goto(`${url}?scene=setup&page=hunt`);
  await choose(493);
  await setDelay(43);
  await choose(491);
  await setDelay(57);
  await reopen();
  await delayText(57);
  await choose(493);
  await delayText(43);

  await choose(393);
  await setDelay(72);
  await setDelay(100);
  await toggle.check();
  await delayText(100);
  await save();
  await summary.click();
  assert.equal(await base.inputValue(), '100');
  await dialog.getByRole('alert').getByText('当前为 100', { exact: false }).waitFor();
  await base.fill('78');
  assert.equal(await button('确定').isDisabled(), true);
  await base.fill('72');
  await button('确定').click();
  await save();
  await delayText(72);

  await toggle.uncheck();
  await expandSearch();
  await page.locator('#hunt-search-range').fill('1000000000');
  await page.locator('#hunt-search-range').press('Tab');
  await page.locator('#hunt-reverse-window').fill('10000');
  await page.locator('#hunt-reverse-window').press('Tab');
  await save();
  await reopen();
  await expandSearch();
  assert.equal(await page.locator('#hunt-search-range').inputValue(), '1000000000');
  assert.equal(await page.locator('#hunt-reverse-window').inputValue(), '10000');

  const first = await page.evaluate(() => {
    const time = Date.now() - 1000;
    for (let round = 1; round <= 201; round++) {
      window.__backend.delaySamples.push({ species: 393, starter: false, round: time + round,
        value: round === 1 ? 41 : (round === 201 ? 66 : 67) });
    }
    // SPEC-08：样例后端只回显估算。保留真实分页及划除操作，只回放这两次固定的 Rust「上次实际」回执。
    const backend = window.__backend;
    const request = backend.request.bind(backend);
    window.delayActions = [];
    backend.request = async (cmd, payload) => {
      const response = await request(cmd, payload);
      if (cmd === 'hunt.setDelaySampleExcluded' || cmd === 'hunt.clearDelaySamples') window.delayActions.push([cmd, payload]);
      if (cmd === 'hunt.delaySamples' && payload.delay?.strategy === 'last') {
        const row = response.rows.find((sample) => !sample.excluded);
        window.delayActions.push([cmd, payload.species, payload.starter, payload.offset, response.total, row?.round, row?.candidates]);
        response.delay.nextEstimate = row?.candidates[0];
      }
      return response;
    };
    return time + 1;
  });
  await summary.click();
  await dialog.getByText('共 201 轮', { exact: true }).waitFor();
  await button('末页').click();
  const oldest = dialog.getByRole('row').filter({ has: page.getByRole('cell', { name: '41', exact: true }) });
  await oldest.getByText('固定策略不统计', { exact: true }).waitFor();
  await oldest.getByRole('button', { name: /^划除第/ }).click();
  await oldest.getByText('已划除', { exact: true }).waitFor();
  await oldest.getByRole('button', { name: /^恢复第/ }).click();
  await oldest.getByText('固定策略不统计', { exact: true }).waitFor();
  await button('首页').click();
  await button('上次实际').click();
  await preview.filter({ hasText: /^66$/ }).waitFor();
  const latest = dialog.getByRole('row').filter({ has: page.getByRole('cell', { name: '66', exact: true }) });
  await latest.getByRole('button', { name: /^划除第/ }).click();
  await preview.filter({ hasText: /^67$/ }).waitFor();
  assert.deepEqual(await page.evaluate(() => window.delayActions), [
    ['hunt.setDelaySampleExcluded', { species: 393, starter: false, round: first, excluded: true }],
    ['hunt.setDelaySampleExcluded', { species: 393, starter: false, round: first, excluded: false }],
    ['hunt.delaySamples', 393, false, 0, 201, first + 200, [66]],
    ['hunt.setDelaySampleExcluded', { species: 393, starter: false, round: first + 200, excluded: true }],
    ['hunt.delaySamples', 393, false, 0, 201, first + 199, [67]],
  ]);
  await button('指数平滑').click();
  await page.locator('#hunt-delay-alpha').fill('63');
  await page.locator('#hunt-delay-alpha').press('Tab');
  await page.locator('#hunt-delay-multiple').selectOption('weighted');
  await button('密集区间').click();
  await page.locator('#hunt-delay-dense').fill('8');
  await page.locator('#hunt-delay-dense').press('Tab');
  await button('清空样本').click();
  await button('保留样本').click();
  await dialog.getByText('共 201 轮', { exact: true }).waitFor();
  await button('清空样本').click();
  await button('确认清空').click();
  await dialog.getByText('当前物种暂无反查样本。', { exact: true }).waitFor();
  assert.deepEqual(await page.evaluate(() => window.delayActions.filter(([cmd]) => cmd === 'hunt.clearDelaySamples')),
    [['hunt.clearDelaySamples', { species: 393 }]]);
  await button('确定').click();
  await save();
  const savedProfile = await page.evaluate(async () => (await window.__backend.request('hunt.getConfig', {})).delaysBySpecies[393]);
  assert.equal(savedProfile.strategy, 'dense');
  assert.equal(savedProfile.ewmaAlpha, 0.63);
  assert.equal(savedProfile.denseIntervalWidth, 8);
  assert.equal(savedProfile.multiCandidatePolicy, 'weighted');

  await page.getByTestId('edit-group').first().click();
  await dialog.getByRole('tab', { name: '非闪', exact: true }).click();
  // 特性、性别、个性默认未启用。波加曼没有隐藏特性和无性别，只列出它能出现的取值。
  for (const key of ['ability', 'gender', 'characteristics']) await dialog.locator(`[data-filter=${key}]`).click();
  assert.equal(await dialog.getByRole('tab', { name: '隐藏特性', exact: true }).count(), 0);
  assert.equal(await dialog.getByRole('tab', { name: '无性别', exact: true }).count(), 0);
  await dialog.getByRole('tab', { name: '特性 2', exact: true }).click();
  await dialog.getByRole('tab', { name: '雌性', exact: true }).click();
  const characteristics = page.getByTestId('char-multi');
  await characteristics.getByRole('textbox').fill('爱慕虚荣');
  await characteristics.getByRole('button', { name: '有一点点爱慕虚荣', exact: true }).click();
  await page.getByTestId('group-ok').click();
  await save();
  const group = await page.evaluate(async () => (await window.__backend.request('hunt.getConfig', {})).target.groups[0]);
  assert.equal(group.shiny, 'none');
  assert.equal(group.ability, 1);
  assert.equal(group.gender, 'female');
  assert.deepEqual(group.characteristicIds, [26]);
  assert.deepEqual(group.characteristics, ['有一点点爱慕虚荣']);
  console.log('Hunt compatibility UI checks passed.');
} finally {
  await browser.close();
}
