const { randomUUID } = require('node:crypto');
const { open, rename, unlink } = require('node:fs/promises');
const path = require('node:path');
const { setImmediate: yieldNow } = require('node:timers/promises');
const { targets, natures, characteristics } = require('./static-data/pokefinder-bdsp.json');

const BATCH_SIZE = 4096;
const MAX_RESULTS = 5_000_000;
const MAX_GROUPS = 32;
const MAX_PAGE = 1000;
const PROGRESS_MS = 100;
const SHINY = ['none', 'star', 'square'];
const GENDER = ['male', 'female', 'genderless'];
const TARGET_BY_ID = new Map(targets.map(target => [target.speciesId, target]));
const CHARACTERISTIC_ID = new Map(characteristics.map((text, id) => [text, id]));
// Compatible spellings from the preview's existing filter vocabulary. Shared
// spellings retain their PokeFinder meaning, including 有一点点固执 (29).
for (const [text, id] of Object.entries({
  '喜欢跑步': 15, '冒失': 17, '有点轻浮': 18, '非常讲究': 24,
  '意志坚强': 25, '讨厌输': 27, '有一点点爱逞强': 28, '很爱面子': 29,
})) CHARACTERISTIC_ID.set(text, id);

function object(value, label) {
  if (!value || typeof value !== 'object' || Array.isArray(value)) throw new Error(`${label}无效。`);
  return value;
}

function integer(value, min, max, label) {
  if (!Number.isInteger(value) || value < min || value > max) throw new Error(`${label}必须在 ${min}–${max} 之间。`);
  return value;
}

function seed(value, label) {
  if (typeof value !== 'string' || !/^[0-9a-f]{1,16}$/i.test(value)) throw new Error(`${label}必须为 1–16 位十六进制数。`);
  return value.toUpperCase();
}

function option(value, options, label) {
  if (typeof value !== 'string' || !Object.hasOwn(options, value)) throw new Error(`${label}选项无效。`);
  return options[value];
}

function positions(values, indexOf, length, label) {
  if (!Array.isArray(values) || values.length > length) throw new Error(`${label}列表无效。`);
  if (values.length === 0) return undefined;
  const matched = Array(length).fill(false);
  for (const entry of values) {
    const index = indexOf(entry);
    if (index === undefined || index < 0) throw new Error(`${label}选项无效。`);
    matched[index] = true;
  }
  return matched;
}

function bounds(source, count, min, max, label, allowNull = false) {
  if (source === undefined) return undefined;
  if (!Array.isArray(source) || source.length !== count) throw new Error(`${label}需要 ${count} 项。`);
  return Array.from(source, value => value === null && allowNull ? null : integer(value, min, max, label));
}

function interval(source, label) {
  const result = bounds(source, 2, 0, 255, label);
  if (result && result[0] > result[1]) throw new Error(`${label}下限不能大于上限。`);
  return result;
}

function validateLimits(min, max, label) {
  for (let i = 0; i < 6; i++) {
    if (min?.[i] != null && max?.[i] != null && min[i] > max[i]) throw new Error(`${label}下限不能大于上限。`);
  }
}

function prepareFilter(filter) {
  const f = object(filter, '筛选条件');
  const shiny = option(f.shiny ?? 'any', { any: 255, none: 0, star: 1, square: 2, either: 3 }, '异色');
  const ability = f.ability === undefined || f.ability === 'any' ? 255 : integer(f.ability, 0, 2, '特性');
  const gender = option(f.gender ?? 'any', { any: 255, male: 0, female: 1, genderless: 2 }, '性别');
  const natureSet = positions(f.natures ?? [], value => natures.indexOf(value), natures.length, '性格');
  const configuredCharacteristics = Array.isArray(f.characteristicIds) && !f.characteristicIds.length
    ? (f.characteristics ?? []) : (f.characteristicIds ?? f.characteristics ?? []);
  const characteristicSet = positions(configuredCharacteristics, value => {
    if (Number.isInteger(value)) return value < characteristics.length ? value : undefined;
    return CHARACTERISTIC_ID.get(value);
  }, characteristics.length, '个性');
  const ivMin = bounds(f.ivMin, 6, 0, 31, '个体值下限');
  const ivMax = bounds(f.ivMax, 6, 0, 31, '个体值上限');
  const statMin = bounds(f.statMin, 6, 1, 999, '能力值下限', true);
  const statMax = bounds(f.statMax, 6, 1, 999, '能力值上限', true);
  const height = interval(f.height, '身高');
  const weight = interval(f.weight, '体重');
  validateLimits(ivMin, ivMax, '个体值');
  validateLimits(statMin, statMax, '能力值');
  return {
    // Native filtering saves the IPC transfer for rows failing the common filter.
    native: {
      // The native shiny bitmask cannot select non-shiny; apply it after transfer.
      shiny: shiny === 0 ? 255 : shiny, ability, gender, natures: natureSet, ivMin, ivMax,
      heightMin: height?.[0], heightMax: height?.[1], weightMin: weight?.[0], weightMax: weight?.[1],
    },
    post(row) {
      if (shiny === 0 && row.shiny !== 0) return false;
      if (characteristicSet && !characteristicSet[row.characteristic]) return false;
      if (statMin || statMax) {
        for (let i = 0; i < 6; i++) {
          if (statMin?.[i] != null && row.stats[i] < statMin[i]) return false;
          if (statMax?.[i] != null && row.stats[i] > statMax[i]) return false;
        }
      }
      return true;
    },
    matches(row) {
      if (shiny !== 255 && shiny !== 0 && !(shiny & row.shiny)) return false;
      if (ability !== 255 && ability !== row.ability) return false;
      if (gender !== 255 && gender !== row.gender) return false;
      if (natureSet && !natureSet[row.nature]) return false;
      if (height && (row.height < height[0] || row.height > height[1])) return false;
      if (weight && (row.weight < weight[0] || row.weight > weight[1])) return false;
      if (ivMin || ivMax) {
        for (let i = 0; i < 6; i++) {
          if (ivMin && row.ivs[i] < ivMin[i]) return false;
          if (ivMax && row.ivs[i] > ivMax[i]) return false;
        }
      }
      return this.post(row);
    },
  };
}

function prepareQuery(query) {
  const q = object(query, '定点查询');
  const seed0 = seed(q.seed0, 'Seed 0');
  const seed1 = seed(q.seed1, 'Seed 1');
  if (!/[1-9A-F]/.test(seed0 + seed1)) throw new Error('Seed 0 与 Seed 1 不能同时为 0。');
  const initialAdvances = integer(q.initialAdv, 0, 10_000_000, '初始帧');
  const extraAdvances = integer(q.extraAdv, 0, 1_000_000_000, '追加帧');
  const offset = integer(q.offset, 0, 1_000_000, 'Offset');
  const target = TARGET_BY_ID.get(q.species);
  if (!target) throw new Error('定点目标不存在。');
  let lead;
  if (q.lead === 'synchronize') {
    lead = integer(natures.indexOf(q.syncNature), 0, 24, '同步性格编号');
  } else if (q.lead === 'cuteCharm') {
    lead = option(q.leadGender ?? 'female', { female: 25, male: 26 }, '迷人之躯队首性别');
  } else {
    lead = option(q.lead, { none: 255 }, '队首');
  }
  let pid;
  if (q.pid !== undefined) {
    pid = typeof q.pid === 'string' ? q.pid.trim().toUpperCase() : '';
    if (!/^[0-9A-F]{8}$/.test(pid)) throw new Error('精确 PID 必须为 8 位十六进制字符。');
  }
  const inputProfile = q.profile === undefined ? {} : object(q.profile, '定点查询资料');
  const version = inputProfile.version === undefined ? (target.version === 'SP' ? 'SP' : 'BD') : inputProfile.version;
  if (version !== 'BD' && version !== 'SP') throw new Error('游戏版本必须为 BD 或 SP。');
  if ((target.version === 'BD' || target.version === 'SP') && target.version !== version) throw new Error('当前游戏版本不包含该定点目标。');
  const profile = { version,
    tid: integer(inputProfile.tid === undefined ? 12345 : inputProfile.tid, 0, 65_535, 'TID'),
    sid: integer(inputProfile.sid === undefined ? 54321 : inputProfile.sid, 0, 65_535, 'SID') };
  const appliedProfile = Object.freeze({ ...profile, ...(pid !== undefined && { pid }) });
  const filter = prepareFilter(q.filter ?? {});
  const groups = q.groups ?? [];
  if (!Array.isArray(groups) || groups.length > MAX_GROUPS) throw new Error(`筛选条件组最多 ${MAX_GROUPS} 组。`);
  return {
    target, initialAdvances, range: extraAdvances + 1, filter, groups: Array.from(groups, prepareFilter), appliedProfile, pid: pid === undefined ? undefined : Number.parseInt(pid, 16),
    native: {
      seed0, seed1, offset, lead, target: target.speciesKey, filter: filter.native,
      profile,
    },
  };
}

// PokeFinder numbers characteristics in HP/Atk/Def/Spe/SpA/SpD order.
// The frozen strings have that same order. Native IVs/stat arrays already
// use the public HP/Atk/Def/SpA/SpD/Spe order.
const ivAt = (packed, i) => (packed >>> ((5 - i) * 5)) & 31;
const hex32 = value => value.toString(16).toUpperCase().padStart(8, '0');
const WORDS = 8;
const packStats = (stats, start) => stats[start] | (stats[start + 1] << 10) | (stats[start + 2] << 20);

class Results {
  constructor(species) {
    this.species = species;
    this.blocks = [];
    this.size = 0;
  }

  push(row, groups) {
    const offset = (this.size % BATCH_SIZE) * WORDS;
    if (offset === 0) this.blocks.push(new Uint32Array(BATCH_SIZE * WORDS));
    const block = this.blocks[this.blocks.length - 1];
    let ivs = 0;
    for (const iv of row.ivs) ivs = (ivs << 5) | iv;
    block[offset] = row.advances;
    block[offset + 1] = Number.parseInt(row.ec, 16);
    block[offset + 2] = Number.parseInt(row.pid, 16);
    block[offset + 3] = ivs;
    block[offset + 4] = row.nature | (row.characteristic << 5) | (row.shiny << 10)
      | (row.ability << 12) | (row.gender << 14) | (row.height << 16) | (row.weight << 24);
    block[offset + 5] = groups;
    block[offset + 6] = packStats(row.stats, 0);
    block[offset + 7] = packStats(row.stats, 3);
    this.size++;
  }

  word(index, field) {
    return this.blocks[Math.floor(index / BATCH_SIZE)][(index % BATCH_SIZE) * WORDS + field];
  }

  stat(index, stat) {
    return (this.word(index, stat < 3 ? 6 : 7) >>> ((stat % 3) * 10)) & 1023;
  }

  at(index) {
    const traits = this.word(index, 4);
    const packed = this.word(index, 3);
    const result = {
      adv: this.word(index, 0), species: this.species, shiny: SHINY[(traits >>> 10) & 3],
      nature: natures[traits & 31], characteristic: characteristics[(traits >>> 5) & 31],
      ivs: Array.from({ length: 6 }, (_, i) => ivAt(packed, i)), ability: (traits >>> 12) & 3,
      gender: GENDER[(traits >>> 14) & 3], ec: hex32(this.word(index, 1)), pid: hex32(this.word(index, 2)),
      height: (traits >>> 16) & 255, weight: traits >>> 24,
      stats: Array.from({ length: 6 }, (_, i) => this.stat(index, i)),
    };
    const groups = this.word(index, 5);
    if (groups) {
      result.matchedGroups = [];
      for (let i = 0; i < MAX_GROUPS; i++) if ((groups >>> i) & 1) result.matchedGroups.push(i);
    }
    return result;
  }
}

const collator = new Intl.Collator('zh');
function textRanks(labels) {
  const indices = labels.map((_, i) => i).sort((a, b) => collator.compare(labels[a], labels[b]));
  const ranks = [];
  for (const [rank, index] of indices.entries()) ranks[index] = rank;
  return ranks;
}
const NATURE_RANK = textRanks(natures);
const CHARACTERISTIC_RANK = textRanks(characteristics);
const GENDER_RANK = textRanks(GENDER);
const SORT_KEYS = {
  adv: [1, (data, i) => data.word(i, 0)],
  species: [1, () => 0],
  shiny: [1, (data, i) => (data.word(i, 4) >>> 10) & 3],
  nature: [1, (data, i) => NATURE_RANK[data.word(i, 4) & 31]],
  characteristic: [1, (data, i) => CHARACTERISTIC_RANK[(data.word(i, 4) >>> 5) & 31]],
  ability: [1, (data, i) => (data.word(i, 4) >>> 12) & 3],
  gender: [1, (data, i) => GENDER_RANK[(data.word(i, 4) >>> 14) & 3]],
  height: [1, (data, i) => (data.word(i, 4) >>> 16) & 255],
  weight: [1, (data, i) => data.word(i, 4) >>> 24],
  ec: [4, (data, i) => data.word(i, 1)],
  pid: [4, (data, i) => data.word(i, 2)],
  ivs: [4, (data, i) => data.word(i, 3)],
  ivsum: [1, (data, i) => {
    const packed = data.word(i, 3);
    let sum = 0;
    for (let j = 0; j < 6; j++) sum += ivAt(packed, j);
    return sum;
  }],
};
for (let i = 0; i < 6; i++) {
  SORT_KEYS[`iv${i}`] = [1, (data, row) => ivAt(data.word(row, 3), i)];
  SORT_KEYS[`stat${i}`] = [2, (data, row) => data.stat(row, i)];
}

// Stable radix sorting preserves ascending Adv for ties in both directions.
// Yield during large sorts so cancellation and the desktop stay responsive.
const YIELD_EVERY = 65_536;
async function buildIndex(data, sort, isCurrent) {
  const [bytes, keyOf] = SORT_KEYS[sort.key];
  const mask = sort.dir === -1 ? 255 : 0;
  let order = new Uint32Array(data.size);
  let next = bytes > 1 ? new Uint32Array(data.size) : undefined;
  for (let shift = 0; shift < bytes * 8; shift += 8) {
    const counts = new Uint32Array(256);
    for (let start = 0; start < data.size; start += YIELD_EVERY) {
      const end = Math.min(data.size, start + YIELD_EVERY);
      for (let i = start; i < end; i++) counts[((keyOf(data, i) >>> shift) & 255) ^ mask]++;
      if (end < data.size) await yieldNow();
      if (!isCurrent()) return undefined;
    }
    let position = 0;
    for (let key = 0; key < counts.length; key++) {
      const count = counts[key];
      counts[key] = position;
      position += count;
    }
    const output = shift === 0 ? order : next;
    for (let start = 0; start < data.size; start += YIELD_EVERY) {
      const end = Math.min(data.size, start + YIELD_EVERY);
      for (let i = start; i < end; i++) {
        const index = shift === 0 ? i : order[i];
        output[counts[((keyOf(data, index) >>> shift) & 255) ^ mask]++] = index;
      }
      if (end < data.size) await yieldNow();
      if (!isCurrent()) return undefined;
    }
    if (shift > 0) [order, next] = [output, order];
  }
  return order;
}

const EXPORT_HEADERS = ['Adv', '异色', '性格', '个性', 'HP', '攻击', '防御', '特攻', '特防', '速度', '特性', '性别', 'EC', 'PID', '身高', '体重', 'Game Version', 'Trainer TID', 'Trainer SID', 'Exact PID'];

function exportRow(row, separator, { version, tid, sid, pid }) {
  const profile = [version, tid, sid, pid ?? ''];
  if (!row) return [...new Array(EXPORT_HEADERS.length - profile.length).fill(''), ...profile].join(separator);
  const shiny = { none: '', star: '星闪', square: '方闪' }[row.shiny];
  const gender = { male: '♂', female: '♀', genderless: '-' }[row.gender];
  const fields = [row.adv, shiny, row.nature, row.characteristic, ...row.ivs, row.ability, gender, row.ec, row.pid, row.height, row.weight, ...profile];
  if (separator === ',') return fields.map(value => /[",\r\n]/.test(value) ? `"${String(value).replaceAll('"', '""')}"` : value).join(separator);
  return fields.join(separator);
}

function normalizePreset(value) {
  const { name, filter, groups } = object(value, '筛选方案');
  const label = typeof name === 'string' ? name.trim() : '';
  if (!label || label.length > 80) throw new Error('筛选方案名称需为 1–80 个字符。');
  prepareFilter(filter);
  if (groups !== undefined) {
    if (!Array.isArray(groups) || groups.length > MAX_GROUPS) throw new Error(`筛选条件组最多 ${MAX_GROUPS} 组。`);
    groups.forEach(prepareFilter);
  }
  return structuredClone({ name: label, filter, ...(groups !== undefined && { groups }) });
}

function createStaticJobs({ createClient, emit, showSaveDialog, writeClipboard,
  loadPresets = () => undefined, persistPresets = () => {} }) {
  let activeJob;
  let lastCompletedJob;
  let closed = false;
  let saving;
  let copying;
  let loadedPresets;
  let presetQueue = Promise.resolve();
  const closingClients = new Set();
  const sorting = new Set();

  function ensurePresets() {
    loadedPresets ??= Promise.resolve().then(loadPresets).then(value => {
      if (value === undefined || value === null) return [];
      if (!Array.isArray(value) || value.length > 100) throw new Error('保存的筛选方案无效。');
      return value.map(normalizePreset);
    }).catch(error => {
      loadedPresets = undefined;
      throw error;
    });
    return loadedPresets;
  }

  async function getPresets() {
    await presetQueue;
    return structuredClone(await ensurePresets());
  }

  function updatePresets(update) {
    const writing = presetQueue.then(async () => {
      const next = update(await ensurePresets());
      await persistPresets(structuredClone(next));
      loadedPresets = Promise.resolve(next);
      return structuredClone(next);
    });
    presetQueue = writing.catch(() => {});
    return writing;
  }

  function savePreset(payload) {
    const preset = normalizePreset(payload);
    return updatePresets(previous => {
      const index = previous.findIndex(entry => entry.name === preset.name);
      if (index === -1 && previous.length >= 100) throw new Error('最多保留 100 个筛选方案。');
      const next = previous.slice();
      if (index === -1) next.push(preset);
      else next[index] = preset;
      return next;
    });
  }

  function deletePreset({ name }) {
    if (typeof name !== 'string' || !name.trim()) throw new Error('筛选方案名称无效。');
    return updatePresets(previous => previous.filter(entry => entry.name !== name.trim()));
  }

  function progress(job, fields = {}) {
    if (closed) return;
    emit({
      type: 'static.progress', jobId: job.id, scanned: job.scanned, range: job.query.range,
      matched: job.data?.size ?? 0, done: job.status !== 'running',
      ...fields,
    });
  }

  function dispose(job, terminate = false) {
    const client = job.client;
    if (!client) return;
    job.client = undefined;
    if (terminate) {
      try { client.terminate(); } catch { /* Continue closing this job's client. */ }
    }
    const closing = Promise.resolve().then(() => client.close()).catch(() => {});
    closingClients.add(closing);
    void closing.finally(() => closingClients.delete(closing));
  }

  async function scan(job) {
    await yieldNow();
    if (job.status !== 'running' || activeJob !== job || closed) return;
    const query = job.query;
    try {
      progress(job);
      if (job.status !== 'running' || activeJob !== job || closed) return;
      job.client = createClient();
      let lastProgress = Date.now();
      for (let scanned = 0; scanned < query.range;) {
        const count = Math.min(BATCH_SIZE, query.range - scanned);
        const initialAdvances = query.initialAdvances + scanned;
        const batch = await job.client.call('static.generate', {
          ...query.native, initialAdvances, maxAdvances: count - 1,
        }, 30_000);
        if (job.status !== 'running' || activeJob !== job || closed) return;
        if (!Array.isArray(batch) || batch.length > count) throw new Error('定点生成返回的结果无效。');
        let previousAdv = initialAdvances - 1;
        for (const row of batch) {
          if (!Number.isInteger(row?.advances) || row.advances <= previousAdv || row.advances >= initialAdvances + count) {
            throw new Error('定点生成返回的推进帧无效。');
          }
          previousAdv = row.advances;
          if (query.pid !== undefined && Number.parseInt(row.pid, 16) !== query.pid) continue;
          if (!query.filter.post(row)) continue;
          let matchedGroups = 0;
          for (let i = 0; i < query.groups.length; i++) {
            if (query.groups[i].matches(row)) matchedGroups |= 1 << i;
          }
          if (query.groups.length && !matchedGroups) continue;
          if (job.data.size === MAX_RESULTS) {
            job.scanned = row.advances - query.initialAdvances + 1;
            const guidance = '请缩小搜索范围或增加筛选条件。';
            const errorDetails = { code: 'STATIC_RESULT_CAP_EXCEEDED', limit: MAX_RESULTS, guidance };
            const message = `匹配结果超过 ${MAX_RESULTS.toLocaleString('en-US')} 条，本次查询未保留结果。${guidance}`;
            throw Object.assign(new Error(message), { errorDetails });
          }
          job.data.push(row, matchedGroups);
        }
        scanned += count;
        job.scanned = scanned;
        const now = Date.now();
        if (scanned < query.range && now - lastProgress >= PROGRESS_MS) {
          lastProgress = now;
          progress(job);
          if (job.status !== 'running' || activeJob !== job || closed) return;
        }
      }
      job.status = 'done';
      lastCompletedJob = job;
      activeJob = undefined;
      progress(job, { appliedProfile: query.appliedProfile });
    } catch (error) {
      if (job.status !== 'running' || activeJob !== job || closed) return;
      job.status = 'error';
      activeJob = undefined;
      job.data = undefined;
      progress(job, { error: `PokeFinder：${error?.message ?? String(error)}`,
        ...(error.errorDetails && { errorDetails: error.errorDetails }) });
    } finally {
      dispose(job);
    }
  }

  function cancelJob(job) {
    if (job?.status !== 'running') return;
    job.status = 'cancelled';
    if (activeJob === job) activeJob = undefined;
    const matched = job.data.size;
    job.data = undefined;
    dispose(job, true);
    progress(job, { cancelled: true, matched });
  }

  function generate({ query } = {}) {
    if (closed) throw new Error('定点查询服务已关闭。');
    if (activeJob?.status === 'running') throw new Error('已有定点查询正在进行，请先取消。');
    if (closingClients.size >= 4) throw new Error('正在关闭多个定点运行时，请稍后重试。');
    const prepared = prepareQuery(query);
    cancelTransfer(saving?.id);
    cancelTransfer(copying?.id);
    const job = {
      id: randomUUID(), query: prepared, scanned: 0, status: 'running',
      data: new Results(prepared.target.speciesId),
    };
    activeJob = job;
    job.done = scan(job);
    return { jobId: job.id };
  }

  function cancel({ jobId } = {}) {
    if (activeJob?.id === jobId) cancelJob(activeJob);
    for (const operation of [saving, copying]) {
      if (operation?.job.id === jobId) cancelTransfer(operation.id);
    }
  }

  function cancelTransfer(operationId) {
    if (!operationId) return { cancelled: false };
    const operation = [saving, copying].find(item => item?.id === operationId);
    if (!operation || operation.stage !== 'preparing') return { cancelled: false };
    operation.controller.abort();
    return { cancelled: true };
  }

  function getBusyActivities() {
    const job = activeJob;
    const hasActiveJob = job && { id: job.id, kind: 'staticQuery', label: '定点查询', stage: 'running',
      cancellable: true, cancel: () => cancelJob(job), done: job.done };
    const transfers = [saving, copying].filter(operation => operation && !operation.controller.signal.aborted).map(operation => ({
      id: operation.id, kind: 'export', label: operation === saving ? '导出定点结果' : '复制定点结果', stage: operation.stage,
      cancellable: operation.stage === 'preparing', cancel: () => cancelTransfer(operation.id), done: operation.done,
    }));
    return hasActiveJob ? [hasActiveJob, ...transfers] : transfers;
  }

  async function sortedOrder(job, sort) {
    const key = `${sort.key}:${sort.dir}`;
    const isCurrent = () => lastCompletedJob === job && !closed;
    // Keep at most one cached index and one builder, including during replacement.
    while (isCurrent()) {
      if (job.index?.key === key) return job.index.order;
      if (sorting.size) {
        await Promise.all(sorting);
        continue;
      }
      job.index = undefined;
      const promise = buildIndex(job.data, sort, isCurrent).then(order => {
        if (isCurrent()) job.index = { key, order };
        return order;
      }).finally(() => sorting.delete(promise));
      sorting.add(promise);
      return promise;
    }
    return undefined;
  }

  async function page({ jobId, offset, limit, sort, findPrefix } = {}) {
    integer(offset, 0, Number.MAX_SAFE_INTEGER, '分页偏移');
    integer(limit, 0, MAX_PAGE, '分页条数');
    if (sort && (typeof sort.key !== 'string' || !Object.hasOwn(SORT_KEYS, sort.key) || (sort.dir !== 1 && sort.dir !== -1))) {
      throw new Error('定点查询排序参数无效。');
    }
    if (findPrefix !== undefined && (typeof findPrefix !== 'string' || findPrefix.length > 32)) throw new Error('查找前缀无效。');
    const job = lastCompletedJob;
    const empty = { jobId, offset, total: 0, scanned: job?.id === jobId ? job.scanned : activeJob?.id === jobId ? activeJob.scanned : 0, rows: [] };
    if (closed || job?.id !== jobId || job?.status !== 'done') return empty;
    const data = job.data;
    const order = sort && sort.key !== 'adv' && sort.key !== 'species' ? await sortedOrder(job, sort) : undefined;
    if (lastCompletedJob !== job || closed) return empty;
    const at = i => order ? order[i] : sort?.key === 'adv' && sort.dir === -1 ? data.size - 1 - i : i;
    const result = { ...empty, total: data.size, appliedProfile: job.query.appliedProfile };
    const prefix = findPrefix?.trim().toUpperCase();
    const decimalPrefix = prefix && /^(?:0|[1-9][0-9]{0,9})$/.test(prefix);
    const hexPrefix = prefix && /^[0-9A-F]{1,8}$/.test(prefix);
    if (decimalPrefix || hexPrefix) {
      const highBits = hexPrefix ? Number.parseInt(prefix, 16) : 0;
      const shift = hexPrefix ? (8 - prefix.length) * 4 : 0;
      for (let start = 0; start < data.size; start += YIELD_EVERY) {
        const end = Math.min(data.size, start + YIELD_EVERY);
        for (let i = start; i < end; i++) {
          const index = at(i);
          if ((decimalPrefix && String(data.word(index, 0)).startsWith(prefix))
            || (hexPrefix && ((data.word(index, 1) >>> shift) === highBits || (data.word(index, 2) >>> shift) === highBits))) {
            result.foundIndex = i;
            break;
          }
        }
        if (result.foundIndex !== undefined) break;
        if (end < data.size) await yieldNow();
        if (lastCompletedJob !== job || closed) return empty;
      }
    }
    for (let i = offset; i < Math.min(data.size, offset + limit); i++) result.rows.push(data.at(at(i)));
    return result;
  }

  async function writeExport(operation, destination, format) {
    const { job } = operation;
    const separator = format === 'csv' ? ',' : '\t';
    const destinationPath = path.resolve(destination);
    const temp = path.join(path.dirname(destinationPath), `.static-${randomUUID()}.tmp`);
    let file;
    let ownsTemp = false;
    try {
      file = await open(temp, 'wx', 0o600);
      ownsTemp = true;
      const data = job.data;
      await file.writeFile(`${format === 'csv' ? '\uFEFF' : ''}${EXPORT_HEADERS.join(separator)}\r\n`, 'utf8');
      if (!data.size) await file.writeFile(`${exportRow(undefined, separator, job.query.appliedProfile)}\r\n`, 'utf8');
      for (let start = 0; start < data.size; start += 1024) {
        let text = '';
        for (let i = start; i < Math.min(data.size, start + 1024); i++) text += `${exportRow(data.at(i), separator, job.query.appliedProfile)}\r\n`;
        await file.writeFile(text, 'utf8');
      }
      await file.sync();
      await file.close();
      file = undefined;
      // This rename is the commit point. The prior destination survives any
      // failure before or during it, including attempts to replace a directory.
      await rename(temp, destinationPath);
      ownsTemp = false;
      return { path: destination, rows: data.size };
    } finally {
      try { await file?.close(); } finally {
        if (ownsTemp) await unlink(temp).catch(error => { if (error.code !== 'ENOENT') throw error; });
      }
    }
  }

  async function exportResults({ jobId, format, operationId = randomUUID() } = {}, parent) {
    if (format !== 'csv' && format !== 'txt') throw new Error('导出格式无效。');
    const job = lastCompletedJob;
    if (closed || job?.id !== jobId || job?.status !== 'done') throw new Error('只有已完成的定点查询可以导出。');
    if (saving) throw new Error('已有定点结果正在导出。');
    if (typeof operationId !== 'string' || !operationId || operationId === copying?.id) throw new Error('导出标识无效。');
    const operation = { id: operationId, job, stage: 'preparing', controller: new AbortController() };
    saving = operation;
    const { signal } = operation.controller;
    let notifyCancelled;
    const cancelled = new Promise(resolve => { notifyCancelled = () => resolve({ canceled: true }); });
    signal.addEventListener('abort', notifyCancelled, { once: true });
    operation.done = (async () => {
      try {
        const dialog = showSaveDialog(parent, {
          defaultPath: `定点候选_${job.query.target.species}_${job.data.size}条.${format}`,
          filters: [{ name: format === 'csv' ? 'CSV' : '文本', extensions: [format] }],
        });
        const result = await Promise.race([dialog, cancelled]);
        if (closed || signal.aborted || result?.canceled || !result?.filePath) return { cancelled: true };
        operation.stage = 'saving';
        return await writeExport(operation, result.filePath, format);
      } finally {
        signal.removeEventListener('abort', notifyCancelled);
        if (saving === operation) saving = undefined;
      }
    })();
    return operation.done;
  }

  async function copy({ jobId, adv, operationId = randomUUID() } = {}) {
    const job = lastCompletedJob;
    if (closed || job?.id !== jobId || job?.status !== 'done') throw new Error('只有已完成的定点查询可以复制。');
    if (copying) throw new Error('已有定点结果正在复制。');
    const data = job.data;
    let first = 0;
    let end = data.size;
    if (adv !== undefined) {
      integer(adv, 0, Number.MAX_SAFE_INTEGER, '选中帧');
      let low = 0;
      let high = end;
      while (low < high) {
        const middle = Math.floor((low + high) / 2);
        if (data.word(middle, 0) < adv) low = middle + 1;
        else high = middle;
      }
      if (low === end || data.word(low, 0) !== adv) throw new Error('选中的 Adv 不存在。');
      first = low;
      end = low + 1;
    }
    if (typeof operationId !== 'string' || !operationId || operationId === saving?.id) throw new Error('复制标识无效。');
    const operation = { id: operationId, job, stage: 'preparing', controller: new AbortController() };
    copying = operation;
    operation.done = (async () => {
      try {
        let text = `${EXPORT_HEADERS.join('\t')}\r\n`;
        if (!data.size) text += `${exportRow(undefined, '\t', job.query.appliedProfile)}\r\n`;
        for (let i = first; i < end; i++) {
          text += `${exportRow(data.at(i), '\t', job.query.appliedProfile)}\r\n`;
          if (text.length > 32_000_000) throw new Error('定点结果超出剪贴板容量，请使用文件导出。');
          if ((i - first + 1) % 1024 === 0) {
            await yieldNow();
            if (operation.controller.signal.aborted) return { cancelled: true };
          }
        }
        writeClipboard(text);
        return { rows: end - first };
      } finally {
        if (copying === operation) copying = undefined;
      }
    })();
    return operation.done;
  }

  async function close() {
    const job = activeJob;
    const savedOperation = saving;
    const copyOperation = copying;
    if (!closed) {
      closed = true;
      cancelTransfer(savedOperation?.id);
      cancelTransfer(copyOperation?.id);
      if (job) cancelJob(job);
      lastCompletedJob = undefined;
    }
    await Promise.allSettled([job?.done, savedOperation?.done, copyOperation?.done, ...closingClients, ...sorting, presetQueue]);
  }

  return { generate, cancel, page, export: exportResults, copy, cancelTransfer, getBusyActivities,
    getPresets, savePreset, deletePreset, close };
}

module.exports = { createStaticJobs, prepareFilter };
