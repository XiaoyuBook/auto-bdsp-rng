const { app, BrowserWindow, clipboard, dialog, ipcMain, Notification, screen, shell, safeStorage, nativeImage } = require('electron');
const path = require('node:path');
const { mkdir, writeFile } = require('node:fs/promises');
const { uptime } = require('node:os');
const { setTimeout: wait } = require('node:timers/promises');
const { encodeBgrPng } = require('./frames.cjs');
const { pathToFileURL } = require('node:url');
const { RuntimeClient, runtimeExecutable } = require('./runtime-client.cjs');
const { createSession } = require('./session.cjs');
const { createStaticJobs } = require('./static-jobs.cjs');
const { calculateIvs, listIvSpecies } = require('./iv-calculator.cjs');
const { createDevices } = require('./devices.cjs');
const { createScripts } = require('./scripts-service.cjs');
const { createSeedConfig } = require('./seed-config.cjs');
const { createCapture } = require('./capture-service.cjs');
const { createOcr } = require('./ocr-service.cjs');
const { createHuntConfig, projectBlink } = require('./src/hunt-config.cjs');
const { createHuntService } = require('./src/hunt-service.cjs');
const { createTidService } = require('./src/tid-service.cjs');
const { startWorker } = require('./src/automation-worker.cjs');
const { createAutomationController } = require('./src/automation-controller.cjs');
const { createRecordsLogs } = require('./src/records-logs-service.cjs');
const { createGamepadNotify } = require('./src/gamepad-notify-service.cjs');
const { jsonState } = require('./src/task-state.cjs');
const { createDelaySamples } = require('./src/delay-samples.cjs');
const { createPreferences } = require('./src/prefs-service.cjs');
const { createUpdater } = require('./src/updater-service.cjs');

const index = path.join(__dirname, '..', 'frontend', 'dist', 'index.html');
const dev = !app.isPackaged && process.argv.includes('--dev');
const rendererUrl = dev ? 'http://127.0.0.1:5173/' : pathToFileURL(index).href;
const session = createSession(app.getVersion());
const executable = runtimeExecutable({ packaged: app.isPackaged, resourcesPath: process.resourcesPath });
const testMode = !app.isPackaged && process.argv.includes('--test-devices');
const createClient = (role = 'rng', options = {}) => new RuntimeClient({ ...options, executable, role, testMode });
const ivClient = createClient();
const automationState = userData => path.join(userData, 'automation');
let staticPresets;
const getStaticPresets = () => staticPresets ??= jsonState(automationState(app.getPath('userData')), 'static-presets.json');
const jobs = createStaticJobs({
  createClient,
  emit: session.publish,
  writeClipboard: text => clipboard.writeText(text),
  loadPresets: () => getStaticPresets().read(),
  persistPresets: value => getStaticPresets().write(value),
  showSaveDialog: (parent, options) => dialog.showSaveDialog(parent, options),
});
const windows = new Map();
let devices;
let scripts;
let seedConfig;
let capture;
let ocr;
let hunt;
let tid;
let records;
let gamepad;
let prefs;
let updater;
let activeRun;
let manualStart;
let automationProbe;
let primary;
let preview;
let probe;
let shuttingDown = false;

function trustedRenderer(url) {
  try {
    const parsed = new URL(url);
    parsed.search = '';
    parsed.hash = '';
    return parsed.href === rendererUrl;
  } catch {
    return false;
  }
}

function requireWindow(event, mainOnly = false) {
  const owner = windows.get(event.sender.id);
  if (!owner || owner.webContents !== event.sender || event.senderFrame !== event.sender.mainFrame ||
      !trustedRenderer(event.senderFrame.url) || (mainOnly && owner !== primary)) {
    throw new Error('此窗口无权访问桌面服务。');
  }
  return owner;
}

function createWindow(isPreview = false) {
  const window = new BrowserWindow({
    width: isPreview ? 800 : 1440,
    height: isPreview ? 480 : 920,
    minWidth: isPreview ? 320 : 720,
    minHeight: isPreview ? 200 : 480,
    alwaysOnTop: isPreview,
    backgroundColor: '#191a1a',
    webPreferences: {
      preload: path.join(__dirname, 'preload.cjs'),
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
    },
  });
  const contents = window.webContents;
  const id = contents.id;
  windows.set(id, window);
  const detach = session.attach(message => {
    if (!contents.isDestroyed() && trustedRenderer(contents.getURL())) contents.send('backend:event', message);
  });
  contents.setWindowOpenHandler(() => ({ action: 'deny' }));
  contents.on('will-navigate', (event, url) => { if (!trustedRenderer(url)) event.preventDefault(); });
  contents.on('will-redirect', (event, url) => { if (!trustedRenderer(url)) event.preventDefault(); });
  window.on('closed', () => {
    detach();
    windows.delete(id);
    if (primary === window) primary = undefined;
    if (preview === window) preview = undefined;
  });
  prefs?.attachWindow(window, { isPreview, displays: () => screen.getAllDisplays() });
  if (!isPreview) contents.once('did-finish-load', () => {
    if (trustedRenderer(contents.getURL())) void updater.startup(window);
  });
  const hash = isPreview ? '#/preview' : '';
  void window.loadURL(rendererUrl + hash).catch(error => {
    if (window.isDestroyed()) return;
    dialog.showErrorBox('前端加载失败', error.message);
    window.close();
  });
  return window;
}

async function createServices() {
  const userData = app.getPath('userData');
  const stateDirectory = automationState(userData);
  const existingRoot = path.join(__dirname, '..');
  const logDirectory = path.join(userData, 'logs');
  const logState = jsonState(stateDirectory, 'logs.json');
  records = createRecordsLogs({ queryLogs: session.queryLogs, logDirectory,
    showSaveDialog: (parent, options) => dialog.showSaveDialog(parent, options),
    writeClipboard: text => clipboard.writeText(text), openFolder: folder => shell.openPath(folder),
    loadSettings: logState.read, saveSettings: logState.write,
    onLogError: text => session.publish({ type: 'log', entry: { source: 'app', level: 'warn', text } }),
  });
  const emit = event => {
    records.onEvent(event);
    session.publish(event);
    gamepad?.onEvent(event);
  };
  const log = ({ source, level, message, runId, round }) => emit({
    type: 'log', entry: { source, level, text: String(message), runId, round },
  });
  prefs = createPreferences({ storage: jsonState(stateDirectory, 'desktop-preferences.json'), emit,
    onError: error => log({ source: 'app', level: 'warn', message: error.message }) });
  await prefs.load();
  let manualStarting = false;
  updater = createUpdater({ app, userData, shell, dialog, emit,
    log: (level, message) => log({ source: 'app', level, message }),
    canInstallNow: () => !activeRun && !manualStarting && !scripts?.isBusy() && !capture?.isBusy() && !ocr?.isBusy() });
  function acquireRun(id, kind) {
    if (activeRun || shuttingDown || manualStarting || scripts?.isBusy?.() || capture?.isBusy?.() || ocr?.isBusy?.()) {
      throw new Error('已有任务、脚本或手动捕获正在运行，请停止后重试。');
    }
    activeRun = { id, kind };
    return () => { if (activeRun?.id === id) activeRun = undefined; };
  }
  manualStart = async action => {
    if (activeRun || manualStarting || capture?.isBusy?.() || ocr?.isBusy?.()) throw new Error('已有任务正在运行。');
    manualStarting = true;
    try { return await action(); }
    finally { manualStarting = false; }
  };
  const deviceLost = (role, reason) => {
    if (role === 'video') seedConfig?.onFrame(null);
    gamepad?.onDeviceLost(role);
    return Promise.allSettled([
      Promise.resolve().then(() => scripts?.onDeviceLost(role, reason)),
      Promise.resolve().then(() => capture?.onDeviceLost(role, reason)),
      Promise.resolve().then(() => hunt?.onDeviceLost(role, reason)),
      Promise.resolve().then(() => tid?.onDeviceLost(role, reason)),
    ]);
  };
  devices = createDevices({
    createClient, emit, onDisconnect: deviceLost,
    videoPreference: prefs.getVideo(), onVideoPreference: prefs.saveVideo,
    onFrame: frame => seedConfig?.onFrame(frame),
    onManualInput: input => scripts?.onManualInput(input),
  });
  session.publish({ type: 'devices', devices: devices.getState() });
  const getVideo = () => devices.getVideo();
  const { controller, frames } = devices;
  seedConfig = createSeedConfig({
    frames, emit, userData, createClient,
    existingRoot: app.isPackaged ? process.resourcesPath : existingRoot,
  });
  scripts = createScripts({ executable, controller, getVideo, emit, log, userData, createClient,
    existingRoot: path.join(existingRoot, 'script'),
    legacyRoot: app.isPackaged ? path.dirname(app.getPath('exe')) : undefined,
  });
  const isControllerReady = () => devices.getState().easycon.status === 'connected';
  async function tapButton(key, durationMs, signal) {
    const io = createAutomationController({ controller, signal });
    try {
      if (key === 'L' && durationMs === 50) return await io.request('keepalive', {}, signal);
      if (key === 'RIGHT' && durationMs === 100) return await io.request('controller_action', { action: 'ocr_page' }, signal);
      throw new Error('手动识别控制动作无效。');
    } finally { await io.close(); }
  }
  capture = createCapture({ createClient, config: seedConfig, getVideo, emit, log, tapButton, isControllerReady,
    isBusy: () => Boolean(activeRun || scripts?.isBusy() || ocr?.isBusy()) });
  ocr = createOcr({ createClient, frames, userData, tapButton, isControllerReady,
    isBusy: () => Boolean(activeRun || manualStarting || scripts.isBusy() || capture.isBusy()) });
  gamepad = createGamepadNotify({ devices, userData, app, Notification, shell, safeStorage, nativeImage, frames, log,
    canUseManual: () => !activeRun && !manualStarting && !scripts.isExecuting?.() && !ocr.isBusy(),
    onStandby: () => scripts.request('scripts.record', { action: 'stop' }),
    isAppFocused: () => Boolean(BrowserWindow.getFocusedWindow()) });

  const huntState = jsonState(stateDirectory, 'hunt.json');
  const tidState = jsonState(stateDirectory, 'tid.json');
  const delaySamples = createDelaySamples(stateDirectory);
  async function estimateDelay(profile, signal) {
    const result = await startWorker({ command: 'delay-estimate', profile }, {
      executable, startupTimeoutMs: 5_000,
      signal: AbortSignal.any([AbortSignal.timeout(8_000), ...(signal ? [signal] : [])]),
    }).done;
    if (result.status !== 'completed' || !Number.isSafeInteger(result.result?.value)) {
      throw new Error(result.message || '无法估算下轮 Delay。');
    }
    return result.result.value;
  }
  const configAdapter = createHuntConfig({ seedConfig, getVideo, getDevices: devices.getState, scripts, ocr,
    isCaptureBusy: capture.isBusy, loadDelay: delaySamples.loadDelay, estimateDelay });
  async function preserveHuntFrame(run) {
    const image = await encodeBgrPng(frames.get({ sourceId: run.videoId }));
    const directory = path.join(userData, 'records', 'frames');
    await mkdir(directory, { recursive: true });
    const filename = path.join(directory, `${run.id}-${run.events.round}.png`);
    await writeFile(filename, image, { flag: 'wx' });
    return filename;
  }
  hunt = createHuntService({ executable, controller, scripts, configAdapter, emit, acquireRun, getVideo, createClient,
    setCandidates: records.setCandidates, setActiveConfig: seedConfig.setActive, preserveFrame: preserveHuntFrame,
    loadConfig: huntState.read, saveConfig: huntState.write, ...delaySamples });

  async function captureTaskSeed(configId, { signal, onProgress, runId, round }) {
    const video = getVideo();
    if (!video?.sharedMemory) throw new Error('请先连接视频源。');
    const blink = projectBlink(seedConfig.get(configId), video, { start: 'munchlax' });
    const input = { command: 'capture-tid', blink, video: { sharedMemory: video.sharedMemory }, parameters: {} };
    const io = createAutomationController({ controller, signal, isCurrent: () => activeRun?.id === runId });
    seedConfig.setActive(configId);
    try {
      const worker = startWorker(input, { executable, signal, event: message => {
        if (message.event === 'capture') onProgress(message.captured, message.target);
        else if (message.event === 'keepalive' && !signal.aborted && !io.busy) {
          void io.request('keepalive', {}, signal).catch(error => {
            if (!signal.aborted) log({ source: 'tid', level: 'warn', message: error.message, runId, round });
          });
        }
      } });
      const outcome = await worker.done;
      signal.throwIfAborted();
      if (outcome.status !== 'completed' || !outcome.result?.seed?.pair || getVideo()?.sourceId !== video.sourceId) {
        throw new Error(outcome.message || 'TID/SID 测种未返回有效结果。');
      }
      const [seed0, seed1] = outcome.result.seed.pair;
      // The native automation clock and Windows Node uptime use GetTickCount64.
      const measuredAt = outcome.result.measured_at * 1000;
      if (!Number.isFinite(measuredAt) || measuredAt > uptime() * 1000 + 2) {
        throw new Error('TID/SID 测种计时起点无效。');
      }
      return { seed0, seed1, adv: outcome.result.current_advances, measuredAt };
    } finally {
      try { await io.close(); }
      finally { seedConfig.setActive(null); }
    }
  }

  async function recoverTidZoom({ signal, runId, round }) {
    const { sourceId } = getVideo() ?? {};
    if (!sourceId) throw new Error('请先连接视频源。');
    const recognizer = createClient('ocr', { startupTimeout: 30_000 });
    const io = createAutomationController({ controller, signal, isCurrent: () => activeRun?.id === runId });
    const cancel = () => recognizer.terminate();
    signal.addEventListener('abort', cancel, { once: true });
    let frameId;
    async function seesZoom() {
      signal.throwIfAborted();
      let frame = frames.get({ sourceId });
      for (let i = 0; frame.frameId === frameId && i < 10; i++) {
        await wait(35, undefined, { signal });
        frame = frames.get({ sourceId });
      }
      if (frame.frameId === frameId) throw new Error('无法取得用于缩放检测的新画面。');
      frameId = frame.frameId;
      const png = await encodeBgrPng(frame);
      signal.throwIfAborted();
      const result = await recognizer.call('ocr.inspect', { imageBase64: png.toString('base64'), operation: 'text' }, 60_000);
      signal.throwIfAborted();
      if (getVideo()?.sourceId !== sourceId) throw new Error('原视频源已断开或切换。');
      return /缩放|縮放|锁定|鎖定|重新调整|重新調整/.test(String(result.text ?? '').replace(/\s/g, ''));
    }
    try {
      if (!await seesZoom()) return;
      await wait(100, undefined, { signal });
      if (!await seesZoom()) return;
      await io.request('controller_action', { action: 'exit_zoom' }, signal);
      if (await seesZoom()) throw new Error('双 HOME 后仍检测到缩放模式。');
      await wait(100, undefined, { signal });
      if (await seesZoom()) throw new Error('双 HOME 后仍检测到缩放模式。');
      log({ source: 'tid', level: 'info', message: '检测到缩放模式，已执行双 HOME 恢复。', runId, round });
    } finally {
      signal.removeEventListener('abort', cancel);
      await Promise.allSettled([io.close(), recognizer.close()]);
    }
  }

  tid = createTidService({
    showSaveDialog: (parent, options) => dialog.showSaveDialog(parent, options),
    writeClipboard: text => clipboard.writeText(text), emit, acquireRun, captureSeed: captureTaskSeed, recoverZoom: recoverTidZoom,
    clock: { now: () => uptime() * 1000, wallNow: Date.now, sleep: (ms, signal) => wait(Math.ceil(ms), undefined, { signal }) },
    checkVideo: () => devices.getState().video.status === 'connected',
    checkEasyCon: () => devices.getState().easycon.status === 'connected',
    getSeedConfig: seedConfig.get,
    getScript: async file => {
      const script = await scripts.request('scripts.read', { path: file });
      await scripts.validateTaskScript(file, { text: script.text });
      return script;
    },
    runScript: (file, options) => scripts.runTaskScript(file, { ...options,
      onLog: message => log({ source: 'tid', level: 'info', message, runId: options.runId, round: options.round }) }),
    loadConfig: tidState.read, persistConfig: tidState.write });
}

function probeRuntime() {
  if (probe) return probe;
  probe = ivClient.start().then(() => {
    session.setRuntimeError();
    return true;
  }, error => {
    session.setRuntimeError(error);
    return false;
  }).finally(() => { probe = undefined; });
  return probe;
}

async function ensureRuntime() {
  if (!await probeRuntime()) {
    throw new Error(session.snapshot().events[0].runtimeError || '设备运行时不可用。');
  }
}

async function ensureAutomationRuntime() {
  automationProbe ??= startWorker({ command: 'bdsp-automation-version' }, {
    executable, startupTimeoutMs: 5_000, signal: AbortSignal.timeout(8_000),
  }).done
    .finally(() => { automationProbe = undefined; });
  const result = await automationProbe;
  if (result.status !== 'completed' || result.result?.reverseGuard !== 1 || result.result?.pagedSearch !== 1) {
    throw new Error('运行时不支持当前自动流程所需的反查保护与分页搜索。请按桌面版说明重新构建运行时。');
  }
}

ipcMain.handle('backend:snapshot', event => {
  requireWindow(event);
  return session.snapshot();
});

ipcMain.handle('backend:open-preview', event => {
  requireWindow(event, true);
  if (preview && !preview.isDestroyed()) {
    preview.show();
    preview.focus();
  } else {
    preview = createWindow(true);
  }
});

ipcMain.handle('backend:request', async (event, command, payload) => {
  const parent = requireWindow(event, command !== 'prefs.get' && command !== 'prefs.save');
  if (shuttingDown) throw new Error('桌面应用正在关闭。');
  if (!payload || typeof payload !== 'object' || Array.isArray(payload)) throw new Error('请求参数无效。');
  switch (command) {
    case 'app.checkUpdate':
    case 'app.getUpdateSettings':
    case 'app.saveUpdateSettings':
    case 'app.getUpdateStatus':
    case 'app.stageUpdate':
    case 'app.installUpdate':
    case 'app.openRelease': return updater.request(command, payload, parent);
    case 'static.generate':
      await ensureRuntime();
      return jobs.generate(payload);
    case 'static.cancel':
      return jobs.cancel(payload);
    case 'static.page':
      return jobs.page(payload);
    case 'static.export':
      return jobs.export(payload, parent);
    case 'static.copy': return jobs.copy(payload);
    case 'static.presets': return jobs.getPresets();
    case 'static.savePreset': return jobs.savePreset(payload);
    case 'static.deletePreset': return jobs.deletePreset(payload);
    case 'iv.species': return listIvSpecies();
    case 'iv.calc': return calculateIvs(null, payload);
    case 'hunt.start':
      await ensureAutomationRuntime();
      return hunt.request(command, payload);
    case 'tid.start':
      await ensureAutomationRuntime();
      return tid.request(command, payload);
    case 'task.stop':
      if (hunt.ownsRun(payload.runId)) await hunt.stop(payload.runId);
      else if (tid.ownsRun(payload.runId)) await tid.stop(payload.runId);
      return;
    case 'records.clear': {
      const result = await records.request(command, payload, parent);
      tid.clearRows(payload.runId);
      return result;
    }
    case 'scripts.run':
    case 'capture.start':
    case 'capture.correct':
      return manualStart(() => (command === 'scripts.run' ? scripts : capture).request(command, payload));
    case 'scripts.record':
      if (payload.action === 'stop') return scripts.request(command, payload);
      return manualStart(() => scripts.request(command, payload));
    default: {
      const domain = typeof command === 'string' ? command.split('.')[0] : '';
      const services = { devices, controller: gamepad, scripts, config: seedConfig, capture, ocr,
        hunt, tid, prefs, records, logs: records, notify: gamepad, app: gamepad };
      if (!Object.hasOwn(services, domain) || !services[domain]) {
        throw new Error('当前桌面版本尚未提供此功能。');
      }
      return services[domain].request(command, payload, parent);
    }
  }
});

app.whenReady().then(async () => {
  await createServices();
  if (!await updater.beforeStartup()) return;
  primary = createWindow();
  void probeRuntime();
}).catch(error => {
  dialog.showErrorBox('桌面服务初始化失败', error.message);
  app.quit();
});

app.on('window-all-closed', () => app.quit());
app.on('before-quit', event => {
  if (shuttingDown) return;
  event.preventDefault();
  shuttingDown = true;
  void Promise.allSettled([hunt?.close(), tid?.close(), gamepad?.close()]).then(() => Promise.allSettled([
    jobs.close(), ivClient.close(), scripts?.close(), capture?.close(), ocr?.close(), seedConfig?.close(),
  ])).then(() => Promise.allSettled([devices?.close(), records?.flush(), prefs?.close()]))
    .catch(error => console.error(error)).finally(() => app.quit());
});
