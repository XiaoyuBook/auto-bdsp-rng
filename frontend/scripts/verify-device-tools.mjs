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
    // SPEC-14/25：预览只回放事件，首拍必须从 64 眨交接的 Adv 0 推进，不能改写测种锚点。
    const accepted = await page.evaluate(() => {
      const backend = window.__backend;
      const request = backend.request.bind(backend);
      window.liveCommands = [];
      backend.request = (cmd, payload) => {
        if (cmd.startsWith('capture.live')) window.liveCommands.push(cmd);
        return request(cmd, payload);
      };
      const anchor = window.__store.getState().acceptedCapture;
      backend.emit({ type: 'capture.live', ...anchor, active: true, adv: anchor.adv + 1 });
      return anchor;
    });
    assert.deepEqual([accepted.mode, accepted.adv], ['tid', 0]);
    await live.getByText('Adv 1', { exact: true }).waitFor();
    assert.equal(await page.evaluate(() => window.__store.getState().captureLive.adv), 1);
    await page.getByRole('button', { name: '停止活帧' }).click();
    await page.waitForFunction(() => window.__store.getState().captureLive.active === false);
    await page.getByRole('button', { name: '开启活帧' }).click();
    await page.waitForFunction(() => window.__store.getState().captureLive.active === true);
    assert.deepEqual(await page.evaluate(() => window.liveCommands), ['capture.liveStop', 'capture.liveStart']);
    assert.deepEqual(await page.evaluate(() => window.__store.getState().acceptedCapture), accepted);
    await page.getByRole('button', { name: '打开 ID 表' }).click();
    await page.getByTestId('tid-id-table').waitFor();
    await page.getByTestId('tid-id-table').getByText(/测种时间/).waitFor();
    await page.goto(`${origin}?page=ocr`);
    // SPEC-27：默认框不能参与批量识别。真实移动并保存两框，其余六框应跳过。
    const all = page.getByRole('button', { name: '测试全部' });
    await page.getByRole('button', { name: '重置性格' }).waitFor();
    assert.equal(await all.isDisabled(), true);
    for (const name of ['性格', '速度']) {
      await page.getByText(name, { exact: true }).click();
      await page.getByLabel('OCR 框选画面').press('ArrowRight');
      await page.getByRole('button', { name: `重置${name}`, disabled: false }).waitFor();
    }
    await all.click();
    await page.getByText('「固执」', { exact: true }).waitFor();
    await page.getByText('「146」', { exact: true }).waitFor();
    assert.equal(await page.getByText(/^「.*」$/).count(), 2);
    // SPEC-24/26：自动 TID 的 OCR 已退役。校准仍支持取消，下一次可以重新发起。
    assert.equal(await page.getByRole('tab', { name: 'TID', exact: true }).count(), 0);
    await page.getByRole('tab', { name: '判闪计时' }).click();
    const calibrate = page.getByRole('button', { name: '校准闪光间隔' });
    const reading = page.getByText('实测闪光间隔 1.200 秒 · 建议判闪阈值 1.440 秒', { exact: true });
    await calibrate.click();
    await reading.waitFor();
    await page.evaluate(() => {
      const backend = window.__backend;
      const request = backend.request.bind(backend);
      let cancel;
      backend.request = async (cmd, payload) => {
        if (cmd === 'ocr.calibrateShiny' && !cancel) return new Promise((_, reject) => { cancel = reject; });
        const response = await request(cmd, payload);
        if (cmd === 'ocr.cancel') cancel(new Error('OCR 已取消。'));
        return response;
      };
    });
    await calibrate.click();
    await page.getByRole('button', { name: '取消识别' }).click();
    await page.getByRole('alert').filter({ hasText: 'OCR 已取消。' }).waitFor();
    assert.equal(await reading.isVisible(), false);
    await calibrate.click();
    await reading.waitFor();
    assert.equal(await page.getByRole('alert').count(), 0);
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
