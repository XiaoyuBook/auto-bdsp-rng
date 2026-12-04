const { randomUUID } = require('node:crypto');
const { performance } = require('node:perf_hooks');
const { setImmediate: yieldTurn, setTimeout: wait } = require('node:timers/promises');
const fs = require('node:fs/promises');
const path = require('node:path');
const { mergeNeutral, neutralReceipt } = require('./automation-controller.cjs');

const MAX_RANGE = 1_000_000_000;
const MAX_DELAY = 1_000_000_000;
const MAX_ROUNDS = 9_999;
const MAX_CAPTURE_RETRIES = 99;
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
  const { targets, range, delay, start, loop, scripts, seedConfigId, captureRetries = 0 } = value;
  if (!Array.isArray(targets) || targets.length > 1_000_000) throw new Error('Display TID 目标池无效。');
  const pool = targets.map(target => {
    const number = typeof target === 'string' && /^\d{1,6}$/.test(target.trim()) ? Number(target) : target;
    if (!inRange(number, 0, 999_999)) throw new Error('Display TID 必须是 0–999999 的整数。');
    return number;
  });
  if (!inRange(range, 0, MAX_RANGE)) throw new Error('搜索范围必须是 0–1,000,000,000 帧。');
  if (!inRange(delay, 0, MAX_DELAY)) throw new Error('Delay 必须是 0–1,000,000,000 帧。');
  if (start !== 'script' && start !== 'capture') throw new Error('TID 起点无效。');
  if (!inRange(captureRetries, 0, MAX_CAPTURE_RETRIES)) throw new Error('测种重试次数必须是 0–99。');
  if (!['once', 'count', 'infinite'].includes(loop?.kind) || (loop.kind === 'count' && !inRange(loop.count, 1, MAX_ROUNDS))) {
    throw new Error('循环次数必须是 1–9,999。');
  }
  return {
    targets: [...new Set(pool)], seedConfigId: typeof seedConfigId === 'string' ? seedConfigId : '', range, delay, start, captureRetries,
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

function sortMetadata(viewTotal) {
  return { viewTotal, nonAdvSortLimit: MAX_SORT_ROWS, canSortNonAdv: viewTotal <= MAX_SORT_ROWS };
}

function emptyRowPage() {
  return { total: 0, rows: [], ...sortMetadata(0) };
}

function rowMetadata(rows) {
  const targetAdv = rows.matches[0]?.adv;
  return { total: rows.total, matches: rows.matches.map(match => match.adv), matchCount: rowMatchCount(rows), ...sortMetadata(rows.total),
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
  activity, getDeviceGenerations = () => ({}), prepareBlink, freezeTaskScript,
  showSaveDialog, writeClipboard, fileSystem = fs }) {
  let active;
  let starting;
  let closed = false;
  let cachedConfig;
  let loadedConfig;
  let writeQueue = Promise.resolve();
  let timelineId = 0;
  const rowCaches = new Map();
  const sortCaches = new WeakMap();
  let manualTable;
  let tableGeneration;
  const tableJobs = new Map();
  let transfer;

  function lookupRows({ tableId, runId, round }) {
    if (tableId !== undefined) return manualTable?.id === tableId ? manualTable.rows : undefined;
    return rowCaches.get(runId)?.get(round);
  }

  function clearRows(runId) {
    let removed = false;
    for (const [id, rounds] of rowCaches) {
      if (runId !== undefined && runId !== id) continue;
      for (const [round, rows] of rounds) {
        // Retain the current round while the run owns it; prior rounds are history.
        if (active?.id === id && active.round === round) continue;
        rounds.delete(round);
        removed = true;
        sortCaches.delete(rows);
        // A saving export owns its rows until the atomic write finishes.
        if (transfer?.rows === rows) transfer.cancel();
      }
      if (!rounds.size) rowCaches.delete(id);
    }
    return removed;
  }

  async function generateTable(payload) {
    const { seed0, seed1, adv = 0, measuredAt, range, targets = [] } = payload;
    const config = normalizeConfig({ ...defaultConfig, range, targets });
    const wallNow = clock.wallNow();
    const seed = normalizeSeed({ seed0, seed1, adv, measuredAt }, wallNow);
    if (measuredAt !== undefined) seed.wallTime = seed.measuredAt;
    const id = randomUUID();
    tableGeneration?.cancel();
    const controller = new AbortController();
    const job = { id, kind: 'tidBuild', stage: 'running', label: '生成 TID 表', cancellable: true, cancel: () => controller.abort() };
    const release = activity?.register(job);
    tableJobs.set(id, job);
    tableGeneration = job;
    const { signal } = controller;
    job.done = (async () => {
      try {
        const rows = await generateRows(seed, config, { signal });
        signal.throwIfAborted();
        if (transfer && transfer.rows === manualTable?.rows && transfer.stage !== 'saving') transfer.cancel();
        manualTable = { id, rows };
        return { tableId: id, ...rowMetadata(rows) };
      } finally {
        if (tableGeneration === job) tableGeneration = undefined;
        tableJobs.delete(id);
        release?.();
      }
    })();
    return job.done;
  }

  async function sortRows(rows, total, sort, onlyTargets) {
    if (total > MAX_SORT_ROWS) {
      const guidance = '请按 Adv 排序、切换到仅目标，或直接导出 CSV。';
      throw Object.assign(codedError('TID_NON_ADV_SORT_CAP_EXCEEDED', `非 Adv 排序最多支持 2,000,000 条。${guidance}`),
        { limit: MAX_SORT_ROWS, viewTotal: total, guidance });
    }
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
    if (!rows) return emptyRowPage();
    const total = onlyTargets ? rowMatchCount(rows) : rows.total;
    const order = sort && sort.key !== 'adv' ? await sortRows(rows, total, sort, onlyTargets) : undefined;
    if (lookupRows(payload) !== rows) return emptyRowPage();
    const read = (start, count) => {
      count = Math.min(count, total - start);
      if (count <= 0) return [];
      if (order) return Array.from(order.subarray(start, start + count), adv => rows.read(adv, 1, false)[0]);
      if (sort?.dir === -1) return rows.read(total - start - count, count, onlyTargets).reverse();
      return rows.read(start, count, onlyTargets);
    };
    const result = { total, rows: read(offset, Math.min(limit, 1000)), ...sortMetadata(total) };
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
    return lookupRows(payload) === rows ? result : emptyRowPage();
  }

  async function transferRows(payload, parent, format) {
    const rows = lookupRows(payload);
    if (!rows) {
      const { tableId, runId, round } = payload;
      if (tableId === undefined && typeof runId === 'string' && runId && inRange(round, 0, Number.MAX_SAFE_INTEGER)) {
        return { rows: 0 };
      }
      throw new Error('没有可复制或导出的 ID 表。');
    }
    if (transfer) throw new Error('已有 ID 表正在复制或导出。');
    const { adv } = payload;
    if (adv !== undefined && !inRange(adv, 0, rows.total - 1)) throw new Error('选中的 Adv 不存在。');
    const start = adv ?? 0;
    const count = adv === undefined ? rows.total : 1;
    const controller = new AbortController();
    const id = typeof payload.operationId === 'string' && payload.operationId ? payload.operationId : randomUUID();
    const operation = { id, kind: 'export', stage: 'preparing', label: format === 'csv' ? '导出 TID 表' : '复制 TID 表',
      cancellable: true, rows, done: undefined,
      cancel: () => { if (operation.stage !== 'saving') controller.abort(); } };
    const release = activity?.register(operation);
    transfer = operation;
    const { signal } = controller;
    const cancelled = () => operation.stage !== 'saving' && (signal.aborted || closed || lookupRows(payload) !== rows);
    const announce = () => emit({ type: 'tid.table.transfer', operationId: id, stage: operation.stage, format });
    async function selectDestination() {
      let abort;
      const cancelledDialog = new Promise(resolve => {
        abort = () => resolve({ canceled: true });
        signal.addEventListener('abort', abort, { once: true });
      });
      try {
        return await Promise.race([cancelledDialog, showSaveDialog(parent, {
          defaultPath: `ID 表_${count}条.csv`, filters: [{ name: 'CSV', extensions: ['csv'] }],
        })]);
      } finally { signal.removeEventListener('abort', abort); }
    }
    async function perform() {
      const separator = format === 'csv' ? ',' : '\t';
      const header = `${TID_HEADERS.join(separator)}\r\n`;
      let destination;
      let temp;
      let handle;
      let text = header;
      try {
        if (format === 'csv') {
          const result = await selectDestination();
          if (result?.canceled || !result?.filePath || cancelled()) return { cancelled: true };
          if (activity && !activity.updateStage(id, 'saving', { cancellable: false })) return { cancelled: true };
          operation.stage = 'saving';
          operation.cancellable = false;
          announce();
          destination = path.resolve(result.filePath);
          const candidate = path.join(path.dirname(destination), `.tid-${randomUUID()}.tmp`);
          handle = await fileSystem.open(candidate, 'wx', 0o600);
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
          await fileSystem.rename(temp, destination);
          temp = undefined;
          return { path: destination, rows: count };
        }
        if (cancelled()) return { cancelled: true };
        writeClipboard(text);
        return { rows: count };
      } finally {
        try { await handle?.close(); } finally { if (temp) await fileSystem.rm(temp, { force: true }); }
      }
    }
    operation.done = Promise.resolve().then(() => cancelled() ? { cancelled: true } : perform());
    announce();
    try { return await operation.done; }
    finally {
      if (transfer === operation) transfer = undefined;
      release?.();
      operation.stage = 'finished';
      announce();
    }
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

  async function preflight(config, { run, assertCurrent = () => {} } = {}) {
    assertCurrent();
    const seedNeeded = config.start === 'script' || roundsAllowed(config.loop) > 1;
    async function checkScript(slot, path, label, required, why) {
      let readable = false;
      let detail;
      if (path) {
        try {
          const script = run && freezeTaskScript ? await freezeTaskScript(path, { signal: run.signal })
            : await getScript(path, { signal: run?.signal });
          if (run && freezeTaskScript && script) run.snapshots[slot] = script;
          assertCurrent();
          readable = typeof script?.text === 'string' ? Boolean(script.text.trim()) : Boolean(script);
          if (readable && typeof script?.text === 'string' && run) run.scriptTexts[slot] = script.text;
          if (!readable) detail = '脚本为空或不存在。';
        } catch (error) { detail = error.message; }
      }
      return check(slot, 'script', label, readable, required, why, { kind: 'pickScript', slot }, detail);
    }
    let seedConfig;
    let seedDetail;
    if (config.seedConfigId) {
      try {
        seedConfig = structuredClone(await getSeedConfig(config.seedConfigId, { signal: run?.signal }));
        assertCurrent();
        if (seedConfig && run && !seedConfig.templateUrl && seedConfig.templatePath) {
          const bytes = await fileSystem.readFile(seedConfig.templatePath, { signal: run.signal });
          assertCurrent();
          seedConfig.templateUrl = `data:image/png;base64,${Buffer.from(bytes).toString('base64')}`;
        }
      } catch (error) { seedDetail = error.message; }
    }
    assertCurrent();
    const [seedScript, namingScript] = await Promise.all([
      checkScript('tidSeed', config.scripts.seed, 'id 测种脚本', seedNeeded,
        config.start === 'script' ? '当前起点需要先运行测种脚本。' : seedNeeded ? '从第二轮起需用测种脚本重新进入捕获画面。' : '本轮直接从捕获 Seed 开始。'),
      checkScript('tidNaming', config.scripts.naming, '取名脚本', true, '到达触发帧后执行取名。'),
    ]);
    assertCurrent();
    const roi = seedConfig?.roi;
    let seedReady = seedConfig?.kind === 'tid' && Boolean(run ? seedConfig.templateUrl : seedConfig.templatePath || seedConfig.templateUrl) &&
      roi?.w >= 2 && roi?.h >= 2 && seedConfig.threshold > 0.4 && seedConfig.threshold < 1;
    if (run && seedReady) {
      try {
        const projected = prepareBlink ? await prepareBlink(seedConfig, {
          signal: run.signal, expectedGenerations: run.expectedGenerations,
        }) : { ...seedConfig, eye: seedConfig.templateUrl };
        assertCurrent();
        const blink = structuredClone(projected);
        run.blink = Object.freeze({ ...blink, roi: Object.freeze({ ...blink.roi }) });
      } catch (error) { seedReady = false; seedDetail = error.message; }
      assertCurrent();
    }
    return [
      check('targets', 'target', '目标 Display TID', config.targets.length > 0, true, '至少添加一个目标号码。', { kind: 'addTarget' }),
      check('video', 'device', '视频源', checkVideo(), true, '捕获小卡比兽的眨眼需要视频。', { kind: 'connectVideo' }),
      check('easycon', 'device', '伊机控', checkEasyCon(), true, '脚本需要伊机控发送按键。', { kind: 'connectEasyCon' }),
      check('seedConfig', 'seed', 'TID Seed 配置', seedReady, true, '需配置小卡比兽的眼睛模板、识别区域及匹配阈值。',
        { kind: 'editSeedConfig', configId: config.seedConfigId }, seedDetail),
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

  function assertGenerations(expected) {
    const current = getDeviceGenerations();
    if (expected.videoGeneration !== current.videoGeneration) throw codedError(LOST, '原视频源已断开或切换。');
    if (expected.controllerGeneration !== current.controllerGeneration) throw codedError(LOST, '伊机控连接已断开或切换。');
  }

  function live(run) {
    run.signal.throwIfAborted();
    assertGenerations(run.expectedGenerations);
    if (!checkVideo()) throw codedError(LOST, '视频源已断开，本次 TID 运行已停止。');
    if (!checkEasyCon()) throw codedError(LOST, '伊机控已断开，本次 TID 运行已停止。');
  }

  function recordNeutral(run, receipt) {
    if (!receipt) return;
    const previous = run.controllerNeutral;
    if (previous?.status === 'failed' && receipt.status === 'failed' && receipt.reason && previous.reason !== receipt.reason) {
      run.controllerNeutral = { ...previous, cleanupError: receipt.reason };
    } else run.controllerNeutral = mergeNeutral(previous, receipt);
    run.roundNeutral = mergeNeutral(run.roundNeutral, receipt);
    if (receipt.status === 'failed' || receipt.status === 'unconfirmed') {
      note(run, 'warn', [receipt.reason, receipt.guidance].filter(Boolean).join(' ') || '控制器中性状态未确认。');
    }
  }

  async function performInput(run, operation, options = {}) {
    live(run);
    const onNeutral = receipt => recordNeutral(run, receipt);
    const args = { ...context(run), signal: run.signal, expectedGenerations: { ...run.expectedGenerations },
      expectedControllerGeneration: run.expectedGenerations.controllerGeneration, onNeutral, ...options };
    run.pendingInputs++;
    try {
      const result = await operation(args);
      if (result?.controllerNeutral && result.controllerNeutral !== run.controllerNeutral) onNeutral(result.controllerNeutral);
      live(run);
      if (run.roundNeutral?.status === 'failed') {
        throw codedError('CONTROLLER_RELEASE_FAILED', run.roundNeutral.reason ?? '控制器中性释放失败。');
      }
      return result;
    } catch (error) {
      if (error.controllerNeutral && error.controllerNeutral !== run.controllerNeutral) onNeutral(error.controllerNeutral);
      throw error;
    } finally { run.pendingInputs--; }
  }

  function stopRequested(run, code, title, detail) {
    if (run.stop || run.finished) return;
    run.stop = { code, title, detail, phase: run.phase };
    emit({ type: 'run.stopping', ...context(run), by: code === 'user' ? 'user' : 'system' });
    phase(run, 'stopping', '正在停止');
    run.abort.abort(codedError(code, detail));
  }

  function stop(runId) {
    if (runId && typeof runId === 'object') runId = runId.runId;
    const run = active?.id === runId ? active : starting?.id === runId ? starting : undefined;
    if (!run) return;
    stopRequested(run, 'user', '已停止自动 TID', '玩家主动停止了本次运行。');
    return run.done ?? run.ready?.catch(() => {});
  }

  function beginRound(run) {
    run.round++;
    run.phase = 'idle';
    run.target = undefined;
    run.triggerAdv = undefined;
    run.currentAdv = undefined;
    run.roundNeutral = { status: 'notNeeded' };
    run.summary = { ...context(run), startedAt: clock.wallNow(), kind: 'tid', outcome: 'running',
      candidateCount: 0, warnings: [], researchCount: 0,
      captureAttempts: 0, captureRetries: run.config.captureRetries, controllerNeutral: run.roundNeutral,
      frozen: { delay: run.config.delay, strategy: 'fixed', species: 0, scriptWaitFrames: 0 } };
    emit({ type: 'round.started', summary: structuredClone(run.summary) });
  }

  function endRound(run, outcome, warning) {
    if (run.summary?.outcome !== 'running') return;
    const warnings = warning ? [...run.summary.warnings, warning] : run.summary.warnings;
    updateRound(run, { outcome, warnings, endedAt: clock.wallNow(), controllerNeutral: run.roundNeutral });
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
      await performInput(run, args => runScript(run.config.scripts.naming, args), {
        kind: 'naming', text: run.scriptTexts.tidNaming, snapshot: run.snapshots.tidNaming, beforeStart,
      });
      live(run);
      if (actualAdv === undefined) throw new Error('取名脚本未确认触发帧。');
      namingResult(run, 'done', actualAdv, run.waitedMs);
      note(run, 'result', `目标 Display TID ${formatDisplayTid(run.target.display)} 的取名脚本执行完毕。`);
      return { outcome: 'named', code: 'completed', title: '取名脚本已执行完毕', detail: '请在游戏中确认训练家卡片上的 ID。' };
    } catch (error) {
      if (run.signal.aborted || error.code === LOST) throw error;
      if (error.code === LATE) {
        namingResult(run, 'skippedLate', run.currentAdv, waited());
        return { outcome: 'missedTrigger', code: 'missedTrigger', title: '已错过取名触发帧', detail: error.message };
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
        await performInput(run, recoverZoom);
        live(run);
      }
      await performInput(run, args => runScript(config.scripts.seed, args), {
        kind: 'seed', text: run.scriptTexts.tidSeed, snapshot: run.snapshots.tidSeed, beforeStart: () => live(run),
      });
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
    for (let attempt = 1; attempt <= config.captureRetries + 1; attempt++) {
      live(run);
      updateRound(run, { captureAttempts: attempt });
      try {
        onProgress(0);
        const captured = await performInput(run, args => captureSeed(config.seedConfigId, args), {
          onProgress, blink: run.blink, captureAttempt: attempt,
        });
        const now = clock.now();
        seed = normalizeSeed(captured, now);
        seed.wallTime = clock.wallNow() - (now - seed.measuredAt);
        break;
      } catch (error) {
        if ([LOST, 'CONTROLLER_LOST', 'CONTROLLER_RELEASE_FAILED'].includes(error.code) || signal.aborted) throw error;
        live(run);
        const detail = `TID/SID 测种失败（第 ${attempt} 次）：${error.message}`;
        if (attempt > config.captureRetries) {
          return { outcome: 'captureExhausted', code: 'captureExhausted', title: 'TID/SID 测种次数已耗尽', detail };
        }
        note(run, 'warn', detail);
      }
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
      return { outcome: 'missedTrigger', code: 'missedTrigger', title: '已错过取名触发帧',
        detail: `触发帧 ${run.triggerAdv} 早于测种起点 Adv ${seed.adv}。` };
    }
    const elapsedMs = run.triggerAdv === target.adv ? target.elapsedMs : rows.read(run.triggerAdv, 1, false)[0].elapsedMs;
    return waitAndName(run, seed, elapsedMs);
  }

  async function execute(run) {
    let result;
    try {
      while (run.round < roundsAllowed(run.config.loop)) {
        live(run);
        beginRound(run);
        run.waitedMs = undefined;
        result = await runRound(run);
        run.signal.throwIfAborted();
        const warning = ['named', 'noCandidate'].includes(result.outcome) ? undefined : result.detail;
        if (warning) note(run, 'warn', warning);
        else if (result.outcome === 'noCandidate') note(run, 'result', result.detail);
        endRound(run, result.outcome, warning);
        if (result.outcome === 'named') break;
      }
    } catch (error) {
      if (!run.stop) {
        const deviceLost = [LOST, 'CONTROLLER_LOST'].includes(error.code);
        if (deviceLost && !checkEasyCon()) recordLostController(run, error.message);
        result = { outcome: deviceLost ? 'deviceLost' : 'scriptError', code: deviceLost ? 'deviceLost' : 'scriptError',
          title: deviceLost ? '设备连接已中断' : '自动 TID 执行失败', detail: error.message };
        note(run, 'error', result.detail);
      }
    } finally {
      if (!run.stop) stopRequested(run, result.code, result.title, result.detail);
      await closeSnapshots(run);
      const evidence = [];
      if (run.target) {
        evidence.push({ label: '目标 Display TID', value: formatDisplayTid(run.target.display) });
        evidence.push({ label: '目标 Adv', value: String(run.target.adv) });
        evidence.push({ label: '触发 Adv', value: String(run.triggerAdv) });
      }
      if (run.currentAdv !== undefined) evidence.push({ label: '实际 Adv', value: String(run.currentAdv) });
      const { code, title, detail, phase: stopPhase } = run.stop;
      const outcome = code === 'user' ? 'userStopped' : code === 'deviceLost' ? 'deviceLost' : result?.outcome ?? 'scriptError';
      const report = { ...context(run), kind: 'tid', phase: stopPhase, code, outcome, title, detail, evidence, candidateIds: [],
        inputsStopped: run.signal.aborted && run.pendingInputs === 0, controllerNeutral: run.controllerNeutral, framePreserved: false,
        suggestions: [{ label: '查看本轮记录', action: { kind: 'openRecord' } }] };
      endRound(run, outcome);
      emit({ type: 'progress.clear', ...context(run) });
      run.finished = true;
      try { run.release(); }
      finally {
        if (active === run) active = undefined;
        emit({ type: 'run.stopped', report });
      }
    }
  }

  async function closeSnapshots(run) {
    const cleanup = await Promise.allSettled(Object.values(run.snapshots).map(snapshot => snapshot.close()));
    for (const item of cleanup) {
      if (item.status === 'rejected') note(run, 'warn', `任务脚本快照清理失败：${item.reason.message}`);
    }
  }

  function start(config, { runId, expectedGenerations = getDeviceGenerations(), abortController = new AbortController(), validateRuntime } = {}) {
    if (closed || active || starting) throw new Error('已有任务正在运行，或 TID 服务已关闭。');
    const id = runId ?? `TID-${randomUUID()}`;
    const releaseRun = acquireRun(id, 'tid');
    const abort = abortController;
    const startedAt = clock.wallNow();
    const run = { id, config, scriptTexts: {}, snapshots: {}, abort, signal: abort.signal, round: 0, phase: 'preparing',
      expectedGenerations: { ...expectedGenerations }, controllerNeutral: { status: 'notNeeded' }, pendingInputs: 0 };
    try {
      const releaseActivity = activity?.register({ id, kind: 'prepare', stage: 'preparing', label: '准备自动 TID',
        cancellable: true, cancel: () => stop(id) });
      run.release = () => { releaseActivity?.(); releaseRun(); };
    } catch (error) { releaseRun(); throw error; }
    starting = run;
    const assertCurrent = () => { run.signal.throwIfAborted(); assertGenerations(run.expectedGenerations); };
    run.ready = Promise.resolve().then(async () => {
      assertCurrent();
      if (validateRuntime) await validateRuntime(run.signal);
      assertCurrent();
      const items = await preflight(config, { run, assertCurrent });
      assertCurrent();
      const missing = items.filter(item => item.required && item.status === 'missing');
      if (missing.length) throw new Error(`启动条件未满足：${missing.map(item => item.label).join('、')}。`);
      live(run);
      if (closed || (activity && !activity.canAccept())) throw new Error('桌面应用正在关闭。');
      active = run;
      run.phase = 'idle';
      run.done = Promise.resolve().then(() => execute(run));
      activity?.updateStage(id, 'running', { kind: 'run', label: '自动 TID', done: run.done });
      emit({ type: 'run.started', runId: id, kind: 'tid', startPoint: config.start, loop: { ...config.loop }, startedAt });
      return { runId: id };
    }).catch(async error => {
      await closeSnapshots(run);
      if (starting === run) starting = undefined;
      run.release();
      const code = run.stop?.code ?? (error.code === LOST ? 'deviceLost' : abort.signal.aborted ? 'user' : 'scriptError');
      const outcome = code === 'user' ? 'userStopped' : code;
      emit({ type: 'run.stopped', report: { ...context(run), kind: 'tid', phase: 'preparing', code, outcome,
        title: run.stop?.title ?? '未能启动自动 TID', detail: run.stop?.detail ?? error.message,
        inputsStopped: run.pendingInputs === 0, controllerNeutral: run.controllerNeutral, evidence: [], candidateIds: [], suggestions: [] } });
      throw error;
    }).finally(() => { if (starting === run) starting = undefined; });
    emit({ type: 'run.preparing', runId: id, kind: 'tid', startPoint: config.start, loop: { ...config.loop }, startedAt,
      deviceGeneration: { ...run.expectedGenerations } });
    return run.ready;
  }

  async function request(command, payload = {}, parent) {
    if (closed && !['task.stop', 'tid.table.cancelTransfer', 'tid.table.cancelGeneration'].includes(command)) {
      throw new Error('TID 服务已关闭。');
    }
    switch (command) {
      case 'tid.getConfig': return getConfig();
      case 'tid.saveConfig': return saveConfig(payload.config);
      case 'tid.preflight': {
        const { requestId, configRevision, deviceGeneration = getDeviceGenerations() } = payload;
        const assertCurrent = () => assertGenerations(deviceGeneration);
        const items = await preflight(normalizeConfig(payload.config), { assertCurrent });
        const metadata = requestId === undefined ? {} : { requestId, configRevision, deviceGeneration };
        emit({ type: 'preflight', task: 'tid', items, ...metadata });
        return requestId === undefined ? items : { items, ...metadata };
      }
      case 'tid.start': return start(normalizeConfig(payload.config), payload);
      case 'tid.rows': return queryRows(payload);
      case 'tid.table.generate': return generateTable(payload);
      case 'tid.table.cancelGeneration': return void tableGeneration?.cancel();
      case 'tid.table.copy': return transferRows(payload, parent, 'txt');
      case 'tid.table.export': return transferRows(payload, parent, 'csv');
      case 'tid.table.cancelTransfer': {
        if (transfer && (payload.operationId === undefined || payload.operationId === transfer.id)) transfer.cancel();
        return;
      }
      case 'task.stop': return stop(payload.runId);
      default: throw new Error('未知的 TID 命令。');
    }
  }

  function recordLostController(run, detail) {
    recordNeutral(run, neutralReceipt(undefined, { error: codedError('CONTROLLER_LOST', detail),
      connectionGeneration: run.expectedGenerations.controllerGeneration }));
  }

  function getBusyActivities() {
    const run = active ?? starting;
    return [...(run ? [{ id: run.id, kind: active ? 'run' : 'prepare', label: '自动 TID',
      stage: active ? 'running' : 'preparing', cancellable: true }] : []),
    ...tableJobs.values(), ...(transfer ? [transfer] : [])].map(({ id, kind, label, stage, cancellable }) => ({ id, kind, label, stage, cancellable }));
  }

  let closing;
  function shutdown() {
    if (closing) return closing;
    closed = true;
    const run = active ?? starting;
    const jobs = [...tableJobs.values()];
    for (const job of jobs) job.cancel();
    const operation = transfer;
    operation?.cancel();
    closing = Promise.allSettled([run && stop(run.id), writeQueue, ...jobs.map(job => job.done), operation?.done]).then(() => {});
    return closing;
  }

  return {
    request, stop, getBusyActivities, shutdown, close: shutdown, clearRows,
    ownsRun: runId => typeof runId === 'string' && (active?.id === runId || starting?.id === runId),
    onDeviceLost(role, reason) {
      const run = active ?? starting;
      if (!run || !['video', 'controller', 'easycon'].includes(role)) return;
      const detail = String(reason?.message || reason || '设备连接已中断。');
      if (role !== 'video' && active === run) recordLostController(run, detail);
      stopRequested(run, 'deviceLost', '设备连接已中断', detail);
      return run.done ?? run.ready?.catch(() => {});
    },
  };
}

module.exports = { createTidService, formatDisplayTid, generateRows };
