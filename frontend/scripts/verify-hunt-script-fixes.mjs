// 启动开发预览后运行 node frontend/scripts/verify-hunt-script-fixes.mjs [预览地址]。
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { chromium } from 'playwright-core';

const base = process.argv[2] ?? 'http://127.0.0.1:5173/';
const preflight = JSON.parse(readFileSync(new URL('../../crates/core_scenarios/tests/fixtures/sample-preflight.json', import.meta.url), 'utf8'));
const browser = await chromium.launch(process.env.EDGE ? { executablePath: process.env.EDGE } : { channel: 'msedge' });
try {
  for (const [slot, path] of [['transition', '达克莱伊过场.txt'], ['escape', '我的/逃跑.txt']]) {
    const page = await browser.newPage({ viewport: { width: 1150, height: 900 } });
    page.setDefaultTimeout(10000);
    await page.goto(`${base}?scene=setup&page=static`);
    await page.waitForFunction(() => window.__store?.getState().connected);
    // SPEC-03/19：失效路径回放网关缺项，选择有效脚本后恢复样例回执。取消和保存仍由页面处理。
    await page.evaluate(({ slot, path, issue }) => {
      const backend = window.__backend;
      backend.hunt.escapeContinue = slot === 'escape';
      backend.hunt.scripts.shiny = '达克莱伊.txt';
      backend.hunt.scripts[slot] = '已移走.txt';
      const request = backend.request.bind(backend);
      backend.request = async (command, payload) => {
        const result = await request(command, payload);
        if (command === 'hunt.preflight' && payload.config.scripts[slot] !== path) {
          result.items = [...result.items.filter((item) => item.id !== slot), issue];
        }
        return result;
      };
    }, { slot, path, issue: preflight[slot] });
    await page.locator('[data-nav=hunt]').click();
    // 过场与逃跑槽常显；展开再收起「搜索与校正」会让配置区整体重绘，用来确认已取消的补齐不会重放。
    const rerender = page.getByTestId('search-fold');
    const target = page.locator(`[data-slot=${slot}]`);
    const search = target.getByPlaceholder('输入脚本名称关键词');
    const row = page.locator(`[data-fix=${slot}]`);
    // 补齐按钮在启动检查浮层里，点之前先悬停按钮让浮层出现。
    const openChecks = () => page.getByTestId('launch-check').hover();
    // 停机建议也会在配置页挂载前发起补齐，须等到正确的槽挂载后再消费。
    await row.waitFor({ state: 'attached' });
    await page.evaluate((slot) => {
      const report = { runId: 'repair', round: 1, phase: 'idle', code: 'scriptError', title: '脚本失效', detail: '脚本文件不存在',
        evidence: [], candidateIds: [], suggestions: [{ label: '重选脚本', action: { kind: 'pickScript', slot } }] };
      window.__store.setState(() => ({ task: { runId: report.runId, kind: 'hunt', round: 1, status: 'stopped', phase: 'idle',
        loop: { kind: 'once' }, timeline: [], history: [], report } }));
    }, slot);
    await page.getByRole('button', { name: '重选脚本' }).click();
    await search.press('Escape');
    for (const entry of [row, page.getByTestId('blocker-fix')]) {
      assert.equal(await target.isVisible(), true);
      await openChecks();
      await entry.click();
      await search.waitFor();
      assert.equal(await search.evaluate((input) => input === document.activeElement), true);
      await search.fill('上次取消的搜索');
      await search.press('Escape');
      await search.waitFor({ state: 'hidden' });
      assert.equal(await target.getByText('已移走.txt').isVisible(), true);
      await rerender.click();
      await rerender.click();
      assert.equal(await search.count(), 0, '重绘不能重放已取消的补齐');
    }
    await openChecks();
    await row.click();
    await search.fill('上次取消的搜索');
    await search.press('Escape');
    await openChecks();
    await row.click();
    assert.equal(await search.inputValue(), '');
    await target.getByRole('option').filter({ hasText: path }).click();
    // 浮层收起后补齐按钮仍在文档里，要等预检回执把这一项移除。
    await row.waitFor({ state: 'detached' });
    assert.equal(await search.count(), 0);
    assert.equal(await page.getByTestId('start').isEnabled(), true);
    assert.equal(await page.evaluate((slot) => window.__backend.hunt.scripts[slot], slot), '已移走.txt');
    await page.getByRole('button', { name: '保存配置', exact: true }).click();
    await page.waitForFunction(([slot, path]) => window.__backend.hunt.scripts[slot] === path, [slot, path]);
    if (slot === 'transition') {
      // SPEC-03：配置 ID 失效时也要定位到选择框，不得误开脚本列表或自动选择唯一的配置。
      await page.locator('[data-nav=static]').click();
      await page.evaluate(() => { window.__backend.hunt.transitionConfigId = undefined; });
      await page.locator('[data-nav=hunt]').click();
      const select = page.getByRole('combobox', { name: '过场校正配置' });
      for (const entry of [page.locator('[data-fix=transitionConfig]'), page.getByTestId('blocker-fix')]) {
        await openChecks();
        await entry.click();
        assert.equal(await select.inputValue(), '');
        assert.equal(await select.evaluate((node) => node === document.activeElement), true);
        assert.equal(await search.count(), 0);
        // 先移开焦点，第二个入口要重新定位到选择框
        await select.evaluate((node) => node.blur());
      }
    }
    await page.close();
    console.log(`PASS ${slot} 从过场与续搜重新补齐、取消及选择`);
  }
} finally {
  await browser.close();
}
