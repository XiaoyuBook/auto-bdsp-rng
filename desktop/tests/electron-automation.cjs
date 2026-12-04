const assert = require('node:assert/strict');
const { readFile } = require('node:fs/promises');
const { ordinaryCheckpointScript, editedVisionScript } = require('./script-host-video-cpp.cjs');

async function testAutomation({ main, ready, rpc, js, subscribe, waitFor, BrowserWindow, exportPath }) {
  const call = (command, payload = {}) => rpc(main, command, payload);
  const evaluate = code => js(main, code);
  const select = selector => `document.querySelector(${JSON.stringify(selector)})`;
  const show = (selector, label) => waitFor(() => evaluate(`Boolean(${select(selector)})`), label);
  const click = async (selector, label) => {
    await waitFor(() => evaluate(`Boolean(${select(selector)} && !${select(selector)}.disabled)`), label);
    await evaluate(`${select(selector)}.click()`);
  };
  const events = (type, test = 'true') => `window.testEvents.filter(e => e.type === ${JSON.stringify(type)} && (${test}))`;
  const event = (type, test, label) => waitFor(() => evaluate(`${events(type, test)}.at(-1)`), label);
  const belongs = runId => `e.runId === ${JSON.stringify(runId)}`;
  const stopsRun = runId => `e.report.runId === ${JSON.stringify(runId)}`;
  const requiredMissing = items => items.filter(item => item.required && item.status === 'missing');
  const waitCapture = (runId, mode, total, count = 1) => {
    const filter = `${belongs(runId)} && e.round === 1 && e.mode === '${mode}' && e.total === ${total}`;
    return waitFor(() => evaluate(`${events('capture.progress', filter)}.length >= ${count}`), `${mode} 原生捕获进度 ${total}`);
  };
  const awaitStop = async (runId, code) => {
    const { report } = await event('run.stopped', stopsRun(runId), '任务停止确认');
    assert.equal(report.code, code, report.detail);
    assert.equal(report.round, 1);
    assert.equal(report.inputsStopped, true);
    const eventOrder = await evaluate(`window.testEvents.filter(e => (e.type === 'run.stopping' && ${belongs(runId)}) || (e.type === 'run.stopped' && ${stopsRun(runId)})).map(e => e.type)`);
    assert.deepEqual(eventOrder, ['run.stopping', 'run.stopped']);
    return report;
  };

  const hunt = {
    ...await call('hunt.getConfig'), start: 'capture', starterAuto: false, loop: { kind: 'once' },
    target: { species: 493, groups: [{ shiny: 'any' }] }, seedConfigId: 'electron-hunt.json',
    scripts: { advance: 'bdsp过帧.txt', shiny: '阿尔宙斯.txt' },
  };
  const tid = {
    ...await call('tid.getConfig'), start: 'capture', loop: { kind: 'once' },
    targets: [123], seedConfigId: 'electron-tid.json', scripts: { seed: null, naming: '取名.txt' },
  };
  const devices = await call('devices.list', { api: 'mf' });
  assert.equal(devices.video.status, 'disconnected');
  const blocked = requiredMissing(await call('hunt.preflight', { config: hunt }));
  assert.ok(blocked.some(item => item.id === 'video' && item.detail));
  const camera = devices.cameras.find(name => name.includes('模拟'));
  assert.ok(camera);
  await call('devices.connectEasyCon', { port: 'mock' });
  const script = 'electron-ordinary-vision.ecs';
  const scriptLogs = () => call('logs.query', { sources: ['script'], level: 'info' });
  const previousLogs = new Set((await scriptLogs()).map(entry => entry.id));
  const idleBefore = await evaluate(`${events('script.state', "e.state.status === 'idle'")}.length`);
  await call('scripts.run', { path: script, text: ordinaryCheckpointScript });
  await event('script.state', `e.state.file === '${script}' && e.state.status === 'running' && e.state.line === 3 && e.state.waitLeftMs > 0`, '普通脚本进入 WAIT');
  await call('scripts.pause');
  const { state: paused } = await event('script.state', `e.state.file === '${script}' && e.state.status === 'paused'`, '普通脚本已暂停');
  assert.equal(paused.line, 3);
  assert.ok(paused.waitLeftMs > 0 && paused.waitLeftMs <= 1000);
  assert.deepEqual(await call('scripts.resume', { text: editedVisionScript(false, false, ordinaryCheckpointScript) }), { ok: true });
  await waitFor(() => evaluate(`${events('script.state', "e.state.status === 'idle'")}.length > ${idleBefore}`), '普通脚本跳过视觉分支后结束');
  assert.deepEqual((await scriptLogs()).filter(entry => !previousLogs.has(entry.id)).map(entry => entry.text), ['before', 'new']);
  assert.equal((await call('devices.list', { api: 'mf' })).video.status, 'disconnected');
  console.log('PASS 普通按键脚本通过 Electron IPC 暂停、追加未执行的视觉分支并正常继续');
  await call('devices.connectVideo', { device: camera, api: 'mf' });
  const { frame } = await event('frame', 'true', '模拟源原始画面');
  const identity = { frameId: frame.frameId, sourceId: frame.sourceId };
  await call('devices.pinFrame', identity);
  const rect = { x: 12, y: Math.floor(frame.sourceHeight * 0.75) - 24, w: 138, h: 28 };
  const roi = { x: 1, y: rect.y - 7, w: 180, h: 60 };
  const configs = await call('config.listSeed');
  for (const [kind, id] of [['normal', hunt.seedConfigId], ['tid', tid.seedConfigId]]) {
    const base = configs.find(config => config.kind === kind);
    assert.ok(base, `缺少 ${kind} Seed 配置`);
    const { draftId } = await call('config.captureTemplate', { configId: base.id, rect, ...identity });
    await call('config.saveSeed', {
      config: { ...base, id, roi, threshold: 0.7 }, mode: 'create',
      copyTemplateFrom: base.id, templateDraftId: draftId,
    });
  }
  await call('ocr.setRegion', { id: 'shinyDialog', rect: roi, ...identity });
  await call('hunt.saveConfig', { config: hunt });
  await call('tid.saveConfig', { config: tid });
  assert.deepEqual(requiredMissing(await call('hunt.preflight', { config: hunt })), []);
  assert.deepEqual(requiredMissing(await call('tid.preflight', { config: tid })), []);

  await call('controller.setKeyboard', { enabled: true });
  await event('controller.keyboard', 'e.state.enabled', '启动前后台键盘启用');
  await click('[data-nav="hunt"]', '定点页面');
  await click('[data-testid="start"]', '定点启动按钮');
  const { runId } = await event('run.started', `e.kind === 'hunt'`, '定点启动');
  await waitCapture(runId, 'seed', 40);
  assert.equal((await call('controller.getKeyboard')).enabled, false);
  const button = text => `[...document.querySelectorAll('button')].find(node => node.textContent.trim() === ${JSON.stringify(text)})`;
  await waitFor(() => evaluate(`Boolean(${button('调整 delay 策略（下轮生效）')})`), '运行页 Delay 按钮');
  await evaluate(`${button('调整 delay 策略（下轮生效）')}.click()`);
  await show('#hunt-base-delay', '运行页 Delay 输入框');
  await evaluate(`(() => {
    const field = document.querySelector('#hunt-base-delay');
    Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, 'value').set.call(field, '72');
    field.dispatchEvent(new Event('input', { bubbles: true }));
  })()`);
  await evaluate(`document.querySelector('#hunt-base-delay').dispatchEvent(new KeyboardEvent('keydown', { key: 'Enter', bubbles: true }))`);
  await evaluate(`${button('保存')}.click()`);
  await waitFor(async () => (await call('hunt.getConfig')).delay.base === 72, '从真实运行页保存 Delay');
  const [activeRound] = await call('records.rounds', { runId });
  assert.equal(activeRound.frozen.delay, 100);
  assert.match(await evaluate(`document.querySelector('[data-testid="frozen"]').textContent`), /本轮使用100\s*帧/);
  console.log('PASS 运行页热改保存 72 且第一轮仍冻结 100');
  try {
    await assert.rejects(call('tid.start', { config: tid }), /已有任务|正在运行|运行中/);
    await assert.rejects(call('capture.start', { configId: hunt.seedConfigId, mode: 'seed' }), /已有任务|正在运行|运行中/);
  } catch (error) {
    console.error(await evaluate(`JSON.stringify(window.testEvents.filter(e => ['phase', 'run.stopping', 'run.stopped'].includes(e.type)))`));
    console.error(await call('records.stopReport', { runId, round: 1 }));
    throw error;
  }

  await evaluate(`window.desktop.openPreview()`);
  const preview = await waitFor(() => BrowserWindow.getAllWindows().find(window => window !== main), '独立预览窗口');
  await waitFor(() => js(preview, `Boolean(window.desktop && location.hash === '#/preview')`), '预览桥接');
  await subscribe(preview);
  await waitFor(() => js(preview, `${events('round.started', `e.summary.runId === ${JSON.stringify(runId)} && e.summary.round === 1`)}.length > 0`), '预览接回定点第 1 轮');
  preview.close();

  const loaded = new Promise(resolve => main.webContents.once('did-finish-load', resolve));
  main.reload();
  await loaded;
  await ready(main);
  await subscribe(main);
  await event('run.started', belongs(runId), '重载后同一运行');
  await event('phase', `${belongs(runId)} && e.round === 1 && e.phase === 'capture'`, '重载后捕获阶段');
  await waitCapture(runId, 'seed', 40);
  await click('[data-testid="beacon"]', '重载后回到任务');
  await show('[data-testid="hunt-run"]', '定点运行页');
  try {
    await click('[data-testid="stop"]', '定点停止按钮');
  } catch (error) {
    console.error(await evaluate(`JSON.stringify({
      body: document.querySelector('[data-testid="hunt-run"]')?.innerText,
      events: window.testEvents.filter(e => ['phase', 'run.stopping', 'run.stopped'].includes(e.type)),
    })`));
    throw error;
  }
  await awaitStop(runId, 'user');
  await show('[data-testid="stop-report"]', '定点停止报告');
  assert.equal((await call('records.stopReport', { runId, round: 1 })).code, 'user');
  console.log('PASS 定点 40 次捕获启动、任务互斥、独立预览、重载恢复及停止确认');

  await click('[data-nav="records"]', '轮次记录页面');
  await click('[data-testid="round-list"] button', '打开本次定点轮次');
  await waitFor(() => evaluate(`${select('[data-testid="record-round"]')}?.textContent.includes(${JSON.stringify(runId)})`), '本轮记录标题');
  await show('[data-testid="record-report"]', '本轮停止证据');
  await waitFor(() => evaluate(`Boolean(${button('导出整轮')} && !${button('导出整轮')}.disabled)`), '导出整轮按钮');
  await evaluate(`${button('导出整轮')}.click()`);
  const csv = await waitFor(async () => {
    try { return await readFile(exportPath, 'utf8'); }
    catch (error) { if (error.code !== 'ENOENT') throw error; }
  }, '整轮 CSV 文件');
  const [headers, record] = csv.trimEnd().split(/\r?\n/);
  assert.match(headers, /stopCode,stopDetail,inputsStopped/);
  assert.ok(record.includes(runId));
  assert.match(record, /,user,/);
  console.log('PASS 轮次列表可查到指定运行，并导出本轮 CSV 和停止证据');

  await call('controller.setKeyboard', { enabled: true });
  await click('[data-nav="tid"]', 'TID 页面');
  await click('[data-testid="tid-start"]', 'TID 启动按钮');
  const { runId: tidRunId } = await event('run.started', `e.kind === 'tid'`, 'TID 启动');
  // TID emits its own initial progress. The second event proves that the native worker also started.
  await waitCapture(tidRunId, 'tid', 64, 2);
  assert.equal((await call('controller.getKeyboard')).enabled, false);
  await click('[data-testid="stop"]', 'TID 停止按钮');
  await awaitStop(tidRunId, 'user');
  await show('[data-testid="stop-report"]', 'TID 停止报告');
  assert.equal(await evaluate(`${events('naming.result', `e.result.runId === ${JSON.stringify(tidRunId)}`)}.length`), 0);
  const { tableId } = await call('tid.table.generate', { seed0: '1', seed1: '2', range: 4 });
  const manualRows = { tableId, offset: 0, limit: 5 };
  const manualPage = await call('tid.rows', manualRows);
  assert.equal(manualPage.total, 5);
  assert.deepEqual(await call('records.clear', { runId: tidRunId }), { cleared: 1 });
  await event('records.cleared', `${belongs(tidRunId)} && e.throughRound === 1`, '清空已结束 TID 轮次');
  assert.deepEqual(await call('records.rounds', { runId: tidRunId }), []);
  assert.deepEqual(await call('tid.rows', manualRows), manualPage);
  console.log('PASS TID 原生 64 次捕获启动并可停止，清空已结束 TID 轮次时保留手动 ID 表');

  const { runId: interruptedId } = await call('tid.start', { config: tid });
  await waitCapture(interruptedId, 'tid', 64, 2);
  await call('devices.disconnectVideo');
  await awaitStop(interruptedId, 'deviceLost');
  await event('device.status', `e.devices.video.status === 'disconnected'`, '视频断开');
  assert.equal((await call('records.stopReport', { runId: interruptedId, round: 1 })).code, 'deviceLost');
  assert.ok(requiredMissing(await call('tid.preflight', { config: tid })).some(item => item.id === 'video'));
  await call('devices.connectVideo', { device: camera, api: 'mf' });
  const reconnected = await event('frame', `e.frame.sourceId !== ${JSON.stringify(identity.sourceId)}`, '重连视频的新画面');
  assert.notEqual(reconnected.frame.sourceId, identity.sourceId);
  assert.deepEqual(requiredMissing(await call('tid.preflight', { config: tid })), []);
  const { runId: retryId } = await call('tid.start', { config: tid });
  await waitCapture(retryId, 'tid', 64, 2);
  await call('task.stop', { runId: retryId });
  await awaitStop(retryId, 'user');
  assert.equal(await evaluate(`${events('naming.result', `e.result.runId === ${JSON.stringify(interruptedId)} || e.result.runId === ${JSON.stringify(retryId)}`)}.length`), 0);
  await call('devices.disconnectEasyCon');
  console.log('PASS 自动 TID 断开时停止，重连后可开启新任务，旧轮未补发取名');

  await call('devices.reconnectEasyCon');
  const { runId: closingHunt } = await call('hunt.start', { config: hunt });
  await waitCapture(closingHunt, 'seed', 40);
  assert.deepEqual(await call('records.clear', { runId: closingHunt }), { cleared: 1 });
  await event('records.cleared', `${belongs(closingHunt)} && e.throughRound === 1`, '清空活动轮次历史');
  assert.deepEqual(await call('records.rounds', { runId: closingHunt }), []);
  assert.deepEqual(await call('records.snapshots', { runId: closingHunt }), []);
  assert.deepEqual(await call('records.copy', { runId: closingHunt }), { rows: 0 });
  await evaluate('window.desktop.openPreview()');
  const closingPreview = await waitFor(() => BrowserWindow.getAllWindows().find(window => window !== main), '定点关闭测试预览');
  await waitFor(() => js(closingPreview, `Boolean(window.desktop && location.hash === '#/preview')`), '预览加载完成');
  await subscribe(closingPreview);
  await waitFor(() => js(closingPreview, `${events('records.cleared', `${belongs(closingHunt)} && e.throughRound === 1`)}.length > 0`), '新预览重放清空状态');
  await waitFor(() => js(closingPreview, `${events('capture.progress', belongs(closingHunt))}.length > 0`), '新预览保留活动捕获状态');
  const received = [];
  const send = main.webContents.send.bind(main.webContents);
  main.webContents.send = (channel, value) => {
    if (channel === 'backend:event' && ['run.stopped', 'device.status'].includes(value.event.type)) received.push(value.event);
    return send(channel, value);
  };
  const windowsClosed = Promise.all([main, closingPreview].map(window => new Promise(resolve => window.once('closed', resolve))));
  main.close();
  await windowsClosed;
  const stopped = received.find(item => item.type === 'run.stopped' && item.report.runId === closingHunt);
  assert.equal(stopped?.report.inputsStopped, true);
  assert.ok(stopped.report.controllerNeutral?.status);
  assert.ok(received.some(item => item.type === 'device.status' && item.devices.video.status === 'disconnected' &&
    item.devices.easycon.status === 'disconnected'));
  console.log('PASS 自动定点捕获时关闭主窗，任务、视频、手柄和独立预览完成收尾');
}

module.exports = { testAutomation };
