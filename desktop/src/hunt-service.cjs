const { randomUUID } = require('node:crypto');
const { startWorker } = require('./automation-worker.cjs');
const { createAutomationController } = require('./automation-controller.cjs');
const { createHuntSearch } = require('./hunt-search.cjs');
const { createHuntEvents } = require('./hunt-events.cjs');
const { DEFAULT_DELAY, DEFAULT_STARTER_DELAY, DEFAULT_CORRECTION, DEFAULT_SHINY_THRESHOLD,
  DEFAULT_STARTER_SHINY_THRESHOLD, DEFAULT_REVERSE_WINDOW, STARTER_SPECIES, isDefaultDelay, ordinaryDelay, projectDelay, selectedDelay, shinyThresholds } = require('./hunt-config.cjs');
const { classifyDelaySamples, delayWindow } = require('./delay-samples.cjs');

const localStop = () => Object.assign(new Error('原生判闪已结束当前脚本。'), { code: 'HUNT_SCRIPT_STOP' });
const taskKind = config => config?.starterAuto === true ? 'starter' : 'hunt';
const defaultConfig = {
  target: { species: 387, groups: [{ shiny: 'either' }] }, seedConfigId: 'config_bebe.json', range: 100_000, maxWait: 500,
  start: 'capture', loop: { kind: 'once' }, delay: DEFAULT_DELAY, reverseWindow: DEFAULT_REVERSE_WINDOW,
  delaysBySpecies: {}, starterDelaysBySpecies: {},
  scripts: {}, starterAuto: false, shinyThresholdSec: DEFAULT_SHINY_THRESHOLD, starterShinyThresholdSec: DEFAULT_STARTER_SHINY_THRESHOLD,
  syncMode: 'off', syncNature: '', escapeContinue: false, correction: DEFAULT_CORRECTION, transitionReserve: 500_000,
};

function normalizeConfig(input = {}) {
  const { starterDelay, starterDelaysBySpecies, delay, delaySpecies, delaysBySpecies, ...fields } = input;
  const species = fields.target?.species ?? defaultConfig.target.species;
  const starter = {};
  if (starterDelay && STARTER_SPECIES.has(species)) starter[species] = starterDelay;
  for (const id of STARTER_SPECIES) {
    if (starterDelaysBySpecies?.[id]) starter[id] = starterDelaysBySpecies[id];
  }
  const normal = { ...delaysBySpecies };
  const legacySpecies = delaySpecies ?? species;
  if (delay && (delaySpecies !== undefined || !isDefaultDelay(delay)) && !normal[legacySpecies]) normal[legacySpecies] = delay;
  return attachDelays({ ...defaultConfig, ...fields, ...shinyThresholds(fields),
    correction: { ...DEFAULT_CORRECTION, ...fields.correction } }, normal, starter);
}

function attachDelays(config, delaysBySpecies, starterDelaysBySpecies) {
  const { delaySpecies: _legacy, ...fields } = config;
  const species = config.target.species;
  return { ...fields, delaysBySpecies, starterDelaysBySpecies, delay: delaysBySpecies[species] ?? DEFAULT_DELAY,
    ...(delaysBySpecies[species] && { delaySpecies: species }) };
}

function checkDelaySpecies(species, starter = false) {
  if (!Number.isSafeInteger(species) || species < 1 || species > 493 || typeof starter !== 'boolean' ||
      (starter && !STARTER_SPECIES.has(species))) throw new Error('Delay 物种无效。');
}

function createHuntService({ executable, createClient, controller, scripts, configAdapter, emit, setCandidates,
  acquireRun, getVideo, workerFactory = startWorker, loadConfig = () => undefined, saveConfig = () => {}, preserveFrame,
  loadDelay = () => [], saveDelay = () => {}, setDelaySampleExcluded = () => {}, clearDelaySamples = () => {}, setActiveConfig = () => {}, now = Date.now }) {
  let active, starting, closed = false;
  let configWrites = Promise.resolve();
  const readConfig = async () => normalizeConfig(await loadConfig());
  function writeConfig(update) {
    const operation = configWrites.then(async () => {
      const config = await update(await readConfig());
      if (config) await saveConfig(config);
      return config;
    });
    configWrites = operation.catch(() => {});
    return operation;
  }
  const check = run => {
    run.abort.signal.throwIfAborted();
    if (run.videoId !== getVideo()?.sourceId) throw new Error('原视频源已断开或切换。');
  };

  async function execute(run, prepared) {
    const signal = run.abort.signal;
    let rng, ocr, search, io;
    let configApplied = false;
    let firstDelay = true;
    const getOcr = () => ocr ??= createClient('ocr', { startupTimeout: 30_000 });
    const pending = new Set();
    let controllerReleased = true;
    const earlyStops = new Set();
    let currentScript, lastScriptId;
    const abortClients = () => { rng?.terminate(); ocr?.terminate(); };

    function play(text, name, scriptId, requestSignal) {
      check(run);
      if (earlyStops.delete(scriptId)) return;
      if (currentScript) throw new Error('已有自动脚本正在运行。');
      const script = { id: scriptId, stop: new AbortController() };
      currentScript = script;
      script.done = scripts.runTaskScript(name, { text, signal: AbortSignal.any([signal, requestSignal, script.stop.signal]),
        onLog: message => run.events.log(message),
        onBattle: () => {
          if (scriptId && [481, 488].includes(run.config.target.species) && !signal.aborted) run.worker?.send({ event: 'battle', scriptId });
        },
      }).catch(error => {
        if (script.stop.signal.aborted && !signal.aborted && error?.code === 'HUNT_SCRIPT_STOP') return;
        if (['CONTROLLER_RELEASE_FAILED', 'CONTROLLER_LOST'].includes(error?.code)) controllerReleased = false;
        throw error;
      }).finally(() => {
        lastScriptId = scriptId;
        currentScript = undefined;
      });
      return script.done;
    }

    async function request(method, params, requestSignal) {
      check(run);
      requestSignal.throwIfAborted();
      switch (method) {
        case 'search': return search(params, requestSignal, run.events.recordSearchBatch);
        case 'ocr':
          return getOcr().call('ocr.inspect', { ...params, regions: prepared.ocrRegions }, 60_000);
        case 'script': return play(params.text, params.name, params.scriptId, requestSignal);
        case 'stop_script':
          if (typeof params.scriptId !== 'string' || !params.scriptId) throw new Error('停止脚本标识无效。');
          if (await io.stopScript(params.scriptId)) return;
          if (currentScript?.id === params.scriptId) {
            const script = currentScript;
            script.stop.abort(localStop());
            await script.done;
          } else if (lastScriptId !== params.scriptId) earlyStops.add(params.scriptId);
          return;
        case 'controller_action': {
          const script = prepared.scripts.record;
          if (params.action === 'record_shiny' && script) return play(script.text, script.path, null, requestSignal);
          return io.request(method, params, requestSignal);
        }
        case 'starter_action':
          if (earlyStops.delete(params.scriptId)) return;
          try { return await io.request(method, params, requestSignal); }
          finally { if (params.scriptId) lastScriptId = params.scriptId; }
        case 'delay_profile': {
          const species = run.species;
          if (firstDelay) {
            firstDelay = false;
            return { config: prepared.delayConfig,
              samples: prepared.delaySamples ?? delayWindow(prepared.delayConfig, await loadDelay(species)) };
          }
          await configWrites;
          const saved = await readConfig();
          const samples = await loadDelay(species);
          const starter = run.config.starterAuto === true;
          const profile = selectedDelay({ ...saved, starterAuto: starter }, species, samples);
          const config = projectDelay(profile);
          run.events.setNextStrategy(profile.strategy);
          return { config, samples: delayWindow(config, samples) };
        }
        case 'delay_record': return saveDelay(run.species, params.candidates);
        default: throw new Error('原生自动流程请求无效。');
      }
    }

    let result;
    function track(fn) {
      const operation = Promise.resolve().then(fn);
      pending.add(operation);
      void operation.then(() => pending.delete(operation), () => pending.delete(operation));
      return operation;
    }
    try {
      check(run);
      rng = createClient('rng');
      search = createHuntSearch({ client: rng, config: run.config, nativeConfig: prepared.nativeConfig, profile: prepared.profile });
      io = createAutomationController({ controller, speciesId: run.config.target.species, signal,
        isCurrent: () => active === run && !signal.aborted });
      signal.addEventListener('abort', abortClients, { once: true });
      setActiveConfig(prepared.nativeConfig.parameters.blink_name);
      configApplied = true;
      run.worker = workerFactory(prepared.nativeConfig, {
        executable, signal, request: (...args) => track(() => request(...args)),
        event: event => {
          if (signal.aborted) return;
          if (event.event === 'keepalive' && !io.busy && !currentScript) {
            void track(() => io.request('keepalive', {}, signal)).catch(error => {
              if (!signal.aborted) run.events.log(`捕获保活失败：${error.message}`, 'warn');
            });
          } else run.events.onEvent(event);
        },
      });
      result = await run.worker.done;
    } catch (error) {
      result = { status: 'failed', message: error.message };
    } finally {
      signal.removeEventListener('abort', abortClients);
      const cleanup = await Promise.allSettled([
        Promise.resolve().then(() => io?.close()), Promise.resolve().then(() => rng?.close()),
        Promise.resolve().then(() => ocr?.close()), ...pending,
      ]);
      if (configApplied) setActiveConfig(null);
      controllerReleased &&= cleanup[0].status === 'fulfilled' && run.reason?.code !== 'deviceLost';
      const failure = cleanup.slice(0, 3).find(item => item.status === 'rejected');
      if (failure) run.events.log(`自动流程清理失败：${failure.reason.message}`, 'warn');
    }
    return { ...result, inputsStopped: controllerReleased };
  }

  function stop(runId, reason = { code: 'user', message: '用户停止自动流程。' }) {
    if (active?.id !== runId) return;
    const run = active;
    if (!run.reason) {
      run.reason = reason;
      emit({ type: 'run.stopping', runId, by: reason.code === 'user' ? 'user' : 'system' });
      run.abort.abort(new Error(reason.message));
    }
    return run.done;
  }

  async function mergeConfig(input, saved, { updates, legacyUpdates, preview = false } = {}) {
    const config = normalizeConfig(input);
    const species = config.target.species;
    const normal = { ...saved.delaysBySpecies };
    const starter = { ...saved.starterDelaysBySpecies };
    // Import a legacy profile only if its owner has never been saved. Full
    // form snapshots can arrive after another window saves a newer profile.
    if (!normal[species] && config.delaysBySpecies[species]) {
      projectDelay(config.delaysBySpecies[species]);
      normal[species] = config.delaysBySpecies[species];
    }
    if (config.starterAuto && !starter[species] && config.starterDelaysBySpecies[species]) {
      projectDelay(config.starterDelaysBySpecies[species]);
      starter[species] = config.starterDelaysBySpecies[species];
    }
    if (legacyUpdates) {
      for (const [id, delay] of Object.entries(legacyUpdates)) {
        await applyDelayUpdate(normal, starter, { species: Number(id), starter: true, delay }, preview);
      }
    }
    if (updates !== undefined) {
      if (!Array.isArray(updates) || updates.length > 493) throw new Error('Delay 更新列表无效。');
      for (const update of updates) await applyDelayUpdate(normal, starter, update, preview);
    }
    if (config.starterAuto && STARTER_SPECIES.has(species) && !starter[species]) {
      if (normal[species]) starter[species] = normal[species];
      else if (!(await loadDelay(species)).length) starter[species] = { ...DEFAULT_STARTER_DELAY };
    }
    return attachDelays(config, normal, starter);
  }

  async function applyDelayUpdate(normal, profiles, { species, starter, delay }, preview) {
    checkDelaySpecies(species, starter);
    const samples = await loadDelay(species);
    const resolved = await configAdapter.resolveDelay(delay, samples, starter).catch(error => {
      if (preview && error.delay) return { delay: error.delay };
      throw error;
    });
    (starter ? profiles : normal)[species] = resolved.delay;
  }

  async function saveDelayUpdate(saved, update) {
    const normal = { ...saved.delaysBySpecies };
    const starter = { ...saved.starterDelaysBySpecies };
    await applyDelayUpdate(normal, starter, update, false);
    return attachDelays(saved, normal, starter);
  }

  async function samplePage({ species, offset = 0, limit = 50, starter = false, delay }) {
    checkDelaySpecies(species, starter);
    if (!Number.isSafeInteger(offset) || offset < 0 || !Number.isSafeInteger(limit) || limit < 1 || limit > 1000) {
      throw new Error('Delay 样本分页无效。');
    }
    await configWrites;
    const samples = await loadDelay(species);
    const saved = await readConfig();
    const profile = delay ?? selectedDelay({ ...saved, starterAuto: starter }, species, samples);
    const result = await configAdapter.resolveDelay(profile, samples, false);
    const statuses = classifyDelaySamples(result.config, samples);
    const rows = [];
    for (let i = samples.length - 1 - offset; i >= 0 && rows.length < limit; i--) {
      const sample = samples[i];
      rows.push({ round: sample.round_number, observedAt: sample.observed_at, candidates: sample.candidates,
        excluded: sample.excluded, status: statuses[i] });
    }
    return { rows, total: samples.length, delay: result.delay };
  }

  async function start(input) {
    if (closed || active || starting) throw new Error('已有任务正在运行，或定点服务已关闭。');
    const submitted = structuredClone(input);
    const kind = taskKind(submitted);
    const id = `HUNT-${randomUUID()}`;
    const abort = new AbortController();
    starting = abort;
    let release;
    try {
      release = acquireRun(id, kind);
      await configWrites;
      const saved = await readConfig();
      const config = await mergeConfig(submitted, saved);
      const prepared = await configAdapter.prepare(config, { signal: abort.signal });
      abort.signal.throwIfAborted();
      const species = config.target.species;
      const profile = config.starterAuto && config.starterDelaysBySpecies[species];
      if (profile && !saved.starterDelaysBySpecies?.[species]) {
        await writeConfig(latest => latest.starterDelaysBySpecies?.[species] ? undefined : {
          ...latest, starterDelaysBySpecies: { ...latest.starterDelaysBySpecies,
            [species]: ordinaryDelay(latest, species) ?? profile },
        });
      }
      abort.signal.throwIfAborted();
      if (closed) throw new Error('定点服务已关闭。');
      const run = { id, config, species: config.target.species, abort, videoId: prepared.video.sourceId,
        events: createHuntEvents({ runId: id, kind, config, frozen: prepared.frozen, emit, setCandidates, now,
          hasVideo: () => getVideo()?.sourceId === prepared.video.sourceId }) };
      active = run;
      run.done = Promise.resolve().then(() => execute(run, prepared)).catch(error => ({ status: 'failed', message: error.message }))
        .then(async result => {
          let report;
          try {
            report = run.events.report(result, run.reason);
            if (preserveFrame && Object.hasOwn(report, 'framePreserved')) {
              report.framePreserved = false;
              try {
                if (getVideo()?.sourceId === run.videoId) {
                  report.framePath = await preserveFrame(run);
                  report.framePreserved = Boolean(report.framePath);
                }
              } catch (error) { run.events.log(`保存原始画面失败：${error.message}`, 'warn'); }
            }
          }
          finally {
            if (active === run) active = undefined;
            release();
          }
          emit({ type: 'run.stopped', report });
        });
      emit({ type: 'run.started', runId: id, kind, startPoint: config.start, loop: config.loop, startedAt: now() });
      return { runId: id };
    } catch (error) {
      release?.();
      if (error.items) emit({ type: 'preflight', task: kind, items: error.items });
      throw error;
    } finally { starting = undefined; }
  }

  return {
    async request(command, payload = {}) {
      switch (command) {
        case 'hunt.getConfig':
          await configWrites;
          return structuredClone(await readConfig());
        case 'hunt.saveConfig':
          return writeConfig(saved => payload.delayUpdate ? saveDelayUpdate(saved, payload.delayUpdate)
            : mergeConfig(payload.config, saved, { updates: payload.delayUpdates, legacyUpdates: payload.starterDelayUpdates }));
        case 'hunt.delaySamples': return samplePage(payload);
        case 'hunt.setDelaySampleExcluded': {
          checkDelaySpecies(payload.species);
          return setDelaySampleExcluded(payload.species, payload.round, payload.excluded);
        }
        case 'hunt.clearDelaySamples': {
          checkDelaySpecies(payload.species);
          return clearDelaySamples(payload.species);
        }
        case 'hunt.preflight': {
          await configWrites;
          const items = await configAdapter.preflight(await mergeConfig(payload.config, await readConfig(), { updates: payload.delayUpdates, preview: true }));
          emit({ type: 'preflight', task: taskKind(payload.config), items });
          return items;
        }
        case 'hunt.start': return start(payload.config);
        default: throw new Error('未知的定点流程命令。');
      }
    },
    ownsRun: runId => active?.id === runId,
    stop,
    onDeviceLost(role, reason) {
      if (active && (role === 'video' || role === 'controller')) {
        return stop(active.id, { code: 'deviceLost', message: reason?.message || String(reason || '设备连接已中断。') });
      }
    },
    async close() {
      closed = true;
      starting?.abort(new Error('桌面应用正在关闭。'));
      if (active) await stop(active.id);
    },
  };
}

module.exports = { createHuntService };
