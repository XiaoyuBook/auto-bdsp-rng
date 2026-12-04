const assert = require('node:assert/strict');
const fs = require('node:fs/promises');
const { readFileSync } = require('node:fs');
const path = require('node:path');
const { app, BrowserWindow, dialog } = require('electron');

const missing = process.argv.includes('--missing-runtime');
const work = process.env.AUTO_BDSP_TEST_DIRECTORY;
app.setPath('userData', work);
const exportPath = path.join(work, '定点测试.csv');
const cancelPath = path.join(work, '不覆盖.csv');
let cancelSave = false;
let blockedRename;
const originalRename = fs.rename;
fs.rename = async (from, to) => {
  if (blockedRename && to === exportPath) {
    blockedRename.entered.resolve();
    await blockedRename.release.promise;
  }
  return originalRename(from, to);
};
dialog.showSaveDialog = async () => cancelSave
  ? { canceled: true, filePath: cancelPath }
  : { canceled: false, filePath: exportPath };
require('../main.cjs');

const original = [
  [0, 570639824, 570642538, [4, 23, 15, 30, 19, 26]],
  [1, 2412930810, 2452903364, [23, 15, 30, 19, 26, 18]],
  [2, 570642538, 715243415, [15, 30, 19, 26, 18, 25]],
  [3, 2452903364, 3067672975, [30, 19, 26, 18, 25, 27]],
  [4, 715243415, 249593662, [19, 26, 18, 25, 27, 16]],
  [5, 3067672975, 3200942419, [26, 18, 25, 27, 16, 12]],
  [6, 249593662, 422632474, [18, 25, 27, 16, 12, 0]],
  [7, 3200942419, 3906296370, [25, 27, 16, 12, 0, 15]],
  [8, 422632474, 1698808217, [27, 16, 12, 0, 15, 29]],
  [9, 3906296370, 267060347, [16, 12, 0, 15, 29, 20]],
];
const request = {
  seed0: '1234567887654321', seed1: '8765432112345678', initialAdv: 0, extraAdv: 9,
  offset: 0, species: 387, lead: 'none', filter: {},
};
const hex = value => value.toString(16).toUpperCase().padStart(8, '0');
const js = (window, code) => window.webContents.executeJavaScript(code);
const delay = ms => new Promise(resolve => setTimeout(resolve, ms));
async function waitFor(get, label, timeout = 15_000) {
  const end = Date.now() + timeout;
  while (Date.now() < end) {
    const result = await get();
    if (result) return result;
    await delay(40);
  }
  throw new Error(`等待 ${label} 超时`);
}
const rpc = (window, command, payload) => js(window, `window.desktop.request(${JSON.stringify(command)}, ${JSON.stringify(payload)})`);
const subscribe = window => js(window, `(() => {
  window.testEvents = [];
  window.testUnsubscribe = window.desktop.subscribe(event => window.testEvents.push(event));
})()`);
const terminal = (window, jobId) => waitFor(() => js(window, `window.testEvents.find(e => e.type === 'static.progress' && e.jobId === ${JSON.stringify(jobId)} && e.done)`), '定点终态');
const waitInterface = window => waitFor(() => js(window, `Boolean(window.desktop && document.body.textContent.includes('定点数据'))`), '桌面界面');
const runQuery = async (window, query) => {
  const { jobId } = await rpc(window, 'static.generate', { query });
  const done = await terminal(window, jobId);
  assert.equal(done.error, undefined);
  assert.equal(done.cancelled, undefined);
  return { jobId, done };
};

const timeout = setTimeout(() => { console.error('Electron 端到端测试超时'); app.exit(1); }, 90_000);
app.whenReady().then(async () => {
  const main = await waitFor(() => BrowserWindow.getAllWindows()[0], '主窗口');
  await waitInterface(main);
  assert.equal(await js(main, `Boolean(window.__backend || document.querySelector('[data-testid="sample-badge"]'))`), false);
  await subscribe(main);
  const hello = await waitFor(() => js(main, `window.testEvents.find(e => e.type === 'hello'${missing ? ' && e.runtimeError' : ''})`), '实际会话');
  assert.equal(hello.sample, false);
  if (missing) {
    assert.match(hello.runtimeError, /poke-runtime\.exe/);
    await waitFor(() => js(main, `document.body.textContent.includes('poke-runtime.exe')`), '界面展示运行时路径错误');
    await assert.rejects(rpc(main, 'static.generate', { query: request }), /poke-runtime\.exe/);
    console.log('PASS 缺少运行时显示具体原因');
    return;
  }
  assert.equal(hello.runtimeError, undefined);
  assert.deepEqual(await js(main, `window.testEvents.find(e => e.type === 'devices').devices.video`), { status: 'disconnected' });

  if (process.argv.includes('--test-starter-delay')) {
    const { testStarterDelay } = require('./electron-starter-delay.cjs');
    await testStarterDelay({ evaluate: code => js(main, code), waitFor, call: (command, payload = {}) => rpc(main, command, payload),
      async reload() {
        const loaded = new Promise(resolve => main.webContents.once('did-finish-load', resolve));
        main.reload();
        await loaded;
        await waitInterface(main);
      } });
    return;
  }

  if (process.argv.includes('--test-automation')) {
    const { testAutomation } = require('./electron-automation.cjs');
    await testAutomation({ main, ready: waitInterface, rpc, js, subscribe, waitFor, BrowserWindow, exportPath });
    return;
  }
  if (process.argv.includes('--test-devices')) {
    const { testDevices } = require('./electron-devices.cjs');
    await testDevices({ main, ready: waitInterface, rpc, js, subscribe, waitFor, BrowserWindow });
    return;
  }

  const { jobId, done } = await runQuery(main, request);
  assert.deepEqual([done.scanned, done.range, done.matched], [10, 10, 10]);
  const page = await rpc(main, 'static.page', { jobId, offset: 0, limit: 10 });
  assert.deepEqual(page.rows.map(r => [r.adv, r.ec, r.pid, r.ivs, r.shiny]), original.map(row => [row[0], hex(row[1]), hex(row[2]), row[3], 'none']));
  console.log('PASS 草苗龟 10 帧与上游 Adv、EC、PID、IV、异色完全一致');

  const uiQuery = { ...request, extraAdv: 0 };
  await js(main, `localStorage.setItem('static.q', ${JSON.stringify(JSON.stringify(uiQuery))})`);
  let mounted = new Promise(resolve => main.webContents.once('did-finish-load', resolve));
  main.reload();
  await mounted;
  await waitInterface(main);
  await subscribe(main);
  await waitFor(() => js(main, `Boolean(document.querySelector('[data-testid="result-count"]')?.textContent.includes('10'))`), '重载后的查询结果');
  await js(main, `document.querySelector('h3').textContent === '查询条件' ? document.querySelector('h3').click() : [...document.querySelectorAll('h3')].find(node => node.textContent === '查询条件').click()`);
  const generateButton = '[data-testid="generate"]';
  await waitFor(() => js(main, `Boolean(document.querySelector(${JSON.stringify(generateButton)})?.matches(':enabled'))`), '生成按钮');
  await js(main, `document.querySelector('[data-testid="static-add-group"]').click()`);
  await waitFor(() => js(main, `Boolean(document.querySelector('[data-testid="filter-modal"]'))`), '高级条件编辑');
  await js(main, `(() => {
    const field = document.querySelector('[aria-label="HP 能力值最小"]');
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(field, '20');
    field.dispatchEvent(new Event('input', { bubbles: true }));
  })()`);
  await js(main, `document.querySelector('[data-testid="group-ok"]').click()`);
  await waitFor(() => js(main, `document.querySelector('[data-testid="static-groups"]')?.textContent.includes('20')`), '保存能力值条件');
  await js(main, `document.querySelector(${JSON.stringify(generateButton)}).click()`);
  await waitFor(() => js(main, `document.querySelector('[data-testid="static-table"] tbody')?.textContent.includes('220345D0') && document.querySelectorAll('[data-testid="static-table"] tbody tr').length === 1`), '页面实际渲染一帧');
  const rowTitle = await js(main, `document.querySelector('[data-testid="static-table"] tbody tr').title`);
  assert.match(rowTitle, /命中条件组 1/);
  console.log('PASS 定点页能力值条件和生成按钮查询原生结果');

  await js(main, `window.desktop.openPreview()`);
  const preview = await waitFor(() => BrowserWindow.getAllWindows().find(window => window !== main), '独立预览');
  await waitFor(() => js(preview, `Boolean(window.desktop && location.hash === '#/preview')`), '预览桥接');
  await subscribe(preview);
  assert.deepEqual(await terminal(preview, jobId), done, '预览拿到既有 job 的终态');
  await assert.rejects(rpc(preview, 'static.generate', { query: request }), /无权访问/);
  const live = await runQuery(main, request);
  assert.deepEqual(await terminal(preview, live.jobId), live.done, '预览收到新查询的实时事件');
  preview.close();
  const unloaded = new Promise(resolve => main.webContents.once('did-finish-load', resolve));
  main.reload();
  await unloaded;
  await waitInterface(main);
  await subscribe(main);
  assert.deepEqual(await terminal(main, live.jobId), live.done, '重载仍获得同一 job');
  console.log('PASS 桌面预览和重载共享既有会话');

  const iv = await rpc(main, 'iv.calc', { species: 387, level: 5, nature: '自大', stats: [20, 12, 12, 11, 12, 8], evs: [0, 0, 0, 0, 0, 0] });
  assert.equal(iv.length, 1);
  assert.equal(iv[0].nature, '自大');
  assert.ok(iv[0].ranges.every(([min, max], i) => min <= original[0][3][i] && max >= original[0][3][i]));
  console.log('PASS 无设备个体值计算');

  let zero = await runQuery(main, { ...request, extraAdv: 0, offset: 9 });
  const row = (await rpc(main, 'static.page', { jobId: zero.jobId, offset: 0, limit: 1 })).rows[0];
  assert.equal(row.adv, 0);
  assert.equal(row.pid, hex(original[9][2]));
  assert.equal(zero.done.scanned, 1);
  const started = await runQuery(main, { ...request, initialAdv: 7, extraAdv: 4097, offset: 11 });
  const large = started.jobId;
  const boundary = await rpc(main, 'static.page', { jobId: large, offset: 4095, limit: 3 });
  assert.deepEqual(boundary.rows.map(r => r.adv), [4102, 4103, 4104]);
  assert.equal(started.done.scanned, 4098);
  const full = [];
  for (let offset = 0; offset < 4098; offset += 200) {
    full.push(...(await rpc(main, 'static.page', { jobId: large, offset, limit: 200 })).rows);
  }
  for (const key of ['iv0', 'iv1', 'iv2', 'iv3', 'iv4', 'iv5', 'ivsum']) {
    const value = key === 'ivsum' ? row => row.ivs.reduce((a, b) => a + b, 0) : row => row.ivs[Number(key.slice(2))];
    const expected = full.toSorted((a, b) => value(b) - value(a) || a.adv - b.adv);
    const sorted = await rpc(main, 'static.page', { jobId: large, offset: 0, limit: 12, sort: { key, dir: -1 } });
    assert.deepEqual(sorted.rows, expected.slice(0, 12));
  }
  const target = full.find((r, i) => i > 200 && full.findIndex(other => other.pid === r.pid || other.ec === r.pid || String(other.adv).startsWith(r.pid)) === i);
  assert.ok(target);
  const found = await rpc(main, 'static.page', { jobId: large, offset: 0, limit: 0, findPrefix: target.pid.toLowerCase() });
  assert.equal(found.foundIndex, target.adv - 7);
  console.log('PASS 追加 0、非零 Offset、4095–4097 批次边界、IV 排序和跨页前缀');

  await fs.writeFile(exportPath, 'previous data');
  const exported = await rpc(main, 'static.export', { jobId: large, format: 'csv' });
  assert.deepEqual(exported, { path: exportPath, rows: 4098 });
  const csv = (await fs.readFile(exportPath, 'utf8')).trimEnd().split(/\r?\n/);
  assert.equal(csv.length, 4099);
  assert.match(csv.at(-1), /^"?4104[",]/);
  await fs.writeFile(cancelPath, 'keep this');
  cancelSave = true;
  assert.deepEqual(await rpc(main, 'static.export', { jobId: large, format: 'txt' }), { cancelled: true });
  assert.equal(await fs.readFile(cancelPath, 'utf8'), 'keep this');
  console.log('PASS 完整 CSV 和取消保存保留原文件');

  const first = await rpc(main, 'static.generate', { query: { ...request, extraAdv: 50_000_000 } });
  await rpc(main, 'static.cancel', first);
  const next = await runQuery(main, { ...request, extraAdv: 0 });
  assert.notEqual(next.jobId, first.jobId);
  assert.ok((await terminal(main, first.jobId)).cancelled);
  assert.equal((await rpc(main, 'static.page', { jobId: next.jobId, offset: 0, limit: 1 })).rows[0].ec, hex(original[0][1]));
  console.log('PASS 取消后立即发起新任务');

  const pid = hex(original[0][2]);
  const profile = { version: 'SP', tid: 12345, sid: 54321 };
  const exact = await runQuery(main, { ...request, pid: pid.toLowerCase(), profile });
  const exactPage = await rpc(main, 'static.page', { jobId: exact.jobId, offset: 0, limit: 12 });
  assert.deepEqual(exactPage.appliedProfile, { ...profile, pid });
  assert.ok(exactPage.rows.length && exactPage.rows.every(row => row.pid === pid));
  const table = await rpc(main, 'tid.table.generate', { seed0: request.seed0, seed1: request.seed1, range: 2_000_000 });
  const limitError = await js(main, `window.desktop.request('tid.rows', ${JSON.stringify({ tableId: table.tableId,
    sort: { key: 'tid', dir: 1 }, offset: 0, limit: 10 })}).then(() => null, error => ({
      code: error.code, limit: error.limit, viewTotal: error.viewTotal, hasGuidance: !!error.guidance
    }))`);
  assert.deepEqual(limitError, { code: 'TID_NON_ADV_SORT_CAP_EXCEEDED', limit: 2_000_000, viewTotal: 2_000_001, hasGuidance: true });
  assert.equal((await rpc(main, 'tid.rows', { tableId: table.tableId, offset: 0, limit: 1 })).rows.length, 1);
  console.log('PASS 精确 PID 元数据与 TID 排序上限通过真实预加载桥传输');

  blockedRename = { entered: Promise.withResolvers(), release: Promise.withResolvers() };
  cancelSave = false;
  await fs.writeFile(exportPath, 'prior export');
  const transferId = 'electron-confirmed-static';
  const saving = rpc(main, 'static.export', { jobId: exact.jobId, format: 'csv', operationId: transferId });
  await Promise.race([blockedRename.entered.promise, saving.then(() => { throw new Error('导出未等待原子替换。'); })]);
  try {
    const activity = await rpc(main, 'app.activity', {});
    assert.equal(activity.blockers.find(item => item.id === transferId)?.stage, 'saving');
    assert.deepEqual(await rpc(main, 'transfer.cancel', { operationId: transferId }), { cancelled: false });
    const closed = new Promise(resolve => main.once('closed', resolve));
    app.once('will-quit', event => {
      try {
        assert.match(readFileSync(exportPath, 'utf8'), new RegExp(`,SP,12345,54321,${pid}`));
        console.log('PASS 主窗等待已确认的保存，再关闭并拒绝新查询');
      } catch (error) {
        event.preventDefault();
        console.error(error);
        app.exit(1);
      }
    });
    main.close();
    assert.equal((await rpc(main, 'app.activity', {})).mode, 'shuttingDown');
    await assert.rejects(rpc(main, 'static.generate', { query: request }), /正在退出/);
    assert.equal(await fs.readFile(exportPath, 'utf8'), 'prior export');
    blockedRename.release.resolve();
    // Electron may destroy the calling renderer before the resolved IPC is delivered.
    void saving.catch(() => {});
    await closed;
  } finally {
    blockedRename.release.resolve();
    fs.rename = originalRename;
  }
}).then(() => {
  clearTimeout(timeout);
  app.quit();
}, error => {
  console.error(error);
  clearTimeout(timeout);
  app.exit(1);
});
