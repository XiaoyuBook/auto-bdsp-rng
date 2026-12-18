// Run against a local Vite server: node frontend/scripts/verify-records-logs.mjs http://127.0.0.1:5173
import assert from 'node:assert/strict';
import { chromium } from 'playwright-core';

const base = process.argv[2] ?? 'http://127.0.0.1:5173/';
const edge = process.env.EDGE ?? 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe';
const browser = await chromium.launch({ executablePath: edge });

try {
  const page = await browser.newPage({ viewport: { width: 854, height: 480 } });
  const pageErrors = [];
  page.setDefaultTimeout(12_000);
  page.on('pageerror', (error) => {
    pageErrors.push(error.message);
    console.error(error.message);
  });
  await page.addInitScript(() => {
    let copiedText = '';
    Object.defineProperty(navigator, 'clipboard', { value: {
      async writeText(text) { copiedText = text; },
      async readText() { return copiedText; },
    } });
    const ts = Date.now();
    const round = (runId, round, offset) => ({ runId, round, startedAt: ts + offset, kind: 'hunt', outcome: 'shiny',
      seed0: '1234567887654321', seed1: '8765432112345678', frozen: { species: 387, delay: 74 },
      candidateCount: round === 1 ? 205 : 1, researchCount: 0, warnings: [] });
    const snapshotId = 'test-run:3:1';
    const rounds = [round('test-run', 1, 2), round('test-run', 2, 1),
      { ...round('test-run', 3, 0), snapshotId, candidateCount: 101 }];
    const row = (adv, extra = {}) => ({ id: `1:${adv}`, adv, pid: (adv + 0x10000).toString(16).padStart(8, '0').toUpperCase(), ec: '683312A1',
      shiny: 'none', species: 387, nature: '固执', characteristic: '有一点点爱慕虚荣', ivs: [31, 10, 31, 14, 30, 20], ability: 0,
      gender: 'female', height: 64, weight: 64, matchedGroups: [0, 2], ...extra });
    const candidates = Array.from({ length: 205 }, (_, index) => index === 4 || index === 204
      ? row(index, { tags: ['matched'], syncSource: index === 204 ? 'sync' : 'no_sync' }) : row(index));
    const only = [row(18, { id: '2:18', tags: ['matched', 'unique'], shiny: 'star' })];
    // SPEC-19：前 100 行里有同 Adv 的锁定行。生产反查独占一行且只有 unique 标签。
    const hit = row(20, { id: '3:reverse:0:20', rowId: 'reverse:0:20', snapshotId, source: 'reverse', tags: ['unique'] });
    const observed = Array.from({ length: 100 }, (_, i) => row(i, { id: `3:${i}`, rowId: `3:${i}`, snapshotId,
      source: 'normal', tags: i === 20 ? ['locked'] : [] })).concat(hit);
    const logs = Array.from({ length: 10_000 }, (_, index) => ({ id: index + 1, ts: ts + index,
      source: index % 2 === 0 ? 'hunt' : 'ocr', level: index % 3 === 0 ? 'warn' : 'info',
      runId: 'test-run', round: index % 5 === 0 ? 1 : 2,
      text: index === 0 || index === 30 || index === 2 ? `fixture keyword ${index + 1}` : `fixture line ${index + 1}` }));
    const app = { calls: [], listeners: new Set(), settings: { autoSave: false, logDirectory: 'D:\\test\\logs' } };
    const filterLogs = ({ runId, round, sources, level, minLevel, q, afterId, limit }) => logs.filter((entry) => (
      (!runId || runId === entry.runId) && (!round || round === entry.round) && (!sources || sources.includes(entry.source)) &&
      (!level || level === entry.level) && (!minLevel || ['warn', 'error'].includes(entry.level)) &&
      (!q || entry.text.toLowerCase().includes(q.toLowerCase())) && (!afterId || entry.id > afterId)
    )).slice(-limit);
    window.recordsLogsFixture = {
      calls: app.calls,
      pushLog() {
        const entry = { id: 10001, ts: Date.now(), source: 'hunt', level: 'warn', runId: 'test-run', round: 1, text: 'after clear' };
        logs.shift();
        logs.push(entry);
        for (const listener of app.listeners) listener({ type: 'log', entry });
      },
    };
    window.__TAURI_INTERNALS__ = {
      async invoke(route, args) {
        if (route === 'host_snapshot') return { sessionEpoch: 'fixture', watermarks: {}, cursors: {},
          events: [{ type: 'hello', sample: false, version: 'fixture' }] };
        const { command, payload } = args;

        app.calls.push({ command, payload });
        switch (command) {
          case 'prefs.get': return { monitorCollapsed: true, zoomFactor: 1 };
          case 'saves.get': return { active: '1', saves: [{ id: '1', name: '存档 1', version: 'BD', tid: 12345, sid: 54321 }] };
          case 'scripts.list':
          case 'static.presets': return [];
          case 'records.rounds': return rounds;
          case 'records.snapshots': return payload.round === 3
            ? [{ snapshotId, rawCount: 100, reachableCount: 100, kind: 'initial', lockedRowId: '3:20', lockedAdv: 20 }] : [];
          case 'records.reverseEvidence': return payload.snapshotId === snapshotId
            ? [{ snapshotId, evidenceId: `${snapshotId}:reverse`, matchKind: 'unique', rows: [hit] }] : [];
          case 'records.timeline': return [];
          case 'records.stopReport': return { runId: payload.runId, round: payload.round, phase: 'reverse',
            code: payload.round === 2 ? 'reverseGuard' : 'completed', title: '停止证据', detail: '测试停机证据', evidence: [],
            framePath: payload.round === 2 ? 'D:\\test\\evidence.png' : undefined, inputsStopped: true,
            candidateRefs: payload.round === 3 ? [{ snapshotId, rowId: hit.rowId }] : undefined,
            candidateIds: payload.round === 3 ? [hit.id] : payload.round === 2 ? ['2:18'] : ['1:4', '1:204'], suggestions: [] };
          case 'records.candidates': {
            const rows = payload.round === 3 ? observed : payload.round === 1 ? candidates : only;
            if (payload.candidateId || payload.rowId) {
              const foundIndex = rows.findIndex((item) => payload.rowId ? item.rowId === payload.rowId : item.id === payload.candidateId);
              return { foundIndex: foundIndex === -1 ? undefined : foundIndex, total: rows.length, rows: foundIndex === -1 ? [] : [rows[foundIndex]] };
            }
            const q = (payload.q ?? '').toUpperCase();
            const found = rows.filter(({ adv, pid, nature }) => String(adv).startsWith(q) || pid.startsWith(q) || nature.includes(q));
            return { rows: found.slice(payload.offset, payload.offset + payload.limit), total: found.length };
          }
          case 'records.copy':
          case 'records.export': return { rows: payload.candidateId || payload.rowId ? 1 : payload.round ? 205 : 307 };
          case 'records.clear': return { cleared: 0 };
          case 'logs.query': return filterLogs(payload);
          case 'logs.export': return { path: 'D:\\test\\export.log', rows: filterLogs(payload).length };
          case 'logs.settings': return app.settings;
          case 'logs.saveSettings': return app.settings = { ...app.settings, autoSave: payload.autoSave };
          case 'logs.openFolder': return { path: app.settings.logDirectory };
          default: return {};
        }
      },
    };
    window.__TAURI__ = { event: {
      async listen(_name, handler) {
        const listener = payload => handler({ payload });
        app.listeners.add(listener);
        return () => app.listeners.delete(listener);
      },
    } };
  });
  const lastPayload = (command) => page.evaluate((name) => {
    const payload = window.recordsLogsFixture.calls.findLast(({ command }) => command === name)?.payload;
    return payload && Object.fromEntries(Object.entries(payload).filter(([, value]) => value !== undefined));
  }, command);
  const transferScope = async (command) => {
    const { operationId, ...scope } = await lastPayload(command);
    assert.match(operationId, /^[0-9a-f-]{36}$/i);
    return scope;
  };
  const button = (name) => page.getByRole('button', { name, exact: true });
  const candidate = (id) => page.getByTestId('record-cands').locator(`[data-cid="${id}"]`);

  await page.goto(base);
  await page.locator('[data-nav=records]').click();
  await candidate('1:4').waitFor();
  assert.match(await candidate('1:4').innerText(), /反查匹配/);
  assert.doesNotMatch(await candidate('1:4').innerText(), /唯一/);
  assert.match(await page.getByTestId('record-report').innerText(), /已停止后续输入\s+停机帧\s+无保存记录/);
  await page.getByRole('textbox', { name: '搜索本轮全部候选' }).fill('000100cc');
  await candidate('1:204').waitFor();
  assert.match(await candidate('1:204').innerText(), /反查匹配/);
  assert.match(await candidate('1:204').innerText(), /1、3\s+同步/);
  assert.equal(await page.getByTestId('record-cands').locator('tbody tr').count(), 1);
  await candidate('1:204').getByRole('radio').check();
  await button('复制所选').click();
  assert.deepEqual(await transferScope('records.copy'), { runId: 'test-run', round: 1, candidateId: '1:204' });
  await button('导出整轮').click();
  assert.deepEqual(await transferScope('records.export'), { runId: 'test-run', round: 1, scope: 'round' });
  await button('复制会话').click();
  assert.deepEqual(await transferScope('records.copy'), { scope: 'session' });
  await button('定位候选 1:204').click();
  await candidate('1:204').waitFor();
  await page.getByText('3 / 3', { exact: true }).waitFor();
  assert.equal(await candidate('1:204').getByRole('radio').isChecked(), true);

  // SPEC-19：证据按钮与停机报告先定位反查页，不能把所选操作交给同 Adv 的普通候选。
  await page.getByTestId('round-list').getByRole('button', { name: /#3/ }).click();
  const evidence = button('Adv 20 · PID 00010014');
  const hit = candidate('reverse:0:20');
  const scope = { runId: 'test-run', round: 3, snapshotId: 'test-run:3:1', scope: 'snapshot' };
  for (const entry of [evidence, button('定位反查候选 1')]) {
    await candidate('3:20').getByRole('radio').check();
    await button('复制所选').click();
    assert.deepEqual(await transferScope('records.copy'), { ...scope, rowId: '3:20' });
    await entry.click();
    await page.getByText('2 / 2', { exact: true }).waitFor();
    assert.match(await hit.innerText(), /反查唯一匹配/);
    assert.equal(await hit.getByRole('radio').isChecked(), true);
    assert.equal(await evidence.getAttribute('aria-pressed'), 'true');
    await hit.click();
    await button('导出所选').click();
    assert.deepEqual(await transferScope('records.export'), { ...scope, rowId: 'reverse:0:20' });
    await button('定位锁定目标 · Adv 20').click();
    await candidate('3:20').waitFor();
    assert.equal(await candidate('3:20').getByRole('radio').isChecked(), true);
    assert.equal(await evidence.getAttribute('aria-pressed'), 'false');
  }
  await page.getByTestId('round-list').getByRole('button', { name: /#2/ }).click();
  await candidate('2:18').waitFor();
  assert.match(await candidate('2:18').innerText(), /反查唯一匹配/);
  assert.match(await page.getByTestId('record-report').innerText(), /已保存 D:\\test\\evidence\.png/);

  await page.getByTestId('record-log').click();
  const list = page.getByTestId('log-modal-list');
  const dialog = page.getByRole('dialog');
  await dialog.getByRole('textbox', { name: '日志运行 ID' }).waitFor();
  assert.equal(await dialog.getByRole('textbox', { name: '日志运行 ID' }).inputValue(), 'test-run');
  assert.equal(await dialog.getByRole('textbox', { name: '日志轮次' }).inputValue(), '2');
  await button('重置筛选').click();
  await dialog.getByText(/10\s?000 条日志/).waitFor();
  await button('最早').click();
  await list.getByText('fixture keyword 1', { exact: true }).waitFor();
  assert.equal(await list.locator('.log-li').count(), 200);

  await dialog.getByRole('combobox', { name: '日志来源' }).selectOption('hunt');
  await dialog.getByRole('combobox', { name: '日志级别' }).selectOption('warn');
  await dialog.getByRole('textbox', { name: '日志关键词' }).fill('keyword');
  await dialog.getByRole('textbox', { name: '日志运行 ID' }).fill('test-run');
  await dialog.getByRole('textbox', { name: '日志轮次' }).fill('1');
  await dialog.getByText('2 条日志', { exact: true }).waitFor();
  assert.match(await list.innerText(), /fixture keyword 1/);
  assert.match(await list.innerText(), /fixture keyword 31/);
  await button('复制筛选结果').click();
  await page.getByText('已复制 2 条日志', { exact: true }).waitFor();
  const copied = await page.evaluate(() => navigator.clipboard.readText());
  assert.match(copied, /\[WARN\] \[hunt\] \[test-run #1\] fixture keyword 1/);
  assert.equal(copied.split(/\r?\n/).length, 2);
  await button('导出筛选结果').click();
  assert.deepEqual(await transferScope('logs.export'), { runId: 'test-run', round: 1, sources: ['hunt'], q: 'keyword', level: 'warn', limit: 10000 });
  await dialog.getByRole('checkbox', { name: '自动保存（保留最近 8 段，每段 32 MiB）' }).check();
  assert.deepEqual(await lastPayload('logs.saveSettings'), { autoSave: true });
  await button('打开日志目录').click();
  assert.deepEqual(await lastPayload('logs.openFolder'), {});

  await button('清空视图').click();
  await list.getByText('没有符合条件的新日志').waitFor();
  await button('重置筛选').click();
  await page.waitForFunction(() => {
    const payload = window.recordsLogsFixture.calls.findLast(({ command }) => command === 'logs.query')?.payload;
    return payload?.afterId === 10000 && !payload.runId;
  });
  assert.deepEqual(await lastPayload('logs.query'), { afterId: 10000, limit: 10000 });
  await button('恢复显示').click();
  await dialog.getByText(/10\s?000 条日志/).waitFor();
  await button('清空视图').click();
  await list.getByText('没有符合条件的新日志').waitFor();
  await page.evaluate(() => window.recordsLogsFixture.pushLog());
  await list.getByText('after clear', { exact: true }).waitFor();
  assert.deepEqual(await lastPayload('logs.query'), { limit: 10000, afterId: 10000 });
  assert.deepEqual(pageErrors, []);
  console.log('PASS candidate search/selection across 205 rows, transfer scopes, reverse tags, stop evidence and 10,000-log filters, export, settings, clear and live recovery');
} finally {
  await browser.close();
}
