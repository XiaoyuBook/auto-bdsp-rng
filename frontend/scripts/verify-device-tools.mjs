// Against the Vite development preview: node frontend/scripts/verify-device-tools.mjs http://127.0.0.1:5185/
import assert from 'node:assert/strict';
import { chromium } from 'playwright-core';

const origin = process.argv[2] ?? 'http://127.0.0.1:5173/';
const executablePath = process.env.EDGE ?? 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe';
const browser = await chromium.launch({ executablePath });
try {
  for (const viewport of [{ width: 1_150, height: 900 }, { width: 854, height: 480 }]) {
    const context = await browser.newContext({ viewport });
    const page = await context.newPage();
    const errors = [];
    page.on('pageerror', (error) => errors.push(error.message));
    await page.goto(`${origin}?page=capture`);
    const edit = page.getByTestId('capture-config-edit');
    await edit.click();
    await page.getByTestId('open-roi').click();
    await page.getByTestId('zoom-sel').click();
    await page.getByTestId('framing-apply').click();
    await page.getByTestId('seed-test').click();
    await page.getByTestId('seed-test-result').waitFor();
    assert.equal(await page.evaluate(() => window.__store.getState().acceptedCapture), null);
    await page.getByTestId('seed-cancel').click();
    await page.getByRole('button', { name: 'TID/SID 测种（64 次）' }).click();
    const live = page.getByTestId('capture-live-values');
    await live.waitFor();
    const initial = await page.evaluate(() => window.__store.getState().captureLive.adv);
    await page.waitForFunction((adv) => window.__store.getState().captureLive.adv > adv, initial);
    await page.getByRole('button', { name: '停止活帧' }).click();
    await page.waitForFunction(() => window.__store.getState().captureLive.active === false);
    await page.getByRole('button', { name: '开启活帧' }).click();
    await page.waitForFunction(() => window.__store.getState().captureLive.active === true);
    await page.getByRole('button', { name: '打开 ID 表' }).click();
    await page.getByTestId('tid-id-table').waitFor();
    await page.getByTestId('tid-id-table').getByText(/测种时间/).waitFor();
    await page.goto(`${origin}?page=ocr`);
    await page.getByRole('button', { name: '测试全部' }).click();
    await page.getByText('「固执」', { exact: true }).waitFor();
    await page.getByText('「146」', { exact: true }).waitFor();
    await page.getByRole('tab', { name: '判闪计时' }).click();
    await page.getByRole('button', { name: '校准闪光间隔' }).click();
    await page.getByText('实测闪光间隔 1.200 秒').waitFor();
    await page.getByRole('tab', { name: 'TID', exact: true }).click();
    await page.getByRole('button', { name: '识别', exact: true }).click();
    await page.getByRole('button', { name: '取消识别' }).click();
    await page.getByRole('alert').filter({ hasText: '取消识别' }).waitFor();
    assert.equal(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
    assert.deepEqual(errors, []);
    await context.close();
    console.log(`PASS ${viewport.width}×${viewport.height} 捕捉草稿、活帧、TID 和 OCR`);
  }

  const page = await browser.newPage();
  await page.goto(`${origin}?page=script`);
  const editor = page.getByTestId('script-editor');
  await editor.fill('# TesserDetect\nWAIT 4000\nPRINT finished');
  await page.getByTestId('script-run').click();
  await page.getByRole('button', { name: '暂停', exact: true }).click();
  await page.getByRole('button', { name: '继续运行' }).waitFor();
  await editor.fill('# TesserDetect\nWAIT 4000\nPRINT edited');
  await page.getByRole('button', { name: '继续运行' }).click();
  await page.getByRole('button', { name: '停止', exact: true }).click();
  await page.getByRole('button', { name: '帮助、日志与更新' }).click();
  await page.getByRole('button', { name: '检查更新…' }).click();
  await page.getByLabel('启动时自动检查更新').uncheck();
  await page.getByRole('button', { name: '检查更新', exact: true }).click();
  await page.getByRole('button', { name: '下载完整 ZIP' }).click();
  await page.getByText('校验通过，等待重启').waitFor();
  page.on('dialog', (dialog) => dialog.accept());
  await page.getByRole('button', { name: '重启并安装' }).click();
  await page.getByText('新版启动已确认').waitFor();
  console.log('PASS 脚本暂停、修改与继续，更新偏好、完整 ZIP 校验与安装状态');
} finally {
  await browser.close();
}
