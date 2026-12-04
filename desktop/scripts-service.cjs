const path = require('node:path');
const { existsSync } = require('node:fs');
const { RuntimeClient } = require('./runtime-client.cjs');
const { createStorage, scriptPath, scriptText } = require('./script-storage.cjs');
const { createStepper, supports, KEYS, CANCELLED } = require('./script-stepping.cjs');
const { runNative } = require('./script-native.cjs');
const { neutralReceipt, mergeNeutral } = require('./src/automation-controller.cjs');

const MAX_WAIT = 24 * 60 * 60 * 1000;
const WAIT_TICK_MS = 100;
const BUILTIN_TASK = /^__builtin__\/bdsp-starter\/(seed|reverse)\.ecs$/;

function defaultStarterRoot() {
  const packaged = path.join(__dirname, 'data', 'bdsp-starter');
  return existsSync(packaged) ? packaged : path.resolve(__dirname, '..', 'src', 'auto_bdsp_rng', 'automation', 'auto_rng', 'starter_assets');
}

function createScripts({ executable, controller, getVideo = () => null, emit, log = () => {},
  userData, existingRoot, legacyRoot, starterRoot = defaultStarterRoot(),
  createClient = (role, options) => new RuntimeClient({ executable, role, ...options }) }) {
  const storage = createStorage({ userData, existingRoot, legacyRoot });
  const starterStorage = createStorage({ userData, existingRoot: starterRoot, readOnly: true });
  let compiler;
  let closing = false;
  let current;
  let task;
  let state = { status: 'idle', recording: 'off' };
  let waitTimer;
  let waitAnchor;
  let lastInputTs;
  const recordedButtons = new Set();
  const recordedSticks = new Map();

  function publish(update, reset = false) {
    state = reset ? { recording: state.recording, ...update } : { ...state, ...update };
    emit({ type: 'script.state', state: { ...state } });
  }

  function clearWaitCountdown() {
    if (waitTimer) clearInterval(waitTimer);
    waitTimer = undefined;
    waitAnchor = undefined;
  }

  function currentWaitLeftMs() {
    if (!waitAnchor) return state.waitLeftMs;
    return Math.max(0, Math.round(waitAnchor.initialMs - (performance.now() - waitAnchor.startedAt)));
  }

  function startWaitCountdown(run, waitLeftMs) {
    clearWaitCountdown();
    if (!run || current !== run || state.status !== 'running'
      || typeof waitLeftMs !== 'number' || !Number.isFinite(waitLeftMs) || waitLeftMs <= 0) {
      return;
    }
    waitAnchor = { run, initialMs: waitLeftMs, startedAt: performance.now() };
    waitTimer = setInterval(() => {
      if (!waitAnchor || current !== waitAnchor.run || state.status !== 'running') {
        clearWaitCountdown();
        return;
      }
      const remaining = currentWaitLeftMs();
      if (remaining !== state.waitLeftMs) publish({ waitLeftMs: remaining });
      if (remaining === 0) clearWaitCountdown();
    }, WAIT_TICK_MS);
    waitTimer.unref?.();
  }

  function print(message, level = 'info') { log({ source: 'script', level, message }); }

  async function compile(text, name, root, compileClient) {
    if (closing) throw CANCELLED;
    const client = compileClient || (compiler ??= createClient('script', { maxResponseLength: 16 * 1024 * 1024 }));
    // Keep the preview alias accepted by the native script host and preserve source lines.
    text = text.replace(/^([\t ]*)press[\t ]+([a-z_+\-]+)(?:[\t ]+(\d+))?[\t ]*$/gim,
      (_line, indent, key, ms) => `${indent}${key.toUpperCase()} ${ms ?? 50}`);
    try {
      return await client.call('ecs.compile', { text, source: name, script_dir: root }, 15_000);
    } catch (error) {
      const diagnostic = /^(.+?):(\d+):(\d+):/.exec(error.message);
      if (diagnostic) {
        const [, source, line, column] = diagnostic;
        const relative = path.isAbsolute(source) ? path.relative(root, source) : source;
        error.source = relative.replaceAll('\\', '/');
        error.line = Number(line);
        error.column = Number(column);
        error.message = error.source + error.message.slice(source.length);
      }
      throw error;
    }
  }

  const connectionGeneration = () => controller.getConnectionGeneration?.();
  const sameConnection = run => run.connectionGeneration === undefined || run.connectionGeneration === connectionGeneration();
  const lostConnection = () => Object.assign(new Error('伊机控连接已断开或更换。'), { code: 'CONTROLLER_LOST' });
  function check(run) {
    if (run.stopping || closing) throw CANCELLED;
    if (!sameConnection(run)) throw lostConnection();
  }

  function reportRelease(run, result, error) {
    const receipt = neutralReceipt(result, { error, connectionGeneration: run.connectionGeneration });
    run.controllerNeutral = mergeNeutral(run.controllerNeutral, receipt);
    try { run.onNeutral?.(receipt); } catch { /* Receipt observers cannot interrupt cleanup. */ }
    return receipt;
  }

  async function finishLease(run, method, params) {
    let receipt;
    try {
      if (!sameConnection(run)) throw lostConnection();
      receipt = reportRelease(run, await controller.call(method, params));
    } catch (error) { receipt = reportRelease(run, undefined, error); }
    if (receipt.status === 'failed') {
      throw Object.assign(new Error(`伊机控未能释放输入：${receipt.reason} ${receipt.guidance}`),
        { code: 'CONTROLLER_RELEASE_FAILED', controllerNeutral: receipt });
    }
  }

  async function acquire(run) {
    check(run);
    const { owner } = await controller.call('controller.acquire');
    run.owner = owner;
    return owner;
  }

  async function release(run, owner) {
    if (!owner || owner !== run.owner) return;
    if (run.emergency) { await run.emergency; return; }
    try { await finishLease(run, 'controller.release', { owner }); }
    finally { if (run.owner === owner) run.owner = undefined; }
  }

  function emergencyRelease(run) {
    if (!run.owner || run.emergency) return;
    run.emergency = finishLease(run, 'controller.stop').catch(error => { run.cleanupError = error; })
      .finally(() => { run.owner = undefined; });
  }

  function checkTaskTiming(run) {
    if (!run.beforeStart) return;
    try { run.beforeStart(); }
    catch (error) { run.startError = error; throw error; }
    check(run);
  }

  async function nativeRequest(run, method, params) {
    check(run);
    if (run.startError) throw run.startError;
    if (method === 'script.acquire') {
      const owner = await acquire(run);
      if (run.stopping) emergencyRelease(run);
      check(run);
      checkTaskTiming(run);
      return { owner };
    }
    if (!run.owner) throw new Error('脚本没有伊机控控制权。');
    if (run.held && method === 'script.video') {
      const video = getVideo();
      if (video?.status !== 'connected' || !video.sharedMemory) return {};
      run.videoAttached = true;
      return { sharedMemory: video.sharedMemory };
    }
    const args = { ...params, owner: run.owner };
    const held = run.held;
    if (held && method === 'script.neutral') return scriptInput(run, 'controller.reset', args);
    if (held && method === 'script.restore') {
      for (const key of held.buttons) await scriptInput(run, 'controller.key', { owner: run.owner, key, down: true });
      for (const [side, point] of held.sticks) await scriptInput(run, 'controller.stick', { owner: run.owner, side, ...point });
      return;
    }
    const directInput = method === 'controller.key' || method === 'controller.stick';
    const sequence = method === 'controller.sequence';
    if (!directInput && !sequence) throw new Error('脚本发出了不支持的设备调用。');
    // ECS WAIT uses controller.sequence as well. Check again just before the
    // first physical input, even when a script waits after taking its lease.
    const sequenceInput = sequence && args.actions?.some(action => action.kind === 'button' || action.kind === 'stick');
    if (!run.sentInput && (directInput || sequenceInput)) {
      checkTaskTiming(run);
      run.sentInput = true;
    }
    const result = await scriptInput(run, method, args);
    if (held) {
      const actions = sequence ? args.actions : [{ kind: method === 'controller.key' ? 'button' : 'stick', ...args }];
      for (const action of actions) {
        if (action.kind === 'button') {
          for (const key of action.key.split('+')) {
            if (action.down) held.buttons.add(key);
            else held.buttons.delete(key);
          }
        } else if (action.kind === 'stick') {
          const { side, x, y } = action;
          if (x === 128 && y === 128) held.sticks.delete(side);
          else held.sticks.set(side, { x, y });
        }
      }
    }
    return result;
  }

  async function scriptInput(run, method, args) {
    check(run);
    try {
      if (method === 'controller.reset') {
        await finishLease(run, method, args);
        return;
      }
      return await (method === 'controller.sequence' ? controller.sequence(args) : controller.call(method, args));
    }
    catch (error) {
      if (error.controllerNeutral) {
        run.controllerNeutral = mergeNeutral(run.controllerNeutral, error.controllerNeutral);
        try { run.onNeutral?.(error.controllerNeutral); } catch { /* Observational. */ }
      }
      throw error;
    }
  }

  async function execute(run, text) {
    let started = false;
    let failure;
    try {
      run.staged = await storage.stage(run.path);
      check(run);
      const program = await compile(text, run.path, run.staged.root);
      check(run);
      const report = update => {
        if (current !== run || state.status !== 'running') return;
        clearWaitCountdown();
        publish(update);
        startWaitCountdown(run, update.waitLeftMs);
      };
      const onPaused = info => {
        if (current !== run || run.stopping) return;
        clearWaitCountdown();
        publish({ status: 'paused', ...info });
      };
      // A paused run keeps its interpreter and checkpoint. Use the native host
      // even for plain buttons so an edited suffix can use the full ECS grammar.
      if (!executable || !existsSync(executable)) {
        if (!supports(program)) throw new Error('此脚本需要原生脚本运行时。');
        run.stepper = createStepper(program, {
          controller: { call: (method, args) => scriptInput(run, method, args), sequence: args => scriptInput(run, 'controller.sequence', args) },
          acquire: () => acquire(run), release: owner => release(run, owner),
          interruptSequence: () => emergencyRelease(run), progress: report, log: print,
          pauseReached: onPaused,
        });
      } else {
        run.held = { buttons: new Set(), sticks: new Map() };
        const nativeProgress = event => {
          const activeLoop = event.loops?.at(-1);
          return { line: event.line, source: event.source, caller: event.caller || undefined, action: event.action,
            waitLeftMs: event.waitLeftMs,
            loop: activeLoop ? { i: activeLoop.iteration, n: activeLoop.total ?? 0, line: activeLoop.line } : undefined };
        };
        run.native = runNative(executable, { text, name: run.path, scriptDir: run.staged.root, rootDirectory: run.staged.root,
          deferVideo: true, requestVideo: true, manualPause: true }, {
          request: (method, params) => nativeRequest(run, method, params),
          log: message => print(message.replace(/\n$/, '')),
          progress: event => report(nativeProgress(event)),
          paused: event => onPaused(nativeProgress(event)),
        });
      }
      started = true;
      clearWaitCountdown();
      publish({ status: 'running', file: run.path, line: 1, canPause: true }, true);
      run.startResolve();
      if (run.stepper) await run.stepper.execute();
      else await run.native.done;
    } catch (error) {
      if (error !== CANCELLED && !run.stopping) failure = error;
    } finally {
      try {
        await run.emergency;
        await release(run, run.owner);
      } catch (error) { failure ??= error; }
      try { await run.staged?.close(); }
      catch (error) { failure ??= error; }
      if (run.controllerNeutral?.status === 'failed' && !run.cleanupError) {
        run.cleanupError = Object.assign(new Error(`${run.controllerNeutral.reason} ${run.controllerNeutral.guidance}`), {
          code: 'CONTROLLER_RELEASE_FAILED', controllerNeutral: run.controllerNeutral,
        });
      }
      if (run.cleanupError) failure = run.cleanupError;
      else if (run.failure) failure = new Error(run.failure);
      const controllerNeutral = run.controllerNeutral ?? { status: 'notNeeded' };
      if (current === run) {
        current = undefined;
        clearWaitCountdown();
        if (failure) {
          const diagnostic = /(?:^|\n)(.+):(\d+):\d+:/.exec(failure.message);
          const line = failure.line || Number(diagnostic?.[2]) || state.line || 1;
          const source = failure.source || diagnostic?.[1] || state.source || run.path;
          publish({ status: 'error', file: run.path, source, line, controllerNeutral, error: { line, file: source, message: failure.message } }, true);
          print(failure.message, 'error');
        } else {
          publish({ status: 'idle', controllerNeutral }, true);
          if (controllerNeutral.status === 'unconfirmed') print(`${controllerNeutral.reason} ${controllerNeutral.guidance}`, 'warn');
        }
      }
      if (!started) {
        if (failure) run.startReject(failure);
        else run.startResolve();
      }
    }
  }

  function start(relative, text) {
    if (current || task) throw new Error('已有脚本在执行。');
    if (state.recording !== 'off') throw new Error('请先停止按键录制。');
    const run = { path: scriptPath(relative), stopping: false, connectionGeneration: connectionGeneration() };
    text = scriptText(text);
    const started = new Promise((resolve, reject) => { run.startResolve = resolve; run.startReject = reject; });
    current = run;
    run.done = execute(run, text);
    return started;
  }

  const validations = new Set();
  const taskSnapshots = new Map();

  function taskSource(relative) {
    relative = scriptPath(relative);
    const builtin = BUILTIN_TASK.exec(relative);
    if (builtin) return { source: starterStorage, file: `${builtin[1]}.ecs`, requireFile: true };
    return { source: storage, file: relative, requireFile: false };
  }

  async function prepareTask(relative, { text, signal }, run) {
    signal?.throwIfAborted();
    const { source, file, requireFile } = taskSource(relative);
    if (text === undefined || requireFile) {
      const saved = await source.read(file);
      text ??= saved.text;
    }
    text = scriptText(text);
    signal?.throwIfAborted();
    run.staged = await source.stage(file, { signal });
    signal?.throwIfAborted();
    if (run.stopping || closing) throw CANCELLED;
    const compiler = createClient('script', { maxResponseLength: 16 * 1024 * 1024 });
    const cancelCompile = () => compiler.terminate();
    signal?.addEventListener('abort', cancelCompile, { once: true });
    run.cancelCompile = cancelCompile;
    try {
      const program = await compile(text, relative, run.staged.root, compiler);
      signal?.throwIfAborted();
      return { text, requiresVideo: Boolean(program.metadata.requires_video) };
    } finally {
      signal?.removeEventListener('abort', cancelCompile);
      run.cancelCompile = undefined;
      await compiler.close();
    }
  }

  function validateTaskScript(relative, options = {}) {
    if (closing) throw new Error('脚本服务已关闭。');
    const run = {};
    validations.add(run);
    run.done = (async () => {
      try {
        const { requiresVideo } = await prepareTask(relative, options, run);
        return { requiresVideo };
      } catch (error) {
        options.signal?.throwIfAborted();
        if (error === CANCELLED) throw new Error('脚本服务已关闭。');
        throw error;
      } finally {
        validations.delete(run);
        await run.staged?.close();
      }
    })();
    return run.done;
  }

  async function freezeTaskScript(relative, options = {}) {
    if (closing) throw new Error('脚本服务已关闭。');
    relative = scriptPath(relative);
    const run = {};
    validations.add(run);
    run.done = (async () => {
      try {
        const prepared = await prepareTask(relative, options, run);
        options.signal?.throwIfAborted();
        if (closing) throw CANCELLED;
        const snapshot = Object.freeze({ path: relative, ...prepared, async close() {
          if (taskSnapshots.delete(snapshot)) await run.staged.close();
        } });
        taskSnapshots.set(snapshot, run.staged);
        return snapshot;
      } catch (error) {
        await run.staged?.close();
        if (error === CANCELLED) throw new Error('脚本服务已关闭。');
        throw error;
      } finally { validations.delete(run); }
    })();
    return run.done;
  }

  function stopTask(run, reason) {
    if (!run.stopping) {
      run.stopping = true;
      run.stopReason = reason ?? new Error('脚本已停止。');
      run.cancelCompile?.();
      run.native?.stop();
      if (run.native) emergencyRelease(run);
    }
    return run.done;
  }

  function runTaskScript(relative, { text, snapshot, signal, beforeStart, onLog, onBattle, onImageResult, onNeutral,
    expectedControllerGeneration = connectionGeneration() } = {}) {
    if (closing) throw new Error('脚本服务已关闭。');
    if (current || task) throw new Error('已有脚本在执行。');
    if (state.recording !== 'off') throw new Error('请先停止按键录制。');
    signal?.throwIfAborted();
    const run = { path: scriptPath(relative), beforeStart, onNeutral, connectionGeneration: expectedControllerGeneration };
    check(run);
    const frozen = snapshot && taskSnapshots.get(snapshot);
    if (snapshot && (!frozen || snapshot.path !== run.path)) throw new Error('任务脚本快照已失效。');
    const onAbort = () => { stopTask(run, signal.reason); };
    task = run;
    signal?.addEventListener('abort', onAbort, { once: true });
    run.done = (async () => {
      let failure;
      try {
        const prepared = snapshot ? { ...snapshot, text: text === undefined ? snapshot.text : scriptText(text) }
          : await prepareTask(run.path, { text, signal }, run);
        check(run);
        run.videoDependent = prepared.requiresVideo;
        const video = run.videoDependent ? getVideo() : null;
        if (run.videoDependent && (video?.status !== 'connected' || !video.sharedMemory)) {
          throw new Error('脚本使用搜图或 OCR，请先连接视频源。');
        }
        const root = (frozen ?? run.staged).root;
        run.native = runNative(executable, {
          text: prepared.text, name: run.path, scriptDir: root, rootDirectory: root, video: video || {},
        }, {
          request: (method, params) => nativeRequest(run, method, params),
          log: message => onLog?.(message),
          imageResult: message => {
            onImageResult?.(message);
            if (message.labelName === '宝可表' && Number.isInteger(message.scriptValue) && message.scriptValue < 95) onBattle?.(message);
          },
        });
        await run.native.done;
      } catch (error) {
        failure = run.startError ?? error;
      } finally {
        signal?.removeEventListener('abort', onAbort);
        try {
          await run.emergency;
          await release(run, run.owner);
        } catch (error) { run.cleanupError = error; }
        try { await run.staged?.close(); }
        catch (error) { failure ??= error; }
        if (task === run) task = undefined;
      }
      const controllerNeutral = run.controllerNeutral ?? { status: 'notNeeded' };
      if (run.cleanupError) throw Object.assign(run.cleanupError, { controllerNeutral });
      if (controllerNeutral.status === 'failed') {
        throw Object.assign(new Error(`${controllerNeutral.reason} ${controllerNeutral.guidance}`), {
          code: 'CONTROLLER_RELEASE_FAILED', controllerNeutral,
        });
      }
      const primary = run.stopping ? run.stopReason : failure;
      if (primary) throw Object.assign(primary instanceof Error ? primary : new Error(String(primary)), { controllerNeutral });
      return { controllerNeutral };
    })();
    return run.done;
  }

  async function stop(reason) {
    const run = current;
    if (!run) return;
    run.failure ||= reason;
    if (!run.stopping) {
      run.stopping = true;
      const waitLeftMs = waitAnchor?.run === run ? currentWaitLeftMs() : undefined;
      clearWaitCountdown();
      publish({ status: 'stopping', ...(waitLeftMs !== undefined ? { waitLeftMs } : {}) });
      run.stepper?.stop();
      run.native?.stop();
      if (run.native) emergencyRelease(run);
    }
    return run.done;
  }

  function pause() {
    if (!current || state.status !== 'running') throw new Error('脚本当前无法暂停。');
    const waitLeftMs = waitAnchor?.run === current ? currentWaitLeftMs() : undefined;
    clearWaitCountdown();
    publish({ status: 'pausing', ...(waitLeftMs !== undefined ? { waitLeftMs } : {}) });
    (current.stepper || current.native).pause();
  }

  async function resume(text) {
    const run = current;
    if (!run || state.status !== 'paused' || run.validating) return { ok: false, reason: '脚本当前无法继续。' };
    run.validating = true;
    try {
      const validated = scriptText(text);
      if (run.native) {
        const result = await run.native.resume(validated);
        if (result.ok) {
          check(run);
          publish({ status: 'running' });
          startWaitCountdown(run, state.waitLeftMs);
        }
        return result;
      }
      const program = await compile(validated, run.path, run.staged.root);
      check(run);
      if (!supports(program)) throw new Error('修改后的脚本超出暂停模式支持的语法。');
      run.stepper.replace(program);
      publish({ status: 'running' });
      startWaitCountdown(run, state.waitLeftMs);
      run.stepper.resume();
      return { ok: true };
    } catch (error) {
      return { ok: false, reason: error === CANCELLED ? '脚本已停止。' : error.message };
    } finally { run.validating = false; }
  }

  function flushRecordedInputs() {
    const lines = [...recordedButtons].map(key => `${key.replace('_', '')} UP`);
    for (const side of recordedSticks.keys()) lines.push(`${side} RESET`);
    recordedButtons.clear();
    recordedSticks.clear();
    if (lines.length) emit({ type: 'script.recorded', lines });
    lastInputTs = undefined;
  }

  function record(action) {
    const transition = { start: ['off', 'on'], pause: ['on', 'paused'], resume: ['paused', 'on'] }[action];
    if (action === 'stop') {
      if (state.recording !== 'off') { flushRecordedInputs(); publish({ recording: 'off' }); }
      return;
    }
    if (!Array.isArray(transition) || transition[0] !== state.recording) throw new Error('当前无法执行该录制操作。');
    if (current || task) throw new Error('请先停止运行脚本。');
    if (action === 'pause') flushRecordedInputs();
    publish({ recording: transition[1] });
  }

  function onManualInput({ key, pressed, side, x, y, ts }) {
    if (state.recording !== 'on') return;
    let line;
    if (KEYS.has(key) && typeof pressed === 'boolean') {
      if (recordedButtons.has(key) === pressed) return;
      if (pressed) recordedButtons.add(key);
      else recordedButtons.delete(key);
      line = `${key.replace('_', '')} ${pressed ? 'DOWN' : 'UP'}`;
    } else if (['LS', 'RS'].includes(side) && [x, y].every(value => Number.isInteger(value) && value >= 0 && value <= 255)) {
      const direction = x === 128 && y === 128 ? 'RESET' : (Math.round(Math.atan2(128 - y, x - 128) * 180 / Math.PI) + 360) % 360;
      if ((recordedSticks.get(side) ?? 'RESET') === direction) return;
      if (direction === 'RESET') recordedSticks.delete(side);
      else recordedSticks.set(side, direction);
      line = `${side} ${direction}`;
    } else return;
    if (!Number.isFinite(ts)) ts = Date.now();
    const wait = lastInputTs === undefined ? 0 : Math.round(Math.max(0, ts - lastInputTs));
    lastInputTs = Math.max(ts, lastInputTs ?? ts);
    const lines = [];
    if (wait) lines.push(`WAIT ${Math.min(wait, MAX_WAIT)}`);
    lines.push(line);
    emit({ type: 'script.recorded', lines });
  }

  async function onDeviceLost(role, reason) {
    const pending = [];
    if (role === 'controller') {
      if (state.recording !== 'off') record('stop');
      const message = reason?.message || String(reason || '伊机控已断开，脚本已停止。');
      pending.push(stop(message));
      if (task) pending.push(stopTask(task, new Error(message)));
    } else if (role === 'video') {
      const message = reason?.message || String(reason || '视频源已断开，脚本已停止。');
      if (current?.videoAttached) pending.push(stop(message));
      if (task?.videoDependent) pending.push(stopTask(task, new Error(message)));
    }
    await Promise.allSettled(pending);
  }

  async function request(command, payload = {}) {
    if (closing) throw new Error('脚本服务已关闭。');
    switch (command) {
      case 'scripts.list': return storage.list();
      case 'scripts.read': return storage.read(payload.path);
      case 'scripts.save': return storage.save(payload.path, payload.text);
      case 'scripts.run': return start(payload.path, payload.text);
      case 'scripts.pause': return pause();
      case 'scripts.resume': return resume(payload.text);
      case 'scripts.stop': return stop();
      case 'scripts.record': return record(payload.action);
      default: throw new Error('未知的脚本操作。');
    }
  }

  async function close() {
    if (closing) return;
    const stopping = stop();
    const taskStopping = task && stopTask(task, new Error('脚本服务已关闭。'));
    closing = true;
    clearWaitCountdown();
    if (state.recording !== 'off') record('stop');
    const validationStops = [...validations].map(run => {
      run.cancelCompile?.();
      return run.done;
    });
    await Promise.allSettled([stopping, taskStopping, ...validationStops, compiler?.close()]);
    await Promise.allSettled([...taskSnapshots.keys()].map(snapshot => snapshot.close()));
    await storage.close();
  }

  return {
    request, close, onDeviceLost, onManualInput, runTaskScript, validateTaskScript, freezeTaskScript,
    isBusy: () => Boolean(current || task || state.recording !== 'off'),
    isExecuting: () => Boolean(current || task),
  };
}

module.exports = { createScripts };
