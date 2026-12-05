const { app, BrowserWindow, clipboard, dialog, ipcMain, Menu, nativeTheme, Notification, protocol, screen, shell, safeStorage, nativeImage } = require('electron');
const path = require('node:path');
const { mkdir, writeFile } = require('node:fs/promises');
const { randomUUID } = require('node:crypto');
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
const { createPadWindow } = require('./src/pad-window.cjs');
const { jsonState } = require('./src/task-state.cjs');
const { createDelaySamples } = require('./src/delay-samples.cjs');
const { createPreferences } = require('./src/prefs-service.cjs');
const { createUpdater } = require('./src/updater-service.cjs');
const { createActivityCoordinator } = require('./src/activity-coordinator.cjs');
const { PREVIEW_SCHEME, PREVIEW_PRIVILEGES, createPreviewStream } = require('./preview-stream.cjs');

protocol.registerSchemesAsPrivileged([{ scheme: PREVIEW_SCHEME, privileges: PREVIEW_PRIVILEGES }]);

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
const activity = createActivityCoordinator({ onChange: publishActivity, getExternalBlockers });
const jobs = createStaticJobs({
  createClient,
  emit(event) { session.publish(event); publishActivity(); },
  writeClipboard: text => clipboard.writeText(text),
  loadPresets: () => getStaticPresets().read(),
  persistPresets: value => getStaticPresets().write(value),
  showSaveDialog: async (parent, options) => {
    publishActivity();
    const result = await dialog.showSaveDialog(parent, options);
    setImmediate(() => publishActivity());
    return activity.canAccept() ? result : { canceled: true };
  },
});
const windows = new Map();
let devices;
const previewStream = createPreviewStream({ getVideo: () => devices?.getVideo() ?? null });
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
let primary;
let preview;
let padWindow;
let probe;
let shutdownPromise;
let exitAllowed = false;
let rendererReady = Promise.withResolvers();
const rendererChecks = new WeakMap();
const PREVIEW_REQUESTS = new Set(['preview.prefs.get', 'preview.prefs.set', 'app.activity', 'capture.state']);
const PAD_REQUESTS = new Set(['controller.toggleKeyboard', 'controller.closeGamepad', 'controller.getKeyboard', 'pad.move', 'pad.resetPosition']);
const TRIAL_REQUESTS = new Set(['prefs.get', 'app.activity', 'app.rendererReady', 'app.getUpdateSettings',
  'app.getUpdateStatus', 'static.presets', 'capture.state', 'controller.getKeyboard', 'controller.getKeymap',
  'config.listSeed', 'hunt.getConfig', 'tid.getConfig', 'records.rounds', 'logs.settings', 'ocr.regions', 'iv.species']);

let lastActivityJson = '';
function publishActivity(snapshot = activity.getSnapshot()) {
  const serialized = JSON.stringify(snapshot);
  if (serialized === lastActivityJson) return;
  lastActivityJson = serialized;
  session.publish({ type: 'app.activity', activity: snapshot });
}

function getExternalBlockers() {
  const blockers = jobs.getBusyActivities();
  if (capture?.isBusy()) blockers.push({ id: 'capture-device', kind: 'capture', stage: 'running', label: '手动捕获', cancellable: true,
    cancel: () => capture.request('capture.stop', {}) });
  if (scripts?.isBusy() && !activeRun) blockers.push({ id: 'script-device', kind: 'script', stage: 'running', label: '手动脚本', cancellable: true,
    cancel: () => scripts.request('scripts.stop', {}) });
  return blockers;
}

function assertAdmission() {
  if (!activity.canAccept()) throw new Error('程序正在退出或安装更新，暂不接受新操作。');
}

async function waitAbortable(operation, signal) {
  signal?.throwIfAborted();
  if (!signal) return operation;
  let abort;
  const cancellation = new Promise((_, reject) => {
    abort = () => reject(signal.reason ?? new Error('操作已停止。'));
    signal.addEventListener('abort', abort, { once: true });
  });
  try { return await Promise.race([operation, cancellation]); }
  finally { signal.removeEventListener('abort', abort); }
}

function runActivity(kind, label, action, cancelAction) {
  const controller = new AbortController();
  const id = randomUUID();
  const release = activity.register({ id, kind, label, stage: 'preparing', cancellable: true,
    cancel: async () => { controller.abort(); await cancelAction?.(); } });
  return (async () => {
    try {
      controller.signal.throwIfAborted();
      return await action(controller.signal, () => activity.updateStage(id, 'running'));
    } finally { release(); }
  })();
}

function beginShutdown({ fromInstall = false } = {}) {
  if (shutdownPromise || exitAllowed) return shutdownPromise;
  const reservation = activity.acquireExclusive('shutdown', { fromInstall, drain: async () => {
    await Promise.allSettled([hunt?.shutdown(), tid?.shutdown()]);
    await Promise.allSettled([jobs.close(), ivClient.close(), scripts?.close(), capture?.close(), ocr?.close(), seedConfig?.close()]);
    await Promise.allSettled([gamepad?.close()]);
    previewStream.closeAll();
    await Promise.allSettled([devices?.close(), records?.close(), prefs?.close()]);
    if (devices) session.publish({ type: 'device.status', devices: devices.getState() });
  } });
  if (!reservation.ok) return;
  shutdownPromise = reservation.done.catch(error => {
    console.error(error);
  }).finally(() => {
    exitAllowed = true;
    padWindow?.close();
    if (preview && !preview.isDestroyed()) preview.close();
    app.quit();
  });
  return shutdownPromise;
}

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

const TITLEBAR_BG = '#0e1218';
const TITLEBAR_SYMBOL_ACTIVE = '#8c98a8';
const TITLEBAR_SYMBOL_INACTIVE = '#5a6575';
const TITLEBAR_BASE_HEIGHT = 42;

function createWindow(isPreview = false) {
  const zoom = prefs?.get().zoomFactor ?? 1;
  const overlayHeight = Math.max(30, Math.round(TITLEBAR_BASE_HEIGHT * zoom));
  const window = new BrowserWindow({
    width: isPreview ? 800 : 1440,
    height: isPreview ? 480 : 920,
    minWidth: isPreview ? 320 : 720,
    minHeight: isPreview ? 200 : 480,
    alwaysOnTop: isPreview && Boolean(prefs.get().previewAlwaysOnTop),
    backgroundColor: isPreview ? '#0c0f14' : TITLEBAR_BG,
    ...(isPreview ? {} : {
      titleBarStyle: 'hidden',
      titleBarOverlay: {
        color: TITLEBAR_BG,
        symbolColor: TITLEBAR_SYMBOL_ACTIVE,
        height: overlayHeight,
      },
    }),
    webPreferences: {
      preload: path.join(__dirname, 'preload.cjs'),
      contextIsolation: true,
      nodeIntegration: false,
      sandbox: true,
    },
  });
  if (!isPreview && typeof window.setTitleBarOverlay === 'function') {
    const syncOverlaySymbol = symbolColor => {
      if (window.isDestroyed()) return;
      const height = Math.max(30, Math.round(TITLEBAR_BASE_HEIGHT * (prefs?.get().zoomFactor ?? 1)));
      try { window.setTitleBarOverlay({ color: TITLEBAR_BG, symbolColor, height }); } catch {}
    };
    window.on('focus', () => syncOverlaySymbol(TITLEBAR_SYMBOL_ACTIVE));
    window.on('blur', () => syncOverlaySymbol(TITLEBAR_SYMBOL_INACTIVE));
  }
  const contents = window.webContents;
  const id = contents.id;
  let closingWindow = false;
  window.on('close', () => { if (isPreview || exitAllowed) closingWindow = true; });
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
  if (!isPreview) {
    rendererReady = Promise.withResolvers();
    rendererChecks.set(contents, { snapshot: false, prefs: false });
    window.on('close', event => {
      if (exitAllowed) return;
      event.preventDefault();
      void beginShutdown();
    });
    contents.once('did-finish-load', () => {
      if (trustedRenderer(contents.getURL()) && !updater.isTrial()) void updater.startup(window);
    });
  }
  const hash = isPreview ? '#/preview' : '';
  void window.loadURL(rendererUrl + hash).catch(error => {
    if (closingWindow || window.isDestroyed()) return;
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
    loadSettings: logState.read, saveSettings: logState.write, activity, emit: session.publish,
    onLogError: text => session.publish({ type: 'log', entry: { source: 'app', level: 'warn', text } }),
  });
  const emit = event => {
    records.onEvent(event);
    session.publish(event);
    if (event.type === 'run.started' && event.kind !== 'tid') {
      activity.updateStage(event.runId, 'running', { kind: 'run', label: '自动定点' });
    } else if (event.type === 'run.stopped' && event.report.kind !== 'tid') {
      activity.release(event.report.runId);
    }
    gamepad?.onEvent(event);
    if (event.type === 'controller.gamepadClosed' ||
        ((event.type === 'devices' || event.type === 'device.status') && event.devices?.easycon?.status !== 'connected')) {
      padWindow?.hide();
    }
    if (['script.state', 'capture.result', 'capture.progress'].includes(event.type)) publishActivity();
  };
  const log = ({ source, level, message, runId, round }) => emit({
    type: 'log', entry: { source, level, text: String(message), runId, round },
  });
  prefs = createPreferences({ storage: jsonState(stateDirectory, 'desktop-preferences.json'), emit,
    onError: error => log({ source: 'app', level: 'warn', message: error.message }) });
  await prefs.load();
  let manualStarting = false;
  updater = createUpdater({ app, userData, shell, dialog, emit, activity,
    quitForInstall: () => beginShutdown({ fromInstall: true }),
    log: (level, message) => log({ source: 'app', level, message }),
    canInstallNow: () => !activeRun && !manualStarting && !scripts?.isBusy() && !capture?.isBusy() && !ocr?.isBusy() });
  function acquireRun(id, kind) {
    if (activeRun || !activity.canAccept() || manualStarting || scripts?.isBusy?.() || capture?.isBusy?.() || ocr?.isBusy?.()) {
      throw new Error('已有任务、脚本或手动捕获正在运行，请停止后重试。');
    }
    activeRun = { id, kind };
    // Capture can run before the first controller lease. Stop the keyboard sampler as soon as automation takes over.
    void gamepad.disableKeyboardForTakeover().catch(error => log({ source: 'easycon', level: 'warn', message: error.message, runId: id }));
    return () => { if (activeRun?.id === id) activeRun = undefined; };
  }
  manualStart = async action => {
    if (activeRun || manualStarting || capture?.isBusy?.() || ocr?.isBusy?.()) throw new Error('已有任务正在运行。');
    manualStarting = true;
    try { return await action(); }
    finally { manualStarting = false; }
  };
  const deviceLost = (role, reason) => {
    if (role === 'video') {
      previewStream.closeAll();
      seedConfig?.onFrame(null);
    }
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
    previewUrlFor: previewStream.urlFor,
    videoPreference: prefs.getVideo(), onVideoPreference: prefs.saveVideo,
    onFrame: frame => seedConfig?.onFrame(frame),
    onManualInput: input => scripts?.onManualInput(input),
    onControllerTakeover: () => gamepad?.disableKeyboardForTakeover(),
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
  gamepad = createGamepadNotify({ devices, userData, app, Notification, shell, safeStorage, nativeImage, frames, log, emit,
    canUseManual: () => activity.canAccept() && !activeRun && !manualStarting && !scripts.isExecuting?.() && !ocr.isBusy(),
    onStandby: () => scripts.request('scripts.record', { action: 'stop' }),
    isAppFocused: () => {
      // The primary renderer handles DOM key events. The standalone preview uses the native listener.
      const focused = BrowserWindow.getFocusedWindow();
      return Boolean(focused && focused !== preview);
    } });
  padWindow = createPadWindow({
    BrowserWindow,
    screen,
    preload: path.join(__dirname, 'preload.cjs'),
    rendererUrl,
    trustedRenderer,
    windows,
    session,
    getPrimaryWindow: () => primary,
    onClosed: () => {
      void gamepad?.request('controller.closeGamepad', {}).catch(() => {});
    },
  });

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
  const adapter = createHuntConfig({ seedConfig, getVideo, getDevices: devices.getState, scripts, ocr,
    isCaptureBusy: capture.isBusy, loadDelay: delaySamples.loadDelay, estimateDelay });
  const configAdapter = { ...adapter, async prepare(config, options) {
    await ensureAutomationRuntime(options?.signal);
    options?.assertCurrent?.();
    return adapter.prepare(config, options);
  } };
  async function preserveHuntFrame(run) {
    const image = await encodeBgrPng(frames.get({ sourceId: run.videoId }));
    const directory = path.join(userData, 'records', 'frames');
    await mkdir(directory, { recursive: true });
    const filename = path.join(directory, `${run.id}-${run.events.round}.png`);
    await writeFile(filename, image, { flag: 'wx' });
    return filename;
  }
  hunt = createHuntService({ executable, controller, scripts, configAdapter, emit, acquireRun, getVideo, createClient,
    getDeviceGenerations: devices.getDeviceGenerations, candidateArchive: records.getCandidateArchive(),
    setCandidates: records.setCandidates, setActiveConfig: seedConfig.setActive, preserveFrame: preserveHuntFrame,
    loadConfig: huntState.read, saveConfig: huntState.write, ...delaySamples });

  function assertGenerations(expected = {}) {
    for (const [key, generation] of Object.entries(expected)) {
      if (devices.getDeviceGenerations()[key] !== generation) {
        throw Object.assign(new Error('原设备已断开或切换。'), { code: 'DEVICE_GENERATION_CHANGED' });
      }
    }
  }

  async function captureTaskSeed(configId, { signal, blink: frozenBlink, expectedGenerations, onNeutral, onProgress, runId, round }) {
    signal.throwIfAborted();
    assertGenerations(expectedGenerations);
    const video = getVideo();
    if (!video?.sharedMemory) throw new Error('请先连接视频源。');
    const blink = frozenBlink ?? projectBlink(seedConfig.get(configId), video, { start: 'munchlax' });
    const input = { command: 'capture-tid', blink, video: { sharedMemory: video.sharedMemory }, parameters: {} };
    const io = createAutomationController({ controller, signal, isCurrent: () => activeRun?.id === runId,
      expectedGeneration: expectedGenerations?.controllerGeneration, onNeutral });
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
      assertGenerations(expectedGenerations);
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
      finally { seedConfig.setActive(null); onNeutral?.(io.neutralReceipt); }
    }
  }

  async function recoverTidZoom({ signal, runId, round, expectedGenerations, onNeutral }) {
    signal.throwIfAborted();
    assertGenerations(expectedGenerations);
    const { sourceId } = getVideo() ?? {};
    if (!sourceId) throw new Error('请先连接视频源。');
    const recognizer = createClient('ocr', { startupTimeout: 30_000 });
    const io = createAutomationController({ controller, signal, isCurrent: () => activeRun?.id === runId,
      expectedGeneration: expectedGenerations?.controllerGeneration, onNeutral });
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
      assertGenerations(expectedGenerations);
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
      onNeutral?.(io.neutralReceipt);
    }
  }

  tid = createTidService({
    showSaveDialog: (parent, options) => dialog.showSaveDialog(parent, options),
    writeClipboard: text => clipboard.writeText(text), emit, acquireRun, captureSeed: captureTaskSeed, recoverZoom: recoverTidZoom,
    activity, getDeviceGenerations: devices.getDeviceGenerations,
    prepareBlink: saved => projectBlink(saved, getVideo(), { start: 'munchlax' }),
    freezeTaskScript: scripts.freezeTaskScript,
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

async function ensureRuntime(signal) {
  signal?.throwIfAborted();
  if (!await waitAbortable(probeRuntime(), signal)) {
    throw new Error(session.snapshot().events[0].runtimeError || '设备运行时不可用。');
  }
}

async function ensureAutomationRuntime(signal) {
  signal?.throwIfAborted();
  const deadline = AbortSignal.timeout(8_000);
  const result = await startWorker({ command: 'bdsp-automation-version' }, {
    executable, startupTimeoutMs: 5_000, signal: signal ? AbortSignal.any([signal, deadline]) : deadline,
  }).done;
  signal?.throwIfAborted();
  if (result.status !== 'completed' || result.result?.reverseGuard !== 1 ||
      result.result?.pagedSearch !== 1 || result.result?.searchSnapshots !== 1) {
    throw new Error('运行时不支持反查保护、分页搜索或候选快照。请按桌面版说明重新构建运行时。');
  }
}

function startTask(command, payload) {
  assertAdmission();
  const runId = `${command === 'hunt.start' ? 'HUNT' : 'TID'}-${randomUUID()}`;
  const expectedGenerations = devices.getDeviceGenerations();
  const abortController = new AbortController();
  const props = { config: payload.config, runId, expectedGenerations, abortController, validateRuntime: ensureAutomationRuntime };
  if (command === 'tid.start') return tid.request(command, props);
  const release = activity.register({ id: runId, kind: 'prepare', stage: 'preparing', label: '准备自动定点', cancellable: true,
    cancel: () => hunt.stop(runId) });
  return Promise.resolve(hunt.request(command, props)).catch(error => {
    release();
    throw error;
  });
}

function checkTrialRuntime(signal) {
  const clients = [createClient('rng'), createClient('ocr', { startupTimeout: 12_000 })];
  const stop = () => clients.forEach(client => client.terminate());
  signal.throwIfAborted();
  signal.addEventListener('abort', stop, { once: true });
  return Promise.all(clients.map(client => client.start())).finally(async () => {
    signal.removeEventListener('abort', stop);
    await Promise.allSettled(clients.map(client => client.close()));
  });
}

function beginTrial(window) {
  const contents = window.webContents;
  void updater.runTrialHealthCheck({
    waitRendererReady: signal => waitAbortable(rendererReady.promise, signal),
    checkIpcRoundTrip: async signal => {
      signal.throwIfAborted();
      const proof = rendererChecks.get(contents);
      if (contents.isDestroyed() || !trustedRenderer(contents.getURL()) || !proof?.snapshot || !proof.prefs) return false;
      const value = await prefs.request('prefs.get', {});
      return value && typeof value === 'object';
    },
    checkRuntimeHandshake: checkTrialRuntime,
    checkAutomationCapabilities: ensureAutomationRuntime,
  });
}

ipcMain.handle('backend:snapshot', event => {
  requireWindow(event);
  const proof = rendererChecks.get(event.sender);
  if (proof) proof.snapshot = true;
  return session.snapshot();
});

ipcMain.handle('backend:open-preview', event => {
  requireWindow(event, true);
  assertAdmission();
  if (updater.isTrial()) throw new Error('新版正在验证运行环境。');
  if (preview && !preview.isDestroyed()) {
    preview.show();
    preview.focus();
  } else {
    preview = createWindow(true);
  }
});

async function routeRequest(event, command, payload) {
  const parent = requireWindow(event);
  const padWin = padWindow?.getWindow();
  if (parent === preview && !PREVIEW_REQUESTS.has(command)) throw new Error('此窗口无权访问桌面服务。');
  if (parent === padWin && !PAD_REQUESTS.has(command)) throw new Error('此窗口无权访问桌面服务。');
  if (parent !== primary && parent !== preview && parent !== padWin) throw new Error('此窗口无权访问桌面服务。');
  if (command !== 'app.activity') assertAdmission();
  if (updater.isTrial() && !TRIAL_REQUESTS.has(command)) throw new Error('新版正在验证运行环境。');
  if (typeof command !== 'string' || !payload || typeof payload !== 'object' || Array.isArray(payload)) {
    throw new Error('请求参数无效。');
  }
  switch (command) {
    case 'app.activity': return activity.getSnapshot();
    case 'app.rendererReady': {
      const proof = rendererChecks.get(event.sender);
      if (parent !== primary || payload.version !== app.getVersion() || !proof?.snapshot || !proof.prefs) {
        throw new Error('渲染器尚未完成桌面会话初始化。');
      }
      rendererReady.resolve();
      return;
    }
    case 'preview.prefs.get':
    case 'preview.prefs.set': {
      if (parent !== preview) throw new Error('此窗口无权访问独立预览偏好。');
      const value = command === 'preview.prefs.get'
        ? await prefs.getPreviewPreferences()
        : await prefs.savePreviewPreferences(payload);
      // The serialized preference update applies the setting to the attached preview.
      return { ...value, alwaysOnTop: parent.isDestroyed() ? value.alwaysOnTop : parent.isAlwaysOnTop() };
    }
    case 'prefs.get': {
      const value = await prefs.request(command, payload);
      const proof = rendererChecks.get(event.sender);
      if (proof) proof.prefs = true;
      return value;
    }
    case 'app.checkUpdate':
    case 'app.getUpdateSettings':
    case 'app.saveUpdateSettings':
    case 'app.getUpdateStatus':
    case 'app.stageUpdate':
    case 'app.installUpdate':
    case 'app.openRelease': return updater.request(command, payload, parent);
    case 'static.generate':
      return runActivity('staticQuery', '准备定点查询', async signal => {
        await ensureRuntime(signal);
        signal.throwIfAborted();
        assertAdmission();
        return jobs.generate(payload);
      });
    case 'static.cancel': return jobs.cancel(payload);
    case 'static.cancelTransfer':
    case 'transfer.cancel': return jobs.cancelTransfer(payload.operationId);
    case 'static.page':
      return jobs.page(payload);
    case 'static.export':
      try { return await jobs.export(payload, parent); } finally { publishActivity(); }
    case 'static.copy': {
      const operation = jobs.copy(payload);
      publishActivity();
      try { return await operation; } finally { publishActivity(); }
    }
    case 'static.presets': return jobs.getPresets();
    case 'static.savePreset': return jobs.savePreset(payload);
    case 'static.deletePreset': return jobs.deletePreset(payload);
    case 'iv.species': return listIvSpecies();
    case 'iv.calc': return calculateIvs(null, payload);
    case 'hunt.start':
    case 'tid.start': return startTask(command, payload);
    case 'tid.table.cancelTransfer': {
      const preparation = tid.getBusyActivities().some(item => item.kind === 'export' && item.stage === 'preparing' &&
        (payload.operationId === undefined || item.id === payload.operationId));
      await tid.request(command, payload, parent);
      return { cancelled: preparation };
    }
    case 'task.stop':
      if (hunt.ownsRun(payload.runId)) await hunt.stop(payload.runId);
      else if (tid.ownsRun(payload.runId)) await tid.stop(payload.runId);
      return;
    case 'records.clear': {
      const result = await records.request(command, payload, parent);
      const clearedTidRows = tid.clearRows(payload.runId);
      if (result.cleared > 0 || clearedTidRows) session.clearRecords(payload.runId);
      return result;
    }
    case 'scripts.run':
      return runActivity('script', '启动手动脚本', () => manualStart(() => scripts.request(command, payload)),
        () => scripts.request('scripts.stop', {}));
    case 'capture.start':
    case 'capture.correct':
      return runActivity('capture', '准备手动捕获', () => manualStart(() => capture.request(command, payload)),
        () => capture.request('capture.stop', {}));
    case 'scripts.resume':
      return runActivity('script', '继续手动脚本', () => scripts.request(command, payload), () => scripts.request('scripts.stop', {}));
    case 'scripts.record':
      if (payload.action === 'stop') return scripts.request(command, payload);
      return runActivity('script', '准备脚本录制', () => manualStart(() => scripts.request(command, payload)),
        () => scripts.request('scripts.record', { action: 'stop' }));
    case 'controller.openGamepad': {
      padWindow?.show();
      return { open: true };
    }
    case 'controller.closeGamepad': {
      padWindow?.hide();
      return gamepad.request(command, payload, parent);
    }
    case 'pad.move': {
      padWindow?.moveBy(payload.dx, payload.dy, payload.dragId);
      return;
    }
    case 'pad.resetPosition': {
      padWindow?.resetPosition();
      return;
    }
    case 'ocr.test':
    case 'ocr.testAll':
    case 'ocr.calibrateShiny':
      return runActivity('ocr', '手动 OCR', (_signal, started) => {
        started();
        return ocr.request(command, payload);
      }, () => ocr.request('ocr.cancel', {}));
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
}

ipcMain.handle('backend:request', async (event, command, payload) => {
  try { return await routeRequest(event, command, payload); }
  catch (error) {
    const hasMetadata = ['limit', 'viewTotal', 'guidance'].some(name => error?.[name] !== undefined);
    if (typeof error?.code !== 'string' || !hasMetadata) throw error;
    const details = { message: error.message, code: error.code };
    for (const name of ['limit', 'viewTotal', 'guidance']) {
      if (error[name] !== undefined) details[name] = error[name];
    }
    return { __desktopError: details };
  }
});

app.whenReady().then(async () => {
  nativeTheme.themeSource = 'dark';
  Menu.setApplicationMenu(null);
  protocol.handle(PREVIEW_SCHEME, previewStream.handle);
  await createServices();
  if (!await updater.beforeStartup()) return;
  primary = createWindow();
  publishActivity();
  if (updater.isTrial()) beginTrial(primary);
  else void probeRuntime();
}).catch(error => {
  dialog.showErrorBox('桌面服务初始化失败', error.message);
  app.quit();
});

app.on('browser-window-focus', () => gamepad?.onWindowFocus());
app.on('window-all-closed', () => { if (!exitAllowed) void beginShutdown(); });
app.on('before-quit', event => {
  if (exitAllowed) return;
  event.preventDefault();
  void beginShutdown();
});
