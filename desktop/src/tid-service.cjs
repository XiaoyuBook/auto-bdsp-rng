const { randomUUID } = require('node:crypto');
const { performance } = require('node:perf_hooks');
const { setImmediate: yieldTurn, setTimeout: wait } = require('node:timers/promises');

const MAX_RANGE = 1_000_000;
const MAX_DELAY = 2_000;
const MAX_ROUNDS = 9_999;
const CHECKPOINT_SPAN = 1_024;
const LATE = 'tid.missedTrigger';
const LOST = 'tid.deviceLost';
const defaultConfig = {
  targets: [], seedConfigId: 'config_munchlax.json', range: 300, delay: 0,
  start: 'script', loop: { kind: 'once' }, scripts: { seed: null, naming: null },
};
const defaultClock = {
  now: () => performance.now(),
  wallNow: () => Date.now(),
  sleep: (ms, signal) => wait(Math.ceil(ms), undefined, { signal }),
};

function formatDisplayTid(value) {
  return String(value).padStart(6, '0');
}

function inRange(value, min, max) {
  return Number.isSafeInteger(value) && value >= min && value <= max;
}

function normalizeConfig(value) {
  if (!value || typeof value !== 'object') throw new Error('TID 配置无效。');
  const { targets, range, delay, start, loop, scripts, seedConfigId } = value;
  if (!Array.isArray(targets) || targets.length > 1_000_000) throw new Error('Display TID 目标池无效。');
  const pool = targets.map(target => {
    const number = typeof target === 'string' && /^\d{1,6}$/.test(target.trim()) ? Number(target) : target;
    if (!inRange(number, 0, 999_999)) throw new Error('Display TID 必须是 0–999999 的整数。');
    return number;
  });
  if (!inRange(range, 0, MAX_RANGE)) throw new Error('搜索范围必须是 0–1,000,000 帧。');
  if (!inRange(delay, 0, MAX_DELAY)) throw new Error('delay 必须是 0–2,000 帧。');
  if (start !== 'script' && start !== 'capture') throw new Error('TID 起点无效。');
  if (!['once', 'count', 'infinite'].includes(loop?.kind) || (loop.kind === 'count' && !inRange(loop.count, 1, MAX_ROUNDS))) {
    throw new Error('循环次数必须是 1–9,999。');
  }
  return {
    targets: [...new Set(pool)], seedConfigId: typeof seedConfigId === 'string' ? seedConfigId : '', range, delay, start,
    loop: loop.kind === 'count' ? { kind: loop.kind, count: loop.count } : { kind: loop.kind },
    scripts: { seed: validScriptId(scripts?.seed), naming: validScriptId(scripts?.naming) },
  };
}

function validScriptId(value) {
  return typeof value === 'string' && value.trim() ? value : null;
}

function roundsAllowed(loop) {
  if (loop.kind === 'infinite') return Infinity;
  return loop.kind === 'count' ? loop.count : 1;
}

function normalizeSeed(value, now) {
  const { seed0, seed1, adv, measuredAt = now } = value ?? {};
  if (![seed0, seed1].every(seed => typeof seed === 'string' && /^[\da-f]{1,16}$/i.test(seed)) ||
      [seed0, seed1].every(seed => /^0+$/.test(seed)) || !inRange(adv, 0, MAX_RANGE) ||
      !Number.isFinite(measuredAt) || measuredAt > now + 2) {
    throw new Error('TID/SID 测种返回了无效 Seed、Adv 或计时起点。');
  }
  // A wall-clock timestamp bridged from the native process can round up by a millisecond.
  return { seed0: seed0.toUpperCase().padStart(16, '0'), seed1: seed1.toUpperCase().padStart(16, '0'),
    adv, measuredAt: Math.min(measuredAt, now) };
}

class Xorshift {
  constructor(words) {
    [this.s0, this.s1, this.s2, this.s3] = words;
  }

  copy() {
    return new Xorshift([this.s0, this.s1, this.s2, this.s3]);
  }

  next() {
    let value = this.s0 ^ (this.s0 << 11);
    value = (value ^ (value >>> 8) ^ this.s3 ^ (this.s3 >>> 19)) >>> 0;
    this.s0 = this.s1;
    this.s1 = this.s2;
    this.s2 = this.s3;
    this.s3 = value;
    return value;
  }
}

function seedWords({ seed0, seed1 }) {
  return (seed0 + seed1).match(/.{8}/g).map(word => Number.parseInt(word, 16));
}

function sidtidFrom(raw) {
  return ((raw % 0xffffffff) + 0x80000000) >>> 0;
}

function nextSidtid(rng) {
  const value = sidtidFrom(rng.next());
  if (value !== 0) return value;
  // Generating an ID can reroll zero. The following row still starts one RNG advance later.
  const peek = rng.copy();
  let reroll;
  do { reroll = sidtidFrom(peek.next()); } while (reroll === 0);
  return reroll;
}

function nextInterval(rng) {
  const fraction = (rng.next() & 0x7fffff) / 8388607;
  return (fraction * 3 + (1 - fraction) * 12 + 0.285) * 1000;
}

function makeAdvanceClock(seed) {
  const rng = new Xorshift(seedWords(seed));
  let currentAdv = seed.adv;
  let nextTick = nextInterval(rng);
  return {
    sample(now) {
      const elapsed = now - seed.measuredAt;
      while (nextTick <= elapsed + 0.000001) {
        currentAdv++;
        nextTick += nextInterval(rng);
      }
      return currentAdv;
    },
  };
}

function row(adv, sidtid, elapsedMs) {
  const tid = sidtid & 0xffff;
  const sid = sidtid >>> 16;
  return { adv, tid, sid, tsv: (tid ^ sid) >>> 4, display: sidtid % 1_000_000, elapsedMs };
}

async function generateRows(seed, config, { signal }) {
  const { range } = config;
  const words = seedWords(seed);
  const idRng = new Xorshift(words);
  const timingRng = new Xorshift(words);
  const pool = new Set(config.targets);
  const checkpoints = [];
  const matches = [];
  let elapsedMs = 0;
  for (let adv = 0; adv <= range; adv++) {
    if (adv % CHECKPOINT_SPAN === 0) {
      // Store restart points so past rounds can be paged without retaining every generated row.
      checkpoints.push({ idRng: idRng.copy(), timingRng: timingRng.copy(), elapsedMs });
      if (adv % (CHECKPOINT_SPAN * 16) === 0 && adv !== 0) await yieldTurn(undefined, { signal });
      signal.throwIfAborted();
    }
    const sidtid = nextSidtid(idRng);
    if (pool.has(sidtid % 1_000_000)) matches.push({ adv, elapsedMs });
    if (adv >= seed.adv) elapsedMs += nextInterval(timingRng);
  }
  return {
    total: range + 1,
    matches,
    read(offset, limit, onlyTargets) {
      const end = Math.min(range + 1, offset + limit);
      if (onlyTargets) return readMatches(matches.slice(offset, offset + limit));
      if (offset >= end) return [];
      const first = Math.floor(offset / CHECKPOINT_SPAN);
      const checkpoint = checkpoints[first];
      const ids = checkpoint.idRng.copy();
      const timing = checkpoint.timingRng.copy();
      const rows = [];
      let elapsed = checkpoint.elapsedMs;
      for (let adv = first * CHECKPOINT_SPAN; adv < end; adv++) {
        const sidtid = nextSidtid(ids);
        if (adv >= offset) rows.push(row(adv, sidtid, elapsed));
        if (adv >= seed.adv) elapsed += nextInterval(timing);
      }
      return rows;
    },
  };

  function readMatches(page) {
    let cursor = 0;
    let ids;
    return page.map(({ adv, elapsedMs }) => {
      const first = Math.floor(adv / CHECKPOINT_SPAN);
      const start = first * CHECKPOINT_SPAN;
      if (!ids || cursor < start) {
        ids = checkpoints[first].idRng.copy();
        cursor = start;
      }
      while (cursor < adv) {
        ids.next();
        cursor++;
      }
      cursor++;
      return row(adv, nextSidtid(ids), elapsedMs);
    });
  }
}

function codedError(code, message) {
  return Object.assign(new Error(message), { code });
}

function createTidService({ emit, captureSeed, runScript, checkVideo, checkEasyCon, getSeedConfig, getScript,
  acquireRun = () => () => {}, clock = defaultClock, searchRows = generateRows,
  loadConfig = () => undefined, persistConfig = () => {}, recoverZoom }) {
  let active;
  let starting = false;
  let closed = false;
  let cachedConfig;
  let loadedConfig;
  let writeQueue = Promise.resolve();
  let timelineId = 0;
  const rowCaches = new Map();

  async function getConfig() {
    if (!cachedConfig) {
      loadedConfig ??= Promise.resolve().then(loadConfig).then(value => {
        cachedConfig ??= normalizeConfig(value ?? defaultConfig);
      }).catch(error => {
        loadedConfig = undefined;
        throw error;
      });
      await loadedConfig;
    }
    return structuredClone(cachedConfig);
  }

  function saveConfig(value) {
    const config = normalizeConfig(value);
    const saving = writeQueue.then(async () => {
      await persistConfig(structuredClone(config));
      cachedConfig = config;
    });
    writeQueue = saving.catch(() => {});
    return saving;
  }

  async function preflight(config) {
    const seedNeeded = config.start === 'script' || roundsAllowed(config.loop) > 1;
    async function checkScript(slot, path, label, required, why) {
      let readable = false;
      let detail;
      if (path) {
        try {
          const script = await getScript(path);
          readable = typeof script?.text === 'string' ? Boolean(script.text.trim()) : Boolean(script);
          if (!readable) detail = '脚本为空或不存在。';
        } catch (error) { detail = error.message; }
      }
      return check(slot, 'script', label, readable, required, why, { kind: 'pickScript', slot }, detail);
    }
    const prepared = await Promise.all([
      config.seedConfigId ? Promise.resolve().then(() => getSeedConfig(config.seedConfigId)).catch(() => undefined) : undefined,
      checkScript('tidSeed', config.scripts.seed, 'id 测种脚本', seedNeeded,
        config.start === 'script' ? '当前起点需要先运行测种脚本。' : seedNeeded ? '从第二轮起需用测种脚本重新进入捕获画面。' : '本轮直接从捕获 Seed 开始。'),
      checkScript('tidNaming', config.scripts.naming, '取名脚本', true, '到达触发帧后执行取名。'),
    ]);
    const [seedConfig, seedScript, namingScript] = prepared;
    const roi = seedConfig?.roi;
    const seedReady = seedConfig?.kind === 'tid' && Boolean(seedConfig.templatePath || seedConfig.templateUrl) &&
      roi?.w >= 2 && roi?.h >= 2 && seedConfig.threshold > 0.4 && seedConfig.threshold < 1;
    return [
      check('targets', 'target', '目标 Display TID', config.targets.length > 0, true, '至少添加一个目标号码。', { kind: 'addTarget' }),
      check('video', 'device', '视频源', checkVideo(), true, '捕获小卡比兽的眨眼需要视频。', { kind: 'connectVideo' }),
      check('easycon', 'device', '伊机控', checkEasyCon(), true, '脚本需要伊机控发送按键。', { kind: 'connectEasyCon' }),
      check('seedConfig', 'seed', 'TID Seed 配置', seedReady, true, '需配置小卡比兽的眼睛模板、识别区域及匹配阈值。',
        { kind: 'editSeedConfig', configId: config.seedConfigId }),
      seedScript,
      namingScript,
    ];
  }

  function check(id, group, label, ok, required, why, fix, detail) {
    return { id, group, label, required, why, status: ok ? 'ok' : required ? 'missing' : 'warn',
      ...(ok ? {} : { fix, detail: detail ?? why }) };
  }

  function context(run) {
    return { runId: run.id, round: run.round };
  }

  function note(run, kind, text, data) {
    const ctx = context(run);
    const ts = clock.wallNow();
    emit({ type: 'timeline', item: { id: ++timelineId, ts, ...ctx, phase: run.phase, kind, text, ...(data && { data }) } });
    emit({ type: 'log', entry: { ts, ...ctx, source: 'tid', text, level: kind === 'warn' || kind === 'error' ? kind : 'info' } });
  }

  function phase(run, value, label) {
    run.phase = value;
    emit({ type: 'phase', ...context(run), phase: value, label });
    note(run, 'phase', label);
  }

  function updateRound(run, update) {
    run.summary = { ...run.summary, ...update };
    emit({ type: 'round.updated', summary: structuredClone(run.summary) });
  }

  function live(run) {
    run.signal.throwIfAborted();
    if (!checkVideo()) throw codedError(LOST, '视频源已断开，本次 TID 运行已停止。');
    if (!checkEasyCon()) throw codedError(LOST, '伊机控已断开，本次 TID 运行已停止。');
  }

  function stopRequested(run, code, title, detail) {
    if (run.stop || run.finished) return;
    run.stop = { code, title, detail, phase: run.phase };
    emit({ type: 'run.stopping', ...context(run), by: code === 'user' ? 'user' : 'system' });
    phase(run, 'stopping', '正在停止');
    run.abort.abort(codedError(code, detail));
  }

  function stop(runId) {
    if (active?.id !== runId || !active) return;
    const run = active;
    stopRequested(run, 'user', '已停止自动 TID', '玩家主动停止了本次运行。');
    return run.done;
  }

  function beginRound(run) {
    run.round++;
    run.phase = 'idle';
    run.target = undefined;
    run.triggerAdv = undefined;
    run.currentAdv = undefined;
    run.summary = { ...context(run), startedAt: clock.wallNow(), kind: 'tid', outcome: 'running',
      candidateCount: 0, warnings: [], researchCount: 0,
      frozen: { delay: run.config.delay, strategy: 'fixed', species: 0, scriptWaitFrames: 0 } };
    emit({ type: 'round.started', summary: structuredClone(run.summary) });
  }

  function endRound(run, outcome, warning) {
    if (run.summary?.outcome !== 'running') return;
    const warnings = warning ? [...run.summary.warnings, warning] : run.summary.warnings;
    updateRound(run, { outcome, warnings, endedAt: clock.wallNow() });
  }

  function progress(run, currentAdv, baseAdv, remaining) {
    run.currentAdv = currentAdv;
    emit({ type: 'progress', progress: { ...context(run), at: clock.wallNow(), currentAdv, baseAdv,
      targetAdv: run.target.adv, triggerAdv: run.triggerAdv, etaMs: Math.max(0, remaining) } });
  }

  function namingResult(run, status, actualAdv, waitedMs) {
    emit({ type: 'naming.result', result: { ...context(run), status, targetTid: run.target.display,
      targetAdv: run.target.adv, triggerAdv: run.triggerAdv, actualAdv, waitedMs: Math.max(0, waitedMs) } });
  }

  async function waitAndName(run, seed, elapsedMs) {
    const advanceClock = makeAdvanceClock(seed);
    const targetAt = seed.measuredAt + elapsedMs;
    const waitStartedAt = seed.measuredAt;
    const waited = () => clock.now() - waitStartedAt;
    let actualAdv;
    const sample = () => {
      live(run);
      run.currentAdv = advanceClock.sample(clock.now());
      if (run.currentAdv > run.triggerAdv) {
        throw codedError(LATE, `已超过取名脚本触发帧 ${run.triggerAdv}，实际 Adv ${run.currentAdv}。`);
      }
      return run.currentAdv;
    };
    try {
      phase(run, 'waitTrigger', '等待取名帧');
      while (true) {
        const now = clock.now();
        const adv = sample();
        progress(run, adv, seed.adv, targetAt - now);
        if (adv === run.triggerAdv) break;
        await clock.sleep(Math.min(750, Math.max(0.001, targetAt - now)), run.signal);
      }
      const beforeStart = () => {
        sample();
        if (run.phase !== 'naming') phase(run, 'naming', '执行取名脚本');
        // Synchronous event listeners can consume time, so sample once more before dispatch.
        const current = sample();
        if (current !== run.triggerAdv) throw new Error('实际 Adv 与取名脚本触发帧不一致。');
        actualAdv = current;
        run.waitedMs = waited();
      };
      sample();
      await runScript(run.config.scripts.naming, { ...context(run), signal: run.signal, kind: 'naming', beforeStart });
      live(run);
      if (actualAdv === undefined) throw new Error('取名脚本未确认触发帧。');
      namingResult(run, 'done', actualAdv, run.waitedMs);
      note(run, 'result', `目标 Display TID ${formatDisplayTid(run.target.display)} 的取名脚本执行完毕。`);
      return { outcome: 'named', code: 'completed', title: '取名脚本已执行完毕', detail: '请在游戏中确认训练家卡片上的 ID。' };
    } catch (error) {
      if (run.signal.aborted || error.code === LOST) throw error;
      if (error.code === LATE) {
        namingResult(run, 'skippedLate', run.currentAdv, waited());
        return { outcome: 'missed', code: 'missedTrigger', title: '已错过取名触发帧', detail: error.message };
      }
      namingResult(run, 'failed', actualAdv ?? run.currentAdv, run.waitedMs ?? waited());
      throw error;
    } finally {
      emit({ type: 'progress.clear', ...context(run) });
    }
  }

  async function runRound(run) {
    const { config, signal } = run;
    if (config.start === 'script' || run.round > 1) {
      phase(run, 'seedScript', '运行 id 测种脚本');
      live(run);
      if (run.round > 1 && recoverZoom) {
        await recoverZoom({ ...context(run), signal });
        live(run);
      }
      await runScript(config.scripts.seed, { ...context(run), signal, kind: 'seed', beforeStart: () => live(run) });
    }
    live(run);
    phase(run, 'capture', 'TID/SID 测种');
    const captureContext = context(run);
    const onProgress = (done, total = 64) => {
      if (!signal.aborted && run.round === captureContext.round && run.phase === 'capture' && inRange(done, 0, total)) {
        emit({ type: 'capture.progress', ...captureContext, done, total, mode: 'tid' });
      }
    };
    let seed;
    try {
      live(run);
      onProgress(0);
      const captured = await captureSeed(config.seedConfigId, { ...context(run), signal, onProgress });
      live(run);
      seed = normalizeSeed(captured, clock.now());
    } catch (error) {
      if (error.code === LOST || signal.aborted) throw error;
      live(run);
      return { outcome: 'unknown', code: 'completed', title: '未完成 TID/SID 测种', detail: `TID/SID 测种失败：${error.message}` };
    }
    updateRound(run, { seed0: seed.seed0, seed1: seed.seed1 });
    note(run, 'result', `TID/SID 测种成功，起点 Adv ${seed.adv}。`, { Seed0: seed.seed0, Seed1: seed.seed1, Adv: seed.adv });
    live(run);
    phase(run, 'search', '搜索目标 Display TID');
    live(run);
    const rows = await searchRows(seed, config, { signal });
    live(run);
    let runRows = rowCaches.get(run.id);
    if (!runRows) rowCaches.set(run.id, runRows = new Map());
    runRows.set(run.round, rows);
    const matches = rows.matches.map(match => match.adv);
    emit({ type: 'tid.rows', ...context(run), total: rows.total, matches });
    const total = matches.length;
    if (!total) {
      updateRound(run, { candidateCount: 0 });
      return { outcome: 'noCandidate', code: 'completed', title: '搜索结束',
        detail: `Adv 0–${config.range} 内未命中目标 Display TID。` };
    }
    const target = rows.read(0, 1, true)[0];
    run.target = target;
    run.triggerAdv = target.adv - config.delay;
    updateRound(run, { candidateCount: total, lockedAdv: target.adv });
    note(run, 'result', `命中 ${total} 处，选择最早的 Display TID ${formatDisplayTid(target.display)}。`,
      { 'Display TID': formatDisplayTid(target.display), Adv: target.adv, '触发 Adv': run.triggerAdv });
    if (run.triggerAdv < seed.adv) {
      run.currentAdv = makeAdvanceClock(seed).sample(clock.now());
      namingResult(run, 'skippedLate', run.currentAdv, 0);
      return { outcome: 'missed', code: 'missedTrigger', title: '已错过取名触发帧',
        detail: `触发帧 ${run.triggerAdv} 早于测种起点 Adv ${seed.adv}。` };
    }
    const elapsedMs = run.triggerAdv === target.adv ? target.elapsedMs : rows.read(run.triggerAdv, 1, false)[0].elapsedMs;
    return waitAndName(run, seed, elapsedMs);
  }

  async function execute(run) {
    let result;
    try {
      while (run.round < roundsAllowed(run.config.loop)) {
        if (run.round !== 0) run.signal.throwIfAborted();
        beginRound(run);
        run.waitedMs = undefined;
        result = await runRound(run);
        run.signal.throwIfAborted();
        const warning = result.outcome === 'named' ? undefined : result.detail;
        if (warning) note(run, 'warn', warning);
        endRound(run, result.outcome, warning);
        if (result.outcome === 'named') break;
      }
    } catch (error) {
      if (!run.stop) {
        const deviceLost = error.code === LOST;
        result = { outcome: deviceLost ? 'stopped' : 'unknown', code: deviceLost ? 'deviceLost' : 'scriptError',
          title: deviceLost ? '设备连接已中断' : '自动 TID 执行失败', detail: error.message };
        note(run, 'error', result.detail);
      }
    } finally {
      if (!run.stop) stopRequested(run, result.code, result.title, result.detail);
      const evidence = [];
      if (run.target) {
        evidence.push({ label: '目标 Display TID', value: formatDisplayTid(run.target.display) });
        evidence.push({ label: '目标 Adv', value: String(run.target.adv) });
        evidence.push({ label: '触发 Adv', value: String(run.triggerAdv) });
      }
      if (run.currentAdv !== undefined) evidence.push({ label: '实际 Adv', value: String(run.currentAdv) });
      const { code, title, detail, phase: stopPhase } = run.stop;
      const report = { ...context(run), phase: stopPhase, code, title, detail, evidence, candidateIds: [],
        suggestions: [{ label: '查看本轮记录', action: { kind: 'openRecord' } }] };
      endRound(run, code === 'user' || code === 'deviceLost' ? 'stopped' : result?.outcome ?? 'unknown');
      emit({ type: 'progress.clear', ...context(run) });
      run.finished = true;
      try { run.release(); }
      finally {
        if (active === run) active = undefined;
        emit({ type: 'run.stopped', report });
      }
    }
  }

  async function start(config) {
    if (closed || active || starting) throw new Error('已有任务正在运行，或 TID 服务已关闭。');
    starting = true;
    try {
      const items = await preflight(config);
      const missing = items.filter(item => item.required && item.status === 'missing');
      if (missing.length) throw new Error(`启动条件未满足：${missing.map(item => item.label).join('、')}。`);
      if (closed) throw new Error('TID 服务已关闭。');
      const id = `TID-${randomUUID()}`;
      const release = acquireRun(id, 'tid');
      const abort = new AbortController();
      const run = { id, config, release, abort, signal: abort.signal, round: 0, phase: 'idle' };
      active = run;
      run.done = Promise.resolve().then(() => execute(run));
      emit({ type: 'run.started', runId: id, kind: 'tid', startPoint: config.start, loop: { ...config.loop }, startedAt: clock.wallNow() });
      return { runId: id };
    } finally {
      starting = false;
    }
  }

  async function request(command, payload = {}) {
    switch (command) {
      case 'tid.getConfig': return getConfig();
      case 'tid.saveConfig': return saveConfig(payload.config);
      case 'tid.preflight': {
        const items = await preflight(normalizeConfig(payload.config));
        emit({ type: 'preflight', task: 'tid', items });
        return items;
      }
      case 'tid.start': return start(normalizeConfig(payload.config));
      case 'tid.rows': {
        const { runId, round, offset, limit, onlyTargets } = payload;
        if (!inRange(offset, 0, Number.MAX_SAFE_INTEGER) || !inRange(limit, 0, Number.MAX_SAFE_INTEGER)) {
          throw new Error('TID 行分页参数无效。');
        }
        const rows = rowCaches.get(runId)?.get(round);
        if (!rows) return { total: 0, rows: [] };
        const total = onlyTargets ? rows.matches.length : rows.total;
        return { total, rows: rows.read(offset, Math.min(limit, MAX_RANGE + 1), onlyTargets) };
      }
      case 'task.stop': return stop(payload.runId);
      default: throw new Error('未知的 TID 命令。');
    }
  }

  return {
    request, stop,
    ownsRun: runId => Boolean(active && active.id === runId),
    clearRows(runId) {
      if (runId !== undefined) {
        if (runId !== active?.id) rowCaches.delete(runId);
      } else {
        for (const id of rowCaches.keys()) if (id !== active?.id) rowCaches.delete(id);
      }
    },
    onDeviceLost(role, reason) {
      if (!active || !['video', 'controller', 'easycon'].includes(role)) return;
      const run = active;
      stopRequested(run, 'deviceLost', '设备连接已中断', String(reason?.message || reason || '设备连接已中断。'));
      return run.done;
    },
    async close() {
      closed = true;
      if (active) await stop(active.id);
      await writeQueue;
    },
  };
}

module.exports = { createTidService, formatDisplayTid, generateRows };
