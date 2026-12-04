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

  await resetEvents(main);
  await js(main, `document.querySelector('[data-testid="chip-easycon"]').click()`);
  await waitFor(() => js(main, `Boolean([...document.querySelectorAll('button')].find(button => button.textContent.includes('打开虚拟手柄')))`), '伊机控菜单');
  await js(main, `[...document.querySelectorAll('button')].find(button => button.textContent.includes('打开虚拟手柄')).click()`);
  const closePad = `document.querySelector('[aria-label="关闭虚拟手柄"]')`;
  await waitFor(() => js(main, `Boolean(${closePad})`), '虚拟手柄浮窗');
  await rpc(main, 'controller.setKeyboard', { enabled: true });
  await rpc(main, 'scripts.record', { action: 'start' });
  await rpc(main, 'controller.key', { key: 'B', pressed: true });
  await js(main, `${closePad}.click()`);
  await waitFor(() => js(main, `!${closePad}`), '统一关闭隐藏浮窗');
  await waitEvent(main, `e.type === 'controller.gamepadClosed'`, '统一关闭事件');
  await waitEvent(main, `e.type === 'script.recorded' && e.lines.includes('B UP')`, '关闭手柄释放录制按键');
  await waitEvent(main, `e.type === 'script.state' && e.state.recording === 'off'`, '关闭手柄结束录制');
  assert.equal((await rpc(main, 'controller.getKeyboard', {})).enabled, false);
  console.log('PASS 浮窗关闭经真实 IPC 停用键盘、释放按键并结束录制');

  const camera = original.cameras.find(label => label.includes('模拟'));
  await rpc(main, 'devices.connectVideo', { device: camera, api: 'mf' });
  const { frame } = await waitVideo(main);
  const { frameId, sourceId, sourceWidth, sourceHeight } = frame;
  const identity = { frameId, sourceId };
  assert.ok(sourceId && sourceWidth >= 150 && sourceHeight >= 150);
  assert.match(frame.url, /^data:image\/png;base64,/);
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

  await js(main, 'window.desktop.openPreview()');
  const preview = await waitFor(() => BrowserWindow.getAllWindows().find(window => window !== main), '独立预览');
  await waitFor(() => js(preview, `Boolean(window.desktop && location.hash === '#/preview')`), '预览桥接');
  await subscribe(preview);
  assert.equal((await waitVideo(preview)).frame.sourceId, sourceId);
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
