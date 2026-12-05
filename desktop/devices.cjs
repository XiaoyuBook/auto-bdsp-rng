const { createFrameStore, encodeBgrPng, readRuntimeFrame } = require('./frames.cjs');
const { neutralReceipt, mergeNeutral } = require('./src/automation-controller.cjs');

const VIDEO_APIS = new Set(['mf', 'dshow', 'auto', 'obs']);
const BUTTONS = new Set('A B X Y L R ZL ZR MINUS PLUS LCLICK RCLICK HOME CAPTURE UP DOWN LEFT RIGHT UP_LEFT UP_RIGHT DOWN_LEFT DOWN_RIGHT'.split(' '));
const BUTTON_MASK = 'Y B A X L R ZL ZR MINUS PLUS LCLICK RCLICK HOME CAPTURE'.split(' ');
const HAT_BUTTONS = ['UP', 'UP_RIGHT', 'RIGHT', 'DOWN_RIGHT', 'DOWN', 'DOWN_LEFT', 'LEFT', 'UP_LEFT'];
const pointValid = value => Number.isInteger(value) && value >= 0 && value <= 255;
const messageOf = error => error?.message || String(error);
const deviceError = (code, message) => Object.assign(new Error(message), { code });
const reportFailure = (state, error) => ({ ...state, status: 'error', error: messageOf(error) });
const sameState = (a, b) => JSON.stringify(a) === JSON.stringify(b);

function notify(callback, ...args) {
  try { return Promise.resolve(callback(...args)).catch(() => {}); }
  catch { return Promise.resolve(); }
}

function installSequenceApi(controller) {
  controller.sequence = async args => {
    let operation, timeout, resolve;
    const connectionGeneration = controller.getConnectionGeneration?.();
    const completions = new Map();
    const completed = new Promise(wake => { resolve = wake; });
    const offline = error => resolve({ status: 'failed', code: error?.code || 'CONTROLLER_LOST', message: messageOf(error) });
    const onEvent = event => {
      if (event.event !== 'controller.action.done') return;
      if (operation === undefined) completions.set(event.operation, event);
      else if (event.operation === operation) resolve(event);
    };
    controller.on('event', onEvent);
    controller.on('offline', offline);
    try {
      ({ operation } = await controller.call('controller.sequence', args));
      const deadline = args.actions.reduce((ms, action) => ms + (action.kind === 'wait' ? action.duration_ms ?? 0 : 60), 5000);
      timeout = setTimeout(() => {
        offline(new Error('等待伊机控动作完成超时。'));
        controller.terminate();
      }, Math.min(deadline, 2_147_483_647));
      const result = completions.get(operation) ?? await completed;
      if (result.status !== 'completed') throw Object.assign(
        deviceError(result.code || 'CONTROLLER_ACTION', result.message || '伊机控动作已取消。'),
        { operationId: operation, ...(result.neutralReceipt && { controllerNeutral: neutralReceipt(result, { operationId: operation, connectionGeneration }) }) },
      );
      return result;
    } finally {
      clearTimeout(timeout);
      controller.off('event', onEvent);
      controller.off('offline', offline);
    }
  };
  return controller;
}

function cameraRows(results) {
  const seen = new Set();
  const labels = new Map();
  return results.flatMap(({ id, name, index, backend }) => {
    if (typeof id !== 'string' || typeof name !== 'string' || !Number.isInteger(index) || seen.has(`${backend}:${id}`)) return [];
    seen.add(`${backend}:${id}`);
    const count = (labels.get(name) ?? 0) + 1;
    labels.set(name, count);
    return [{ id, name, label: count === 1 ? name : `${name} (${count})`, index, backend }];
  });
}

function videoBackends(api) {
  if (!VIDEO_APIS.has(api)) throw deviceError('INVALID_ARGUMENT', '不支持的采集方式。');
  if (api === 'auto') return ['msmf', 'dshow'];
  return [{ mf: 'msmf', dshow: 'dshow', obs: 'wgc' }[api]];
}

function captureDescriptor(state, selection) {
  const url = new URL(state.baseUrl);
  if (url.protocol !== 'http:' || url.hostname !== '127.0.0.1' || !url.port || url.username || url.password ||
      typeof state.token !== 'string' || !state.token || typeof state.session !== 'string' || !state.session ||
      !state.sharedMemory || !Number.isInteger(state.width) || state.width < 1 || state.width > 3840 ||
      !Number.isInteger(state.height) || state.height < 1 || state.height > 2160) {
    throw deviceError('FRAME_FORMAT', '运行时的视频会话参数无效。');
  }
  return { ...structuredClone(state), sourceId: state.session, index: selection.index,
    sourceWidth: state.width, sourceHeight: state.height };
}

function createDevices({ createClient, emit, onDisconnect = () => {}, onFrame = () => {}, onManualInput = () => {},
  onControllerTakeover = () => {},
  fetchFrame, previewIntervalMs = 125, stillIntervalMs, previewUrlFor, frameHealthMs = 3_500, connectTimeoutMs = 20_000,
  controllerPollMs = 1_500, videoOptions = {}, frameOptions, videoPreference, onVideoPreference = () => {} } = {}) {
  const frameEmitIntervalMs = stillIntervalMs ?? (previewUrlFor ? 400 : previewIntervalMs);
  const video = createClient('video');
  const controller = installSequenceApi(createClient('controller'));
  const frames = createFrameStore(frameOptions);
  let videoState = { status: 'disconnected' }, easycon = { status: 'disconnected' };
  let videoGeneration = 0, controllerGeneration = 0;
  const getDeviceGenerations = () => ({ videoGeneration, controllerGeneration });
  controller.getConnectionGeneration = () => controllerGeneration;
  let savedVideo = videoPreference ? { ...videoPreference } : undefined;
  let cameraList = [], ports = [], listApi = savedVideo?.api ?? 'auto', listVersion = 0;
  let videoAttempt, lastVideo = savedVideo, videoInfo, videoStarted = false, videoTimer, framePump;
  let controllerAttempt, lastPort, controllerStarted = false, controllerTimer, controllerBusy = false;
  let videoQueue = Promise.resolve(), controllerQueue = Promise.resolve(), closing = false, closePromise;
  let videoLost = Promise.resolve(), controllerLost = Promise.resolve(), videoReaping = Promise.resolve();
  let manualEpoch = 0;
  const manualButtons = new Set();
  const manualSticks = new Map();
  let output;

  const getState = () => ({ video: { ...videoState }, easycon: { ...easycon }, cameras: cameraList.map(row => row.label), ports: [...ports],
    ...(savedVideo ? { videoPreference: { ...savedVideo } } : {}) });
  const getVideo = () => videoInfo ? structuredClone(videoInfo) : null;
  const publish = (type = 'devices') => { if (!closing) notify(emit, { type, devices: getState() }); };
  const ensureOpen = () => { if (closing) throw deviceError('CLOSED', '设备服务已关闭。'); };
  const queue = (role, callback) => {
    const run = (role === 'video' ? videoQueue : controllerQueue).then(() => { ensureOpen(); return callback(); });
    if (role === 'video') videoQueue = run.catch(() => {});
    else controllerQueue = run.catch(() => {});
    return run;
  };
  // Drain in-flight manual input before granting any exclusive lease. The
  // takeover hook may itself queue controller.release, so await it first.
  const callController = controller.call.bind(controller);
  controller.call = async (method, ...args) => {
    if (method !== 'controller.acquire') return callController(method, ...args);
    ensureOpen();
    const attempt = controllerAttempt;
    await onControllerTakeover();
    return queue('controller', async () => {
      if (controllerAttempt !== attempt) throw deviceError('DEVICE_CHANGED', '伊机控连接已更换，请重新启动任务。');
      const receipt = await releaseManual();
      if (receipt.status === 'failed') throw deviceError('CONTROLLER_RELEASE_FAILED', receipt.reason);
      return callController(method, ...args);
    });
  };
  const record = input => notify(onManualInput, { ...input, ts: Date.now() });
  const clearManual = () => {
    ++manualEpoch;
    for (const key of manualButtons) record({ key, pressed: false });
    for (const side of manualSticks.keys()) record({ side, x: 128, y: 128 });
    manualButtons.clear();
    manualSticks.clear();
  };

  function publishOutput(report) {
    const valid = Number.isInteger(report?.buttons) && Number.isInteger(report.hat) &&
      [report.lx, report.ly, report.rx, report.ry].every(pointValid);
    const buttons = valid ? BUTTON_MASK.filter((_key, bit) => report.buttons & (1 << bit)) : [];
    if (valid && HAT_BUTTONS[report.hat]) {
      const direction = HAT_BUTTONS[report.hat];
      buttons.push(direction);
    }
    const next = { type: 'controller.output', buttons, sticks: {
      LS: { x: valid ? report.lx : 128, y: valid ? report.ly : 128 },
      RS: { x: valid ? report.rx : 128, y: valid ? report.ry : 128 },
    } };
    if (!closing && !sameState(output, next)) notify(emit, next);
    output = next;
  }

  function updateVideo(state, reason) {
    if (state.status !== 'connected') {
      clearTimeout(videoTimer);
      framePump?.abort();
      framePump = undefined;
      frames.setSource(undefined);
    }
    const lost = videoInfo && state.status !== 'connected';
    if (lost) { ++videoGeneration; videoInfo = undefined; }
    else if (state.status === 'connected' && videoState.status !== 'connected') ++videoGeneration;
    const changed = !sameState(videoState, state);
    videoState = state;
    if (changed) publish('device.status');
    if (lost && !closing) videoLost = notify(onDisconnect, 'video', reason || '视频源已断开。');
  }

  function failVideo(error) {
    if (!videoAttempt) return;
    const { device, api } = videoAttempt;
    videoAttempt = undefined;
    updateVideo(reportFailure({ device, api }, error), messageOf(error));
  }

  function updateController(state, busy = false, reason) {
    const lost = easycon.status === 'connected' && state.status !== 'connected';
    if (state.status !== 'connected') {
      clearInterval(controllerTimer);
      controllerTimer = undefined;
    }
    if (lost || (state.status === 'connected' && easycon.status !== 'connected')) ++controllerGeneration;
    if (lost || (!controllerBusy && busy)) clearManual();
    if (lost) publishOutput();
    controllerBusy = busy;
    const changed = !sameState(easycon, state);
    easycon = state;
    if (changed) publish('device.status');
    if (lost && !closing) controllerLost = notify(onDisconnect, 'controller', reason || '伊机控已断开。');
  }

  function failController(error) {
    if (!controllerAttempt) return;
    const { port } = controllerAttempt;
    controllerAttempt = undefined;
    updateController(reportFailure({ port }, error), false, messageOf(error));
  }

  async function pumpFrames(info, abort) {
    let after = '0', lastFrame = performance.now(), lastStill = -Infinity;
    const pump = async () => {
      if (abort.signal.aborted) return;
      const began = performance.now();
      try {
        const raw = await readRuntimeFrame(info, { fetchFrame, after, signal: AbortSignal.any([abort.signal, AbortSignal.timeout(2000)]) });
        if (abort.signal.aborted) return;
        if (raw) {
          lastFrame = performance.now();
          after = raw.sequence;
          const { frameId, ts } = frames.add(raw);
          if (lastFrame - lastStill >= frameEmitIntervalMs) {
            const png = await encodeBgrPng(raw, { maxEdge: 960 });
            if (abort.signal.aborted) return;
            lastStill = performance.now();
            const { sourceId, sourceWidth, sourceHeight } = raw;
            notify(emit, { type: 'frame', frame: { frameId, sourceId, sourceWidth, sourceHeight, ts,
              url: `data:image/png;base64,${png.toString('base64')}` } });
          }
          notify(onFrame, Object.freeze({ ...raw, frameId, ts }));
        }
        if (performance.now() - lastFrame > frameHealthMs) throw deviceError('NO_FRAMES', '视频源已停止提供新画面，请检查后重连。');
      } catch (error) {
        if (abort.signal.aborted) return;
        if (['FRAME_FORMAT', 'SESSION_CHANGED', 'NO_FRAMES'].includes(error.code) || performance.now() - lastFrame > frameHealthMs) {
          failVideo(error);
          reapVideo();
          return;
        }
      }
      if (!abort.signal.aborted) {
        const timer = setTimeout(() => {
          abort.signal.removeEventListener('abort', cancel);
          void pump();
        }, Math.max(0, previewIntervalMs - (performance.now() - began)));
        const cancel = () => clearTimeout(timer);
        abort.signal.addEventListener('abort', cancel, { once: true });
        timer.unref();
      }
    };
    await pump();
  }

  function videoEvent({ event, state }) {
    if (closing || event !== 'video.state' || !videoAttempt || !state) return;
    const { device, api, id, backend } = videoAttempt;
    // video.start emits idle before it opens the next capture session.
    if (state.status === 'idle' && videoInfo) {
      videoAttempt = undefined;
      updateVideo({ status: 'disconnected', device, api });
      return;
    }
    if (state.status === 'failed') {
      failVideo(deviceError(state.code, state.message || '连接视频源失败。'));
      return;
    }
    if (state.status !== 'connected' || state.deviceId !== id || state.backend !== backend || videoInfo?.session === state.session) return;
    try {
      const info = captureDescriptor(state, videoAttempt);
      if (videoInfo) updateVideo({ status: 'connecting', device, api }, '视频源会话已更换。');
      clearTimeout(videoTimer);
      frames.setSource(info.sourceId);
      videoInfo = info;
      const preference = { device, api, id };
      if (!sameState(savedVideo, preference)) {
        savedVideo = preference;
        notify(onVideoPreference, { ...preference });
      }
      const fps = state.reportedFps > 0 ? state.reportedFps : backend === 'wgc' ? undefined : state.requestedFps;
      const previewUrl = previewUrlFor?.(info);
      updateVideo({ status: 'connected', device, api, sourceId: info.sourceId, sourceWidth: info.width, sourceHeight: info.height,
        ...(Number.isFinite(fps) ? { fps } : {}),
        ...(previewUrl ? { previewUrl } : {}) });
      framePump = new AbortController();
      void pumpFrames(info, framePump);
    } catch (error) {
      failVideo(error);
      reapVideo();
    }
  }

  function reapVideo() {
    videoStarted = false;
    video.terminate();
    videoReaping = video.close().catch(() => {});
  }

  function videoOffline(error) {
    videoStarted = false;
    if (!closing) failVideo(error);
  }

  function applyControllerState(state) {
    if (closing || !controllerAttempt || !state) return;
    const { port } = controllerAttempt;
    if (state.status === 'failed') failController(new Error(state.message || '连接伊机控失败。'));
    else if (state.status === 'idle' && easycon.status === 'connected') {
      controllerAttempt = undefined;
      updateController({ status: 'disconnected', port });
    } else if (state.status === 'connected' && state.name === port) {
      updateController({ status: 'connected', port, busyBy: state.owned || state.running ? 'editor' : null }, Boolean(state.owned || state.running));
      if (state.report) publishOutput(state.report);
    }
  }

  function controllerEvent({ event, state }) {
    if (event === 'controller.state') applyControllerState(state);
  }

  function controllerOffline(error) {
    controllerStarted = false;
    if (!closing) failController(error);
  }

  video.on('event', videoEvent);
  video.on('offline', videoOffline);
  controller.on('event', controllerEvent);
  controller.on('offline', controllerOffline);

  async function enumerateCameras(api) {
    const backends = videoBackends(api);
    const attempts = await Promise.allSettled(backends.map(backend => video.call('video.list', { backend }, 15_000)));
    if (attempts.every(result => result.status === 'rejected')) throw attempts[0].reason;
    const byBackend = attempts.map((result, index) => result.status === 'fulfilled'
      ? result.value.map(row => ({ ...row, backend: backends[index] })) : []);
    if (api !== 'auto') return cameraRows(byBackend[0]);
    const firstNames = new Set(byBackend[0].map(row => row.name));
    return cameraRows([...byBackend[0], ...byBackend[1].filter(row => !firstNames.has(row.name))]);
  }

  async function refresh({ api = listApi } = {}) {
    ensureOpen();
    videoBackends(api);
    listApi = api;
    const version = ++listVersion;
    const [cameras, serial] = await Promise.allSettled([enumerateCameras(api), controller.call('controller.list')]);
    ensureOpen();
    if (version === listVersion) {
      cameraList = cameras.status === 'fulfilled' ? cameras.value : [];
      ports = serial.status === 'fulfilled' ? [...new Set(serial.value.map(row => row.id).filter(id => typeof id === 'string'))] : [];
      publish();
    }
    if (cameras.status === 'rejected' || serial.status === 'rejected') {
      throw cameras.reason || serial.reason;
    }
    return getState();
  }

  async function stopVideo() {
    const { device, api } = videoState;
    videoAttempt = undefined;
    updateVideo({ status: 'disconnected', ...(device !== undefined ? { device, api } : {}) });
    if (!videoStarted) return;
    try { await video.call('video.stop', {}, 3_000); }
    catch (error) { await video.close().catch(() => {}); throw error; }
    finally {
      videoStarted = false;
      await videoLost;
    }
  }

  async function connectVideo({ device, api = 'auto', preferredId }, reconnect) {
    if (typeof device !== 'string' || !device.trim() || device.length > 2048) throw deviceError('INVALID_ARGUMENT', '请选择视频源。');
    videoBackends(api);
    if (!reconnect && videoAttempt?.api === api && (videoAttempt.device === device || videoAttempt.id === device)) return;
    await videoReaping;
    const choices = await enumerateCameras(api);
    ensureOpen();
    const selection = preferredId
      ? choices.find(row => row.id === preferredId)
      : choices.find(row => row.id === device || row.label === device);
    if (!selection) {
      const error = deviceError('DEVICE_MISSING', '找不到所选视频源，请刷新设备列表。');
      if (!videoAttempt) {
        updateVideo(reportFailure({ device, api }, error));
        if (!preferredId) lastVideo = { device, api };
      }
      throw error;
    }
    if (!reconnect && videoAttempt?.id === selection.id && videoAttempt.backend === selection.backend) return;
    if (videoAttempt && !reconnect) throw deviceError('BUSY', '请先断开当前视频源，或使用重连切换。');
    if (videoStarted) await stopVideo();
    await Promise.all([videoLost, videoReaping]);
    ensureOpen();
    lastVideo = { device: selection.label, id: selection.id, api };
    ++videoGeneration;
    videoAttempt = { ...selection, device: selection.label, api };
    const attempt = videoAttempt;
    videoStarted = true;
    updateVideo({ status: 'connecting', device: attempt.device, api });
    videoTimer = setTimeout(() => {
      if (videoAttempt !== attempt || videoInfo) return;
      failVideo(deviceError('CONNECT_TIMEOUT', '打开视频源超时，请检查采集卡或更换采集后端。'));
      reapVideo();
    }, connectTimeoutMs);
    videoTimer.unref();
    try {
      await video.call('video.start', { ...videoOptions, backend: attempt.backend, deviceId: attempt.id }, 5_000);
    } catch (error) {
      if (videoAttempt === attempt && !videoInfo) failVideo(error);
      throw error;
    }
  }

  async function stopController() {
    const { port } = easycon;
    const connectionGeneration = controllerGeneration;
    const wasConnected = easycon.status === 'connected';
    let receipt = { status: 'notNeeded' };
    controllerAttempt = undefined;
    updateController({ status: 'disconnected', ...(port !== undefined ? { port } : {}) });
    if (!controllerStarted) return wasConnected ? neutralReceipt(undefined, { connectionGeneration,
      error: deviceError('CONTROLLER_LOST', '伊机控已断开，无法确认按键释放。') }) : receipt;
    try {
      let stopError;
      try { receipt = neutralReceipt(await controller.call('controller.stop', {}, 3_000), { connectionGeneration }); }
      catch (error) { stopError = error; receipt = neutralReceipt(undefined, { error, connectionGeneration }); }
      if (controllerStarted) {
        const result = await controller.call('controller.disconnect', {}, 3_000);
        if (result?.neutralReceipt) receipt = mergeNeutral(receipt, neutralReceipt(result, { connectionGeneration }));
      }
      if (stopError) throw stopError;
      if (wasConnected) notify(emit, { type: 'controller.neutral', receipt });
      return receipt;
    } catch (error) {
      receipt = neutralReceipt(undefined, { error, connectionGeneration });
      notify(emit, { type: 'controller.neutral', receipt });
      await controller.close().catch(() => {});
      throw Object.assign(error, { controllerNeutral: receipt });
    } finally {
      controllerStarted = false;
      await controllerLost;
    }
  }

  async function connectController({ port }, reconnect) {
    if (port !== 'mock') {
      if (typeof port !== 'string' || !/^COM[1-9]\d{0,3}$/i.test(port)) throw deviceError('INVALID_ARGUMENT', '请选择正确的串口。');
      port = port.toUpperCase();
    }
    if (!reconnect && controllerAttempt?.port === port) return;
    if (controllerAttempt && !reconnect) throw deviceError('BUSY', '请先断开当前伊机控，或使用重连切换。');
    if (controllerStarted) await stopController();
    await controllerLost;
    ensureOpen();
    lastPort = port;
    ++controllerGeneration;
    controllerAttempt = { port };
    controllerStarted = true;
    updateController({ status: 'connecting', port });
    try {
      const state = await controller.call('controller.connect', { port }, 6_000);
      applyControllerState(state);
      if (easycon.status !== 'connected') throw deviceError('CONNECT_FAILED', easycon.error || '连接伊机控失败。');
      let checking = false;
      controllerTimer = setInterval(async () => {
        if (checking || closing) return;
        checking = true;
        const attempt = controllerAttempt;
        try {
          const current = await controller.call('controller.status');
          if (controllerAttempt === attempt) applyControllerState(current);
        } catch (error) {
          if (controllerAttempt === attempt) failController(error);
        } finally { checking = false; }
      }, controllerPollMs);
      controllerTimer.unref();
    } catch (error) {
      failController(error);
      throw error;
    }
  }

  async function manualKey({ key, pressed }) {
    if (!BUTTONS.has(key) || typeof pressed !== 'boolean') throw deviceError('INVALID_ARGUMENT', '按键或按键状态无效。');
    if (easycon.status !== 'connected') throw deviceError('NOT_CONNECTED', '请先连接伊机控。');
    if (controllerBusy) throw deviceError('BUSY', '伊机控正在被脚本使用。');
    if (manualButtons.has(key) === pressed) return;
    const epoch = manualEpoch;
    await controller.call('controller.key', { key, down: pressed });
    if (manualEpoch !== epoch || easycon.status !== 'connected') return;
    if (pressed) manualButtons.add(key);
    else manualButtons.delete(key);
    record({ key, pressed });
  }

  async function manualStick({ side, x, y }) {
    if (!['LS', 'RS'].includes(side) || !pointValid(x) || !pointValid(y)) throw deviceError('INVALID_ARGUMENT', '摇杆位置无效。');
    if (easycon.status !== 'connected') throw deviceError('NOT_CONNECTED', '请先连接伊机控。');
    if (controllerBusy) throw deviceError('BUSY', '伊机控正在被脚本使用。');
    const previous = manualSticks.get(side) ?? { x: 128, y: 128 };
    if (previous.x === x && previous.y === y) return;
    const epoch = manualEpoch;
    await controller.call('controller.stick', { side, x, y });
    if (manualEpoch !== epoch || easycon.status !== 'connected') return;
    if (x === 128 && y === 128) manualSticks.delete(side);
    else manualSticks.set(side, { x, y });
    record({ side, x, y });
  }

  async function releaseManual() {
    if ((!manualButtons.size && !manualSticks.size) || easycon.status !== 'connected' || controllerBusy) return { status: 'notNeeded' };
    const connectionGeneration = controllerGeneration;
    const result = await controller.call('controller.reset');
    const receipt = neutralReceipt(result, { connectionGeneration });
    clearManual();
    notify(emit, { type: 'controller.neutral', receipt });
    return receipt;
  }

  function selectionFor(payload, previous) {
    const { device = previous?.device, api = previous?.api } = payload;
    if (previous && api === previous.api && (device === previous.device || device === previous.id)) {
      return { device, api, preferredId: previous.id };
    }
    return { device, api };
  }

  async function captureSnapshot() {
    if (videoState.status !== 'connected' || !videoInfo) {
      throw deviceError('VIDEO_NOT_CONNECTED', '视频源未连接。');
    }
    const info = videoInfo;
    let frame = null;
    try {
      const raw = await readRuntimeFrame(info, { fetchFrame, after: '0', signal: AbortSignal.timeout(1500) });
      if (raw && videoInfo?.sourceId === info.sourceId) {
        const { frameId, ts } = frames.add(raw);
        frame = { ...raw, frameId, ts };
      }
    } catch {
      // Fall back to the freshest cached raw frame if a transient read misses.
    }
    if (!frame) frame = frames.latest();
    if (!frame || frame.sourceId !== videoInfo?.sourceId) {
      throw deviceError('NO_FRAMES', '尚未收到可用视频画面，请稍后再试。');
    }
    frames.hold({ frameId: frame.frameId, sourceId: frame.sourceId });
    const png = await encodeBgrPng(frame);
    return {
      frameId: frame.frameId,
      sourceId: frame.sourceId,
      sourceWidth: frame.sourceWidth ?? frame.width,
      sourceHeight: frame.sourceHeight ?? frame.height,
      ts: frame.ts,
      url: `data:image/png;base64,${png.toString('base64')}`,
    };
  }

  async function request(command, payload = {}) {
    ensureOpen();
    switch (command) {
      case 'devices.list': return refresh(payload);
      case 'devices.connectVideo': return queue('video', () => connectVideo(selectionFor(payload, savedVideo), false));
      case 'devices.reconnectVideo': return queue('video', () => connectVideo(selectionFor(payload, lastVideo), true));
      case 'devices.disconnectVideo': return queue('video', stopVideo);
      case 'devices.connectEasyCon': return queue('controller', () => connectController(payload, false));
      case 'devices.reconnectEasyCon': return queue('controller', () => connectController({ port: lastPort, ...payload }, true));
      case 'devices.disconnectEasyCon': return queue('controller', stopController);
      case 'devices.pinFrame': frames.pin(payload); return;
      case 'devices.captureSnapshot': return captureSnapshot();
      case 'devices.releaseSnapshot': frames.releaseHold(); return;
      case 'controller.key': case 'controller.stick': {
        const attempt = controllerAttempt;
        return queue('controller', () => {
          if (controllerAttempt !== attempt) throw deviceError('DEVICE_CHANGED', '伊机控连接已更换，请重新发送按键。');
          return command === 'controller.key' ? manualKey(payload) : manualStick(payload);
        });
      }
      case 'controller.release': {
        const attempt = controllerAttempt;
        return queue('controller', () => {
          if (controllerAttempt === attempt) return releaseManual();
        });
      }
      default: throw deviceError('METHOD_NOT_FOUND', `未知的设备指令：${command}`);
    }
  }

  function close() {
    if (closePromise) return closePromise;
    closing = true;
    clearInterval(controllerTimer);
    updateVideo({ status: 'disconnected' });
    closePromise = (async () => {
      await Promise.allSettled([videoQueue, controllerQueue]);
      await Promise.allSettled([stopVideo(), stopController()]);
      await Promise.allSettled([video.close(), controller.close()]);
      video.off('event', videoEvent);
      video.off('offline', videoOffline);
      controller.off('event', controllerEvent);
      controller.off('offline', controllerOffline);
    })();
    return closePromise;
  }

  return { request, refresh, getState, getVideo, getDeviceGenerations, videoDescriptor: getVideo, controller, frames, close };
}

module.exports = { createDevices };
