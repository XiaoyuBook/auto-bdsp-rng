const assert = require('node:assert/strict');
const { checkpointScript, editedVisionScript } = require('./script-host-video-cpp.cjs');

async function testDevices({ main, ready, rpc, js, subscribe, waitFor, BrowserWindow }) {
  const latest = (window, filter) => js(window, `window.testEvents.findLast(e => ${filter})`);
  const waitEvent = (window, filter, label) => waitFor(() => latest(window, filter), label);
  const resetEvents = window => js(window, 'window.testEvents.length = 0');
  const waitScript = status => waitEvent(main,
    `e.type === 'script.state' && e.state.status === ${JSON.stringify(status)}`, `脚本状态 ${status}`);
  const waitVideo = window => waitEvent(window, `e.type === 'frame'`, '源画面');
  const waitOverlay = (window, preview) => waitEvent(window,
    `e.type === 'overlay' && e.overlay.matchPreview === ${preview}`, '匹配叠加层');
  const expire = /过期|切换|最新帧|重新框选/;
  const original = await rpc(main, 'devices.list', { api: 'mf' });
  assert.ok(original.cameras.some(label => label.includes('模拟')));
  assert.equal(original.video.status, 'disconnected');
  await rpc(main, 'devices.connectEasyCon', { port: 'mock' });
  const mock = await waitEvent(main, `e.type === 'device.status' && e.devices.easycon.status === 'connected'`, '模拟伊机控');
  assert.equal(mock.devices.video.status, 'disconnected');

  const initialKeyboard = await rpc(main, 'controller.getKeyboard', {});
  assert.deepEqual(initialKeyboard, { enabled: false, available: true });
  await rpc(main, 'controller.setKeyboard', { enabled: true });
  await waitEvent(main, `e.type === 'controller.keyboard' && e.state.enabled`, '后台键盘开关事件');
  const script = 'electron-fixture.txt';
  const text = 'A 35\nWAIT 800\nPRINT("old-tail")\n';
  await rpc(main, 'scripts.save', { path: script, text });
  assert.equal((await rpc(main, 'scripts.read', { path: script })).text.replace(/\r\n/g, '\n'), text);
  await rpc(main, 'scripts.run', { path: script, text });
  await waitEvent(main, `e.type === 'script.state' && e.state.status === 'running' && e.state.line === 2`, '无视频脚本进入 WAIT');
  await waitEvent(main, `e.type === 'controller.keyboard' && !e.state.enabled`, '手动脚本接管停用后台键盘');
  assert.equal((await rpc(main, 'controller.getKeyboard', {})).enabled, false);
  await rpc(main, 'scripts.pause', {});
  assert.equal((await waitScript('paused')).state.line, 2);
  const badEdit = await rpc(main, 'scripts.resume', { text: 'NOT VALID!\n' });
  assert.equal(badEdit.ok, false);
  assert.equal((await latest(main, `e.type === 'script.state'`)).state.status, 'paused');
  const edited = text.replace('old-tail', 'new-tail');
  assert.deepEqual(await rpc(main, 'scripts.resume', { text: edited }), { ok: true });
  await waitScript('idle');
  const scriptLogs = await rpc(main, 'logs.query', { sources: ['script'] });
  assert.ok(scriptLogs.some(entry => entry.text === 'new-tail'));
  assert.ok(!scriptLogs.some(entry => entry.text === 'old-tail'));
  await resetEvents(main);
  const holding = 'A DOWN\nWAIT 60000\n';
  await rpc(main, 'scripts.run', { path: script, text: holding });
  await waitEvent(main, `e.type === 'script.state' && e.state.line === 2`, '持键脚本进入 WAIT');
  await rpc(main, 'scripts.stop', {});
  await waitScript('idle');
  await rpc(main, 'scripts.record', { action: 'start' });
  await rpc(main, 'controller.key', { key: 'B', pressed: true });
  await rpc(main, 'controller.release', {});
  await rpc(main, 'scripts.record', { action: 'stop' });
  await waitEvent(main, `e.type === 'script.recorded' && e.lines.includes('B UP')`, '录制释放按键');
  console.log('PASS 无视频纯按键脚本、暂停时拒绝无效改动、继续执行新尾部、停止后可操作与录制');

  for (const taken of [false, true]) {
    await resetEvents(main);
    await rpc(main, 'scripts.run', { path: 'electron-vision.ecs', text: checkpointScript });
    await waitEvent(main, `e.type === 'script.state' && e.state.status === 'running' && e.state.line === 4`, '原生视觉夹具进入 WAIT');
    await rpc(main, 'scripts.pause', {});
    assert.equal((await waitScript('paused')).state.line, 4);
    assert.deepEqual(await rpc(main, 'scripts.resume', { text: editedVisionScript(taken) }), { ok: true });
    const { state } = await waitScript(taken ? 'error' : 'idle');
    if (taken) {
      assert.equal(state.error.line, 6);
      assert.match(state.error.message, /连接视频源/);
    }
  }
  console.log('PASS 无视频时可热编辑视觉语句，跳过分支正常完成，进入分支在原生语句位置报错');

  const gamepad = gamepadDriver({ main, rpc, js, waitFor, waitEvent, resetEvents });
  await gamepad.open();
  await gamepad.assertA(1);
  await resetEvents(main);
  await rpc(main, 'scripts.run', { path: script, text: 'B 35\nWAIT 60000\n' });
  await waitEvent(main, `e.type === 'script.state' && e.state.status === 'running' && e.state.line === 2`, '持有控制器的脚本进入 WAIT');
  await gamepad.waitKeyboard(false, '任务正在控制');
  await gamepad.assertA(0);
  await rpc(main, 'scripts.stop', {});
  await waitScript('idle');
  await gamepad.waitKeyboard(false);
  await gamepad.assertA(0);
  await gamepad.key('Escape');
  await gamepad.waitKeyboard(true);
  await gamepad.assertA(1);
  await gamepad.key('Escape');
  await gamepad.waitKeyboard(false);
  await gamepad.assertA(0);
  await gamepad.key('Escape');
  await gamepad.waitKeyboard(true);
  console.log('PASS 菜单打开无需 Esc，A DOWN=1；脚本接管中及停止后=0；Esc 单次恢复=1、切换待机=0');

  for (const [entry, close] of gamepad.closeRoutes) {
    await gamepad.assertClose(entry, close);
    await gamepad.open();
  }

  const camera = original.cameras.find(label => label.includes('模拟'));
  await rpc(main, 'devices.connectVideo', { device: camera, api: 'mf' });
  const { frame } = await waitVideo(main);
  const { frameId, sourceId, sourceWidth, sourceHeight } = frame;
  const identity = { frameId, sourceId };
  assert.ok(sourceId && sourceWidth >= 150 && sourceHeight >= 150);
  assert.match(frame.url, /^data:image\/png;base64,/);
  const streamReadyMain = await waitFor(() => js(main, `(() => {
    const img = document.querySelector('img.stage-stream');
    return img && img.naturalWidth > 0 && img.naturalHeight > 0 && img.style.opacity === '1' ? { src: img.src, w: img.naturalWidth, h: img.naturalHeight } : null;
  })()`), '主窗口原生 MJPEG 实时流');
  assert.match(streamReadyMain.src, /^bdsp-preview:\/\/live\//);
  console.log(`PASS 主窗口原生 MJPEG 预览流就绪 (${streamReadyMain.w}x${streamReadyMain.h})`);
  await rpc(main, 'devices.pinFrame', identity);
  const configs = await rpc(main, 'config.listSeed', {});
  const base = configs.find(item => item.kind === 'normal');
  const starter = configs.find(item => item.kind === 'starter');
  assert.ok(base && starter);
  const rect = { x: 12, y: Math.floor(sourceHeight * 0.75) - 24, w: 138, h: 28 };
  const roi = { x: 1, y: rect.y - 7, w: 180, h: 60 };
  const draft = await rpc(main, 'config.captureTemplate', { configId: base.id, rect, ...identity });
  assert.deepEqual({ frameId: draft.frameId, sourceId: draft.sourceId, rect: draft.rect }, { ...identity, rect });
  const png = Buffer.from(draft.url.split(',')[1], 'base64');
  assert.deepEqual([png.readUInt32BE(16), png.readUInt32BE(20)], [rect.w, rect.h]);
  await assert.rejects(rpc(main, 'config.captureTemplate', { configId: base.id, rect: { ...rect, x: 1.2 }, ...identity }), /整数|区域|矩形/);
  await rpc(main, 'config.previewRoi', { configId: base.id, roi, threshold: 0.7, templateDraftId: draft.draftId });
  const overlay = await waitOverlay(main, true);
  assert.deepEqual(overlay.overlay.matchRoi, roi);
  assert.equal(overlay.overlay.threshold, 0.7);
  assert.deepEqual((await rpc(main, 'config.listSeed', {})).find(item => item.id === base.id), base);

  const preview = await testGamepadBlur({ main, BrowserWindow, js, waitFor, gamepad });
  await gamepad.assertClose(...gamepad.closeRoutes[0]);
  await waitFor(() => js(preview, `Boolean(window.desktop && location.hash === '#/preview')`), '预览桥接');
  await subscribe(preview);
  assert.equal((await waitVideo(preview)).frame.sourceId, sourceId);
  const streamReadyPreview = await waitFor(() => js(preview, `(() => {
    const img = document.querySelector('img.stage-stream');
    return img && img.naturalWidth > 0 && img.naturalHeight > 0 && img.style.opacity === '1' ? { src: img.src, w: img.naturalWidth, h: img.naturalHeight } : null;
  })()`), '独立预览原生 MJPEG 实时流');
  assert.match(streamReadyPreview.src, /^bdsp-preview:\/\/live\//);
  console.log(`PASS 独立预览窗口原生 MJPEG 预览流就绪 (${streamReadyPreview.w}x${streamReadyPreview.h})`);
  assert.deepEqual((await waitOverlay(preview, true)).overlay.matchRoi, roi);
  await assert.rejects(rpc(preview, 'devices.disconnectVideo', {}), /无权访问/);
  await assert.rejects(rpc(preview, 'prefs.get', {}), /无权访问/);
  await assert.rejects(rpc(preview, 'prefs.save', { previewShowRegions: false }), /无权访问/);
  await assert.rejects(rpc(preview, 'controller.setKeyboard', { enabled: true }), /无权访问/);
  await assert.rejects(rpc(preview, 'preview.prefs.set', { zoomFactor: 0.75 }), /preview preference/);
  assert.deepEqual(await rpc(preview, 'preview.prefs.get', {}), { alwaysOnTop: true, showOverlay: true });
  assert.equal(preview.isAlwaysOnTop(), true);
  assert.deepEqual(await rpc(preview, 'preview.prefs.set', { alwaysOnTop: false }), { alwaysOnTop: false, showOverlay: true });
  assert.equal(preview.isAlwaysOnTop(), false);
  assert.deepEqual(await rpc(preview, 'preview.prefs.set', { showOverlay: false }), { alwaysOnTop: false, showOverlay: false });
  assert.equal((await rpc(main, 'prefs.get', {})).previewShowRegions, false);
  await assert.rejects(rpc(preview, 'task.stop', { runId: 'anything' }), /无权访问/);
  await assert.rejects(rpc(preview, 'records.export', {}), /无权访问/);
  for (const window of [preview, main]) {
    const loaded = new Promise(resolve => window.webContents.once('did-finish-load', resolve));
    window.reload();
    await loaded;
    await subscribe(window);
    assert.equal((await waitVideo(window)).frame.sourceId, sourceId);
  }
  await ready(main);
  assert.deepEqual(await rpc(preview, 'preview.prefs.get', {}), { alwaysOnTop: false, showOverlay: false });
  assert.equal(preview.isAlwaysOnTop(), false);
  await rpc(preview, 'preview.prefs.set', { alwaysOnTop: true, showOverlay: true });
  console.log('PASS 主窗和独立预览共享视频及草稿叠加层，两个窗口刷新后复用会话');

  await rpc(main, 'config.previewRoi', { clear: true });
  await waitOverlay(preview, false);
  assert.deepEqual((await rpc(main, 'config.listSeed', {})).find(item => item.id === base.id), base);
  await assert.rejects(rpc(main, 'config.saveSeed', {
    config: { ...base, id: 'electron-draft.json', roi }, mode: 'create', copyTemplateFrom: base.id, templateDraftId: draft.draftId,
  }), /草稿|过期/);
  const fresh = await rpc(main, 'config.captureTemplate', { configId: base.id, rect, ...identity });
  const saved = await rpc(main, 'config.saveSeed', {
    config: { ...base, id: 'electron-saved.json', roi, threshold: 0.7 },
    mode: 'create', copyTemplateFrom: base.id, templateDraftId: fresh.draftId,
  });
  assert.equal(saved.templateUrl, fresh.url);
  assert.deepEqual(saved.roi, roi);
  const locked = await rpc(main, 'config.saveSeed', { config: { ...starter, roi, threshold: 0.7, npc: 99, onePkNpc: !starter.onePkNpc }, mode: 'update' });
  assert.deepEqual(locked.locked, ['template', 'npc', 'advanced', 'onePkNpc']);
  assert.ok(locked.lockedReason);
  assert.equal(locked.npc, starter.npc);
  assert.equal(locked.onePkNpc, starter.onePkNpc);
  assert.deepEqual(locked.roi, roi);
  await assert.rejects(rpc(main, 'config.captureTemplate', { configId: starter.id, rect, ...identity }), /御三家|锁定/);
  console.log('PASS 源像素截取、草稿取消与保存隔离、御三家配置字段锁定');

  await assert.rejects(rpc(main, 'ocr.test', { id: 'displayTid', ...identity }), /框选|区域/);
  const ocrRect = { x: 18, y: Math.floor(sourceHeight * 0.75) - 35, w: 400, h: 45 };
  await rpc(main, 'ocr.setRegion', { id: 'displayTid', rect: ocrRect, ...identity });
  assert.deepEqual((await rpc(main, 'ocr.regions', {})).find(region => region.id === 'displayTid').rect, ocrRect);
  const result = await rpc(main, 'ocr.test', { id: 'displayTid', ...identity });
  assert.equal(result.ok, true);
  assert.match(result.text, /AUTO\s*POKE\s*RNG/i);
  console.log('PASS 原生 OCR 使用冻结原始帧的保存区域');

  await testOcrDrag({ main, preview, js, rpc, waitFor, sourceId, sourceWidth, sourceHeight });

  for (const [command, payload, mode, total] of [
    ['capture.start', { mode: 'seed' }, 'seed', 40],
    ['capture.correct', { seed0: '1234567887654321', seed1: '8765432112345678', maxAdv: 1000, npcMode: 'normal' }, 'correction', 7],
  ]) {
    await resetEvents(main);
    await rpc(main, command, { configId: saved.id, ...payload });
    const progress = await waitEvent(main, `e.type === 'capture.progress' && e.mode === '${mode}'`, '手动捕获进度');
    assert.equal(progress.total, total);
    await rpc(main, 'capture.stop', {});
    const stopped = await waitEvent(main, `e.type === 'capture.result'`, '手动捕获停止');
    assert.equal(stopped.ok, false);
    assert.match(stopped.message, /停止.*保留/);
  }
  console.log('PASS 原生手动测种与校正启动、进度和停止');

  await resetEvents(main);
  await resetEvents(preview);
  await rpc(main, 'devices.reconnectVideo', {});
  const filter = `e.type === 'frame' && e.frame.sourceId !== ${JSON.stringify(sourceId)}`;
  const [switchedMain, switchedPreview] = await Promise.all([
    waitEvent(main, filter, '主窗新视频源'), waitEvent(preview, filter, '预览新视频源'),
  ]);
  assert.equal(switchedMain.frame.sourceId, switchedPreview.frame.sourceId);
  await assert.rejects(rpc(main, 'config.captureTemplate', { configId: base.id, rect, ...identity }), expire);
  await assert.rejects(rpc(main, 'ocr.setRegion', { id: 'displayTid', rect, ...identity }), expire);
  await rpc(main, 'devices.disconnectVideo', {});
  await waitEvent(preview, `e.type === 'device.status' && e.devices.video.status === 'disconnected'`, '预览同步断开视频');
  await rpc(main, 'devices.disconnectEasyCon', {});
  await rpc(main, 'devices.reconnectEasyCon', {});
  await waitEvent(main, `e.type === 'device.status' && e.devices.easycon.status === 'connected'`, '伊机控重连');
  preview.close();
  console.log('PASS 主窗与预览同步切换源，旧帧失效，视频和伊机控均可重连');

  await resetEvents(main);
  await rpc(main, 'devices.connectVideo', { device: camera, api: 'mf' });
  await waitVideo(main);
  await rpc(main, 'capture.start', { configId: saved.id, mode: 'seed' });
  await waitEvent(main, `e.type === 'capture.progress'`, '打开预览前的手动捕获');
  await js(main, 'window.desktop.openPreview()');
  const firstPreview = await waitFor(() => BrowserWindow.getAllWindows().find(window => window !== main), '捕获期间独立预览');
  await waitFor(() => js(firstPreview, `Boolean(window.desktop && location.hash === '#/preview')`), '首个预览加载');
  const captureStopped = [];
  const originalSend = main.webContents.send.bind(main.webContents);
  main.webContents.send = (channel, value) => {
    if (channel === 'backend:event' && value.event.type === 'capture.result') captureStopped.push(value.event);
    return originalSend(channel, value);
  };
  const dismissed = new Promise(resolve => firstPreview.once('closed', resolve));
  firstPreview.close();
  await dismissed;
  assert.ok(!main.isDestroyed());
  assert.equal(captureStopped.length, 0);
  main.show();
  main.focus();
  await js(main, 'window.desktop.openPreview()');
  const secondPreview = await waitFor(() => BrowserWindow.getAllWindows().find(window => window !== main), '重新打开预览');
  await waitFor(() => js(secondPreview, `Boolean(window.desktop && location.hash === '#/preview')`), '第二个预览加载');
  const windowsClosed = Promise.all([main, secondPreview].map(window => new Promise(resolve => window.once('closed', resolve))));
  main.close();
  await windowsClosed;
  assert.equal(captureStopped.length, 1);
  assert.equal(captureStopped[0].ok, false);
  console.log('PASS 关闭独立预览时保留捕获，主窗退出时停止捕获并关闭独立预览');
}

const center = { x: 128, y: 128 };
const neutral = { type: 'controller.output', buttons: [], sticks: { LS: center, RS: center } };
const delay = ms => new Promise(resolve => setTimeout(resolve, ms));

function gamepadDriver({ main, rpc, js, waitFor, waitEvent, resetEvents }) {
  const evaluate = code => js(main, code);
  const call = (command, payload = {}) => rpc(main, command, payload);
  const pad = `document.querySelector('.vpad')`;
  const chip = `document.querySelector('[data-testid="chip-easycon"]')`;
  const send = (type, keyCode, modifiers = []) => main.webContents.sendInputEvent({ type, keyCode, modifiers });
  const key = async (keyCode, modifiers) => {
    send('keyDown', keyCode, modifiers);
    send('keyUp', keyCode, modifiers);
  };
  const focus = async () => {
    main.show();
    main.focus();
    await waitFor(() => evaluate('document.hasFocus()'), '主窗真实焦点');
  };
  const waitKeyboard = async (enabled, label = enabled ? '键盘控制中' : '键盘待机') => {
    await waitFor(() => evaluate(`${pad}?.textContent.includes(${JSON.stringify(label)})`), label);
    assert.equal((await call('controller.getKeyboard')).enabled, enabled);
  };
  const menu = async (action) => {
    const button = `[...document.querySelectorAll('button')].find(node => node.textContent.startsWith(${JSON.stringify(`${action}虚拟手柄`)}))`;
    await evaluate(`${chip}.click()`);
    await waitFor(() => evaluate(`Boolean(${button}?.matches(':enabled'))`), `${action}虚拟手柄菜单项`);
    await evaluate(`${button}.click()`);
  };
  const open = async () => {
    await focus();
    await menu('打开');
    await waitKeyboard(true);
  };
  const assertA = async count => {
    const outputs = `window.testEvents.filter(e => e.type === 'controller.output')`;
    const pos = await evaluate(`${outputs}.length`);
    send('keyDown', 'L');
    try {
      if (count) await waitFor(() => evaluate(`${outputs}.slice(${pos}).some(e => e.buttons.includes('A'))`), 'L 产生 A DOWN');
      else await delay(200);
    } finally {
      send('keyUp', 'L');
    }
    if (count) await waitFor(() => evaluate(`${outputs}.slice(${pos}).some((e, i, list) => !e.buttons.includes('A') && list[i - 1]?.buttons.includes('A'))`), 'L 松开产生 A UP');
    assert.equal(await evaluate(`${outputs}.slice(${pos}).filter((e, i, list) => e.buttons.includes('A') && !list[i - 1]?.buttons.includes('A')).length`), count);
  };
  const closeRoutes = [
    ['浮窗关闭按钮', () => evaluate(`document.querySelector('[aria-label="关闭虚拟手柄"]').click()`)],
    ['菜单关闭', () => menu('关闭')],
    ['Ctrl+Esc', () => key('Escape', ['control'])],
  ];
  const assertClose = async (entry, close) => {
    await focus();
    await resetEvents(main);
    await call('scripts.record', { action: 'start' });
    await call('controller.key', { key: 'B', pressed: true });
    await call('controller.stick', { side: 'LS', x: 209, y: 82 });
    await call('controller.stick', { side: 'RS', x: 51, y: 174 });
    await waitEvent(main, `e.type === 'controller.output' && e.buttons.includes('B') && e.sticks.LS.x === 209 && e.sticks.RS.x === 51`, '关闭前持有按钮与摇杆');
    await close();
    await waitFor(() => evaluate(`!${pad}`), '关闭隐藏浮窗');
    await waitEvent(main, `e.type === 'script.state' && e.state.recording === 'off'`, '关闭结束录制');
    await waitFor(() => evaluate(`JSON.stringify(window.testEvents.findLast(e => e.type === 'controller.output')) === ${JSON.stringify(JSON.stringify(neutral))}`), '关闭后按钮释放、双摇杆回中');
    assert.equal((await call('controller.getKeyboard')).enabled, false);
    await assertA(0);
    assert.equal(await evaluate(`window.testEvents.filter(e => e.type === 'controller.gamepadClosed').length`), 1);
    assert.equal(await evaluate(`window.testEvents.filter(e => e.type === 'script.state' && e.state.recording === 'off').length`), 1);
    assert.deepEqual(await evaluate(`window.testEvents.filter(e => e.type === 'script.recorded').flatMap(e => e.lines).filter(line => /^(B UP|LS RESET|RS RESET)$/.test(line))`), ['B UP', 'LS RESET', 'RS RESET']);
    console.log(`PASS ${entry}停用键盘、释放按钮、双摇杆回中、仅停录一次、A DOWN=0`);
  };
  return { open, waitKeyboard, key, assertA, focus, send, closeRoutes, assertClose };
}

async function testGamepadBlur({ main, BrowserWindow, js, waitFor, gamepad }) {
  const debuggerSession = main.webContents.debugger;
  const currentOutput = () => js(main, `window.testEvents.findLast(e => e.type === 'controller.output')`);
  const focusedPreview = () => BrowserWindow.getFocusedWindow() !== main && BrowserWindow.getFocusedWindow();
  let preview;
  debuggerSession.attach('1.3');
  try {
    for (const side of ['LS', 'RS']) {
      if (preview) preview.hide();
      await gamepad.focus();
      await js(main, `(() => {
        const trace = window.gamepadTrace = { blur: [], pointer: [], errors: [] };
        window.addEventListener('blur', e => trace.blur.push(e.isTrusted), { once: true });
        for (const type of ['pointerup', 'pointercancel', 'lostpointercapture']) {
          document.addEventListener(type, e => trace.pointer.push([e.type, e.isTrusted]), { once: true, capture: true });
        }
        window.addEventListener('error', e => trace.errors.push(e.message), { once: true });
        window.addEventListener('unhandledrejection', e => trace.errors.push(String(e.reason)), { once: true });
      })()`);
      gamepad.send('keyDown', 'K');
      const bounds = await js(main, `document.querySelector('[aria-label="${side} 摇杆"]').getBoundingClientRect().toJSON()`);
      const point = (x, y) => ({ x: bounds.left + bounds.width * x / 255, y: bounds.top + bounds.height * y / 255 });
      const target = point(209, 82);
      const mouse = (type, coords, buttons) => debuggerSession.sendCommand('Input.dispatchMouseEvent', { type, ...coords, button: 'left', buttons, clickCount: 1 });
      await mouse('mousePressed', point(128, 128), 1);
      try {
        await mouse('mouseMoved', target, 1);
        await waitFor(async () => {
          const report = await currentOutput();
          return report?.buttons.includes('B') && report.sticks[side].x === 209 && report.sticks[side].y === 82;
        }, `${side} 实际输出 (209, 82)`);
        const blur = new Promise(resolve => main.once('blur', resolve));
        await js(main, 'window.desktop.openPreview()');
        await blur;
        preview = await waitFor(focusedPreview, '独立预览获得焦点');
        assert.ok(BrowserWindow.getAllWindows().includes(preview));
        await waitFor(async () => (await js(main, 'window.gamepadTrace.blur.length')) === 1, '主窗收到 DOM blur');
        const trace = await js(main, 'window.gamepadTrace');
        assert.deepEqual(trace.errors, [], '失焦没有未捕获的渲染异常');
        assert.deepEqual(trace.blur, [true]);
        assert.deepEqual(trace.pointer, [], '还未发送鼠标释放，指针捕获也仍未丢失');
        assert.equal(await js(main, 'document.hasFocus()'), false);
        await waitFor(async () => JSON.stringify(await currentOutput()) === JSON.stringify(neutral), `${side} 切窗时释放 B 和双摇杆回中`, 450);
        assert.deepEqual(await js(main, 'window.gamepadTrace.errors'), []);
        console.log(`PASS ${side} (209, 82) 在鼠标仍按住时真实失焦，双摇杆 (128, 128)，B 释放，无渲染异常`);
      } finally {
        if (preview && side === 'LS') preview.hide();
        await gamepad.focus();
        await mouse('mouseReleased', target, 0);
        gamepad.send('keyUp', 'K');
      }
    }
    preview.show();
    return preview;
  } finally {
    debuggerSession.detach();
  }
}

async function testOcrDrag({ main, preview, js, rpc, waitFor, sourceId, sourceWidth, sourceHeight }) {
  const selector = '[aria-label="OCR 框选画面"]';
  // Give the main window real pointer focus on Windows displays where the
  // always-on-top preview covers it. Keep the preview session subscribed.
  preview.hide();
  main.show();
  main.focus();
  await js(main, `document.querySelector('[data-nav="ocr"]').click()`);
  async function stageBounds() {
    let diagnostic;
    try {
      return await waitFor(async () => {
        diagnostic = await js(main, `(() => {
          const stage = document.querySelector(${JSON.stringify(selector)});
          const canvas = stage?.querySelector('canvas');
          if (!canvas?.width || !canvas.height) return { heading: document.querySelector('h1')?.textContent };
          const image = canvas.getContext('2d');
          const colors = [0.25, 0.4, 0.5, 0.6, 0.75].map(fraction =>
            [...image.getImageData(Math.floor(canvas.width / 2), Math.floor(canvas.height * fraction), 1, 1).data.slice(0, 3)]);
          const { left, top, width, height } = stage.getBoundingClientRect();
          return { left, top, width, height, colors, bitmap: [canvas.width, canvas.height], visibility: document.visibilityState, waiting: !!stage.parentElement.querySelector('.no-video') };
        })()`);
        return diagnostic.colors?.some(color => Math.max(...color) >= 40) && diagnostic;
      }, 'OCR 画布实际显示视频');
    } catch (error) {
      throw new Error(`${error.message} (${JSON.stringify(diagnostic)})`, { cause: error });
    }
  }
  const natureRegion = async () => (await rpc(main, 'ocr.regions', {})).find(item => item.id === 'nature');
  const region = async () => (await natureRegion()).rect;
  const fit = bounds => {
    const viewWidth = Math.round(bounds.width);
    const viewHeight = Math.round(bounds.height);
    const scale = Math.min(viewWidth / sourceWidth, viewHeight / sourceHeight);
    return { scale, left: bounds.left + (viewWidth - sourceWidth * scale) / 2, top: bounds.top + (viewHeight - sourceHeight * scale) / 2 };
  };
  const initial = await stageBounds();
  const target = { x: 78, y: 52, w: 120, h: 75 };
  const view = fit(initial);
  const point = (x, y) => ({ x: Math.round(view.left + (x + 0.5) * view.scale), y: Math.round(view.top + (y + 0.5) * view.scale) });
  const start = point(target.x, target.y);
  const end = point(target.x + target.w - 1, target.y + target.h - 1);
  main.webContents.sendInputEvent({ type: 'mouseDown', button: 'left', clickCount: 1, ...start });
  main.webContents.sendInputEvent({ type: 'mouseMove', button: 'left', ...end });
  main.webContents.sendInputEvent({ type: 'mouseUp', button: 'left', clickCount: 1, ...end });
  const drawn = await waitFor(async () => {
    const saved = await natureRegion();
    return saved.rect.w > 0 && !saved.isDefault ? saved.rect : null;
  }, '真实拖动保存 OCR 区域');
  for (const field of ['x', 'y', 'w', 'h']) {
    assert.ok(Number.isInteger(drawn[field]));
    assert.ok(Math.abs(drawn[field] - target[field]) <= Math.ceil(2 / view.scale), `${field} ${drawn[field]} vs ${target[field]}`);
  }
  main.setSize(1120, 760);
  const resized = await waitFor(async () => { const bounds = await stageBounds(); return bounds.width < initial.width && bounds; }, '主窗缩小');
  assert.ok(fit(resized).scale < view.scale);
  assert.deepEqual(await region(), drawn);
  await js(main, `document.querySelector(${JSON.stringify(selector)}).focus()`);
  main.webContents.sendInputEvent({ type: 'keyDown', keyCode: 'Right' });
  main.webContents.sendInputEvent({ type: 'keyUp', keyCode: 'Right' });
  const nudged = await waitFor(async () => { const saved = await region(); return saved.x !== drawn.x && saved; }, '窗口缩放后源像素微调');
  assert.deepEqual(nudged, { ...drawn, x: drawn.x + 1 });
  const previewSource = await js(preview, `window.testEvents.findLast(e => e.type === 'frame').frame.sourceId`);
  assert.equal(previewSource, sourceId);
  console.log('PASS 真实窗口拖动保存整数源像素，缩小窗口后坐标不变且可微调 1px');
}

module.exports = { testDevices };
