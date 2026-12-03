const { randomUUID } = require('node:crypto');
const { performance } = require('node:perf_hooks');
const { setImmediate: yieldTurn, setTimeout: wait } = require('node:timers/promises');
const fs = require('node:fs/promises');
const path = require('node:path');

const MAX_RANGE = 1_000_000_000;
const MAX_DELAY = 1_000_000_000;
const MAX_ROUNDS = 9_999;
const CHECKPOINT_SPAN = 1_024;
const MAX_SORT_ROWS = 2_000_000;
const MAX_INLINE_MATCHES = 10_000;
const MAX_CLIPBOARD_CHARS = 32_000_000;
const TABLE_CHUNK = 1_024;
const TID_SORT_KEYS = new Set(['adv', 'tid', 'sid', 'tsv', 'display', 'elapsedMs', 'arrivalAt']);
const TID_HEADERS = ['Adv', 'TID', 'SID', 'TSV', 'Display TID', '累计用时', '预计到达时间'];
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
  if (!inRange(range, 0, MAX_RANGE)) throw new Error('搜索范围必须是 0–1,000,000,000 帧。');
  if (!inRange(delay, 0, MAX_DELAY)) throw new Error('Delay 必须是 0–1,000,000,000 帧。');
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

function row(adv, sidtid, elapsedMs, wallTime) {
  const tid = sidtid & 0xffff;
  const sid = sidtid >>> 16;
  return { adv, tid, sid, tsv: (tid ^ sid) >>> 4, display: sidtid % 1_000_000, elapsedMs,
    ...(wallTime !== undefined && elapsedMs !== null && { arrivalAt: wallTime + elapsedMs }) };
}

async function generateRows(seed, config, { signal }) {
  const { range } = config;
  const words = seedWords(seed);
  const idRng = new Xorshift(words);
  const timingRng = new Xorshift(words);
  // Grow the checkpoint interval with range to bound memory for large rounds.
  const span = CHECKPOINT_SPAN * Math.max(1, Math.ceil(range / (CHECKPOINT_SPAN * 65_536)));
  const checkpointCount = Math.floor(range / span) + 1;
  const checkpoints = new Float64Array(checkpointCount * 10);
  const pool = new Set(config.targets);
  const matches = [];
  let matchCount = 0;
  let elapsedMs = 0;
  for (let adv = 0; adv <= range; adv++) {
    if (adv % (CHECKPOINT_SPAN * 16) === 0) {
      if (adv !== 0) await yieldTurn(undefined, { signal });
      signal.throwIfAborted();
    }
    if (adv % span === 0) {
      checkpoints.set([idRng.s0, idRng.s1, idRng.s2, idRng.s3,
        timingRng.s0, timingRng.s1, timingRng.s2, timingRng.s3, elapsedMs, matchCount], adv / span * 10);
    }
    const sidtid = nextSidtid(idRng);
    if (pool.size && pool.has(sidtid % 1_000_000)) {
      if (matches.length < MAX_INLINE_MATCHES) matches.push({ adv, elapsedMs: adv < seed.adv ? null : elapsedMs });
      matchCount++;
    }
    if (adv >= seed.adv) elapsedMs += nextInterval(timingRng);
  }

  function findMatchCheckpoint(offset) {
    let low = 0;
    let high = checkpointCount;
    while (high - low > 1) {
      const middle = Math.floor((high + low) / 2);
      if (checkpoints[middle * 10 + 9] <= offset) low = middle;
      else high = middle;
    }
    return low;
  }

  return {
    total: range + 1,
    matches,
    matchCount,
    read(offset, limit, onlyTargets) {
      const total = onlyTargets ? matchCount : range + 1;
      const end = Math.min(total, offset + limit);
      if (offset >= end) return [];
      if (onlyTargets && end <= matches.length) {
        return matches.slice(offset, end).map(({ adv }) => this.read(adv, 1, false)[0]);
      }
      const first = onlyTargets ? findMatchCheckpoint(offset) : Math.floor(offset / span);
      const base = first * 10;
      const ids = new Xorshift(checkpoints.subarray(base, base + 4));
      const timing = new Xorshift(checkpoints.subarray(base + 4, base + 8));
      const rows = [];
      let elapsed = checkpoints[base + 8];
      let index = onlyTargets ? checkpoints[base + 9] : first * span;
      for (let adv = first * span; adv <= range && index < end; adv++) {
        const sidtid = nextSidtid(ids);
        if (!onlyTargets || pool.has(sidtid % 1_000_000)) {
          if (index++ >= offset) rows.push(row(adv, sidtid, adv < seed.adv ? null : elapsed, seed.wallTime));
        }
        if (adv >= seed.adv) elapsed += nextInterval(timing);
      }
      return rows;
    },
  };
}

function rowMatchCount(rows) {
  return rows.matchCount ?? rows.matches.length;
}

function rowMetadata(rows) {
  const targetAdv = rows.matches[0]?.adv;
  return { total: rows.total, matches: rows.matches.map(match => match.adv), matchCount: rowMatchCount(rows),
    ...(targetAdv !== undefined && { targetAdv }) };
}

function formatDuration(elapsedMs) {
  if (elapsedMs === null) return '—';
  const tenths = Math.round(elapsedMs / 100);
  const hours = Math.floor(tenths / 36_000);
  const minutes = Math.floor(tenths / 600) % 60;
  const seconds = Math.floor(tenths / 10) % 60;
  const pad = value => String(value).padStart(2, '0');
  return `${hours ? `${pad(hours)}:` : ''}${pad(minutes)}:${pad(seconds)}.${tenths % 10}`;
}

function formatArrival(arrivalAt) {
  if (arrivalAt === undefined) return '—';
  const date = new Date(arrivalAt);
  const pad = value => String(value).padStart(2, '0');
  return `${date.getFullYear()}.${pad(date.getMonth() + 1)}.${pad(date.getDate())} ${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}`;
}

function rowFields(item) {
  return [item.adv, item.tid, item.sid, item.tsv, formatDisplayTid(item.display),
    formatDuration(item.elapsedMs), formatArrival(item.arrivalAt)];
}

function codedError(code, message) {
  return Object.assign(new Error(message), { code });
}

function createTidService({ emit, captureSeed, runScript, checkVideo, checkEasyCon, getSeedConfig, getScript,
  acquireRun = () => () => {}, clock = defaultClock, searchRows = generateRows,
  loadConfig = () => undefined, persistConfig = () => {}, recoverZoom,
  showSaveDialog, writeClipboard }) {
  let active;
  let starting = false;
  let closed = false;
  let cachedConfig;
  let loadedConfig;
  let writeQueue = Promise.resolve();
  let timelineId = 0;
  const rowCaches = new Map();
  const sortCaches = new WeakMap();
  let manualTable;
  let tableGeneration;
  let transfer;

  function lookupRows({ tableId, runId, round }) {
    if (tableId !== undefined) return manualTable?.id === tableId ? manualTable.rows : undefined;
    return rowCaches.get(runId)?.get(round);
  }

  async function generateTable(payload) {
    const { seed0, seed1, adv = 0, measuredAt, range, targets = [] } = payload;
    const config = normalizeConfig({ ...defaultConfig, range, targets });
    const wallNow = clock.wallNow();
    const seed = normalizeSeed({ seed0, seed1, adv, measuredAt }, wallNow);
    if (measuredAt !== undefined) seed.wallTime = seed.measuredAt;
    const id = randomUUID();
    tableGeneration?.abort();
    const generation = new AbortController();
    tableGeneration = generation;
    try {
      const rows = await generateRows(seed, config, { signal: generation.signal });
      generation.signal.throwIfAborted();
      if (transfer?.rows === manualTable?.rows) transfer?.controller.abort();
      manualTable = { id, rows };
      return { tableId: id, ...rowMetadata(rows) };
    } finally {
      if (tableGeneration === generation) tableGeneration = undefined;
    }
  }

  async function sortRows(rows, total, sort, onlyTargets) {
    if (total > MAX_SORT_ROWS) throw new Error('非 Adv 排序最多支持 2,000,000 条。可以按 Adv 排序，或切换到仅目标。');
    const key = `${Boolean(onlyTargets)}:${sort.key}:${sort.dir}`;
    const cached = sortCaches.get(rows);
    if (cached?.key === key) return cached.pending;
    const pending = (async () => {
      const keys = new Float64Array(total);
      const order = new Uint32Array(total);
      for (let start = 0; start < total; start += TABLE_CHUNK) {
        const page = rows.read(start, TABLE_CHUNK, onlyTargets);
        for (const [index, item] of page.entries()) {
          keys[start + index] = item[sort.key] ?? -1;
          order[start + index] = item.adv;
        }
        if (start + TABLE_CHUNK < total) await yieldTurn();
      }
      // Sort indices so no generated row objects need to be retained.
      const indices = Uint32Array.from({ length: total }, (_, index) => index);
      indices.sort((a, b) => sort.dir * (keys[a] - keys[b]) || a - b);
      return indices.map(index => order[index]);
    })();
    sortCaches.set(rows, { key, pending });
    return pending;
  }

  async function queryRows(payload) {
    const { offset, limit, onlyTargets, sort, findPrefix, targetAdv } = payload;
    if (!inRange(offset, 0, Number.MAX_SAFE_INTEGER) || !inRange(limit, 0, Number.MAX_SAFE_INTEGER)) {
      throw new Error('TID 行分页参数无效。');
    }
    if (sort !== undefined && (!TID_SORT_KEYS.has(sort?.key) || ![1, -1].includes(sort.dir))) throw new Error('ID 表排序参数无效。');
    if (findPrefix !== undefined && (typeof findPrefix !== 'string' || findPrefix.length > 32)) throw new Error('ID 表查找前缀无效。');
    if (targetAdv !== undefined && !inRange(targetAdv, 0, MAX_RANGE)) throw new Error('ID 表目标 Adv 无效。');
    const rows = lookupRows(payload);
    if (!rows) return { total: 0, rows: [] };
    const total = onlyTargets ? rowMatchCount(rows) : rows.total;
    const order = sort && sort.key !== 'adv' ? await sortRows(rows, total, sort, onlyTargets) : undefined;
    const read = (start, count) => {
      count = Math.min(count, total - start);
      if (count <= 0) return [];
      if (order) return Array.from(order.subarray(start, start + count), adv => rows.read(adv, 1, false)[0]);
      if (sort?.dir === -1) return rows.read(total - start - count, count, onlyTargets).reverse();
      return rows.read(start, count, onlyTargets);
    };
    const result = { total, rows: read(offset, Math.min(limit, 1000)) };
    const prefix = findPrefix?.trim().toLowerCase();
    if (targetAdv !== undefined && !order && !onlyTargets && targetAdv < total) {
      result.foundIndex = sort?.dir === -1 ? total - 1 - targetAdv : targetAdv;
    } else if (targetAdv !== undefined || prefix) {
      for (let start = 0; start < total; start += TABLE_CHUNK) {
        if (lookupRows(payload) !== rows || closed) break;
        const page = targetAdv !== undefined && order ? order.subarray(start, start + TABLE_CHUNK) : read(start, TABLE_CHUNK);
        const index = page.findIndex(item => targetAdv !== undefined ? (order ? item : item.adv) === targetAdv
          : rowFields(item).some(value => String(value).toLowerCase().startsWith(prefix)));
        if (index !== -1) { result.foundIndex = start + index; break; }
        if (start + TABLE_CHUNK < total) await yieldTurn();
      }
    }
    return result;
  }

  async function transferRows(payload, parent, format) {
    const rows = lookupRows(payload);
    if (!rows) throw new Error('没有可复制或导出的 ID 表。');
    if (transfer) throw new Error('已有 ID 表正在复制或导出。');
    const { adv } = payload;
    if (adv !== undefined && !inRange(adv, 0, rows.total - 1)) throw new Error('选中的 Adv 不存在。');
    const start = adv ?? 0;
    const count = adv === undefined ? rows.total : 1;
    const controller = new AbortController();
    const operation = { rows, controller, done: undefined };
    transfer = operation;
    const { signal } = controller;
    const cancelled = () => signal.aborted || closed || lookupRows(payload) !== rows;
    async function perform() {
      const separator = format === 'csv' ? ',' : '\t';
      const header = `${TID_HEADERS.join(separator)}\r\n`;
      let destination;
      let temp;
      let handle;
      let text = header;
      try {
        if (format === 'csv') {
          const result = await showSaveDialog(parent, {
            defaultPath: `ID 表_${count}条.csv`, filters: [{ name: 'CSV', extensions: ['csv'] }],
          });
          if (result?.canceled || !result?.filePath || cancelled()) return { cancelled: true };
          operation.writing = true;
          destination = path.resolve(result.filePath);
          const candidate = path.join(path.dirname(destination), `.tid-${randomUUID()}.tmp`);
          handle = await fs.open(candidate, 'wx', 0o600);
          temp = candidate;
          await handle.writeFile(`\uFEFF${header}`, 'utf8');
        }
        for (let i = start; i < start + count; i += TABLE_CHUNK) {
          if (cancelled()) return { cancelled: true };
          const page = rows.read(i, Math.min(TABLE_CHUNK, start + count - i), false);
          const chunk = page.map(item => rowFields(item).join(separator)).join('\r\n') + '\r\n';
          if (handle) await handle.writeFile(chunk, 'utf8');
          else {
            text += chunk;
            if (text.length > MAX_CLIPBOARD_CHARS) throw new Error('ID 表超出剪贴板容量，请使用 CSV 导出。');
            await yieldTurn();
          }
        }
        if (handle) {
          await handle.sync();
          await handle.close();
          handle = undefined;
          if (cancelled()) return { cancelled: true };
          await fs.rename(temp, destination);
          temp = undefined;
          return { path: destination, rows: count };
        }
        if (cancelled()) return { cancelled: true };
        writeClipboard(text);
        return { rows: count };
      } finally {
        try { await handle?.close(); } finally { if (temp) await fs.unlink(temp); }
      }
    }
    operation.done = perform();
    try { return await operation.done; } finally { if (transfer === operation) transfer = undefined; }
  }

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

  async function preflight(config, scriptTexts) {
    const seedNeeded = config.start === 'script' || roundsAllowed(config.loop) > 1;
    async function checkScript(slot, path, label, required, why) {
      let readable = false;
      let detail;
      if (path) {
        try {
          const script = await getScript(path);
          readable = typeof script?.text === 'string' ? Boolean(script.text.trim()) : Boolean(script);
          if (readable && typeof script?.text === 'string' && scriptTexts) scriptTexts[slot] = script.text;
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
      await runScript(run.config.scripts.naming, { ...context(run), signal: run.signal, kind: 'naming', text: run.scriptTexts.tidNaming, beforeStart });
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
      await runScript(config.scripts.seed, { ...context(run), signal, kind: 'seed', text: run.scriptTexts.tidSeed, beforeStart: () => live(run) });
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
      const now = clock.now();
      seed = normalizeSeed(captured, now);
      seed.wallTime = clock.wallNow() - (now - seed.measuredAt);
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
    const metadata = rowMetadata(rows);
    emit({ type: 'tid.rows', ...context(run), ...metadata });
    const total = metadata.matchCount;
    if (!total) {
      updateRound(run, { candidateCount: 0 });
      return { outcome: 'noCandidate', code: 'completed', title: '搜索结束',
        detail: `Adv 0–${config.range} 内未命中目标 Display TID。` };
    }
    const target = rows.read(0, 1, true)[0];
    run.target = target;
    run.triggerAdv = target.adv - config.delay;
    updateRound(run, { candidateCount: total, lockedAdv: target.adv,
      frozen: { ...run.summary.frozen, target: formatDisplayTid(target.display) } });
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
        inputsStopped: true, framePreserved: false,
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
      const scriptTexts = {};
      const items = await preflight(config, scriptTexts);
      const missing = items.filter(item => item.required && item.status === 'missing');
      if (missing.length) throw new Error(`启动条件未满足：${missing.map(item => item.label).join('、')}。`);
      if (closed) throw new Error('TID 服务已关闭。');
      const id = `TID-${randomUUID()}`;
      const release = acquireRun(id, 'tid');
      const abort = new AbortController();
      const run = { id, config, scriptTexts, release, abort, signal: abort.signal, round: 0, phase: 'idle' };
      active = run;
      run.done = Promise.resolve().then(() => execute(run));
      emit({ type: 'run.started', runId: id, kind: 'tid', startPoint: config.start, loop: { ...config.loop }, startedAt: clock.wallNow() });
      return { runId: id };
    } finally {
      starting = false;
    }
  }

  async function request(command, payload = {}, parent) {
    switch (command) {
      case 'tid.getConfig': return getConfig();
      case 'tid.saveConfig': return saveConfig(payload.config);
      case 'tid.preflight': {
        const items = await preflight(normalizeConfig(payload.config));
        emit({ type: 'preflight', task: 'tid', items });
        return items;
      }
      case 'tid.start': return start(normalizeConfig(payload.config));
      case 'tid.rows': return queryRows(payload);
      case 'tid.table.generate': return generateTable(payload);
      case 'tid.table.cancelGeneration': return void tableGeneration?.abort();
      case 'tid.table.copy': return transferRows(payload, parent, 'txt');
      case 'tid.table.export': return transferRows(payload, parent, 'csv');
      case 'tid.table.cancelTransfer': return void transfer?.controller.abort();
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
      tableGeneration?.abort();
      transfer?.controller.abort();
      if (active) await stop(active.id);
      await Promise.allSettled([writeQueue, transfer?.writing ? transfer.done : undefined]);
    },
  };
}

module.exports = { createTidService, formatDisplayTid, generateRows };
