const { setImmediate: yieldTurn } = require('node:timers/promises');
const { natures, characteristics } = require('../static-data/pokefinder-bdsp.json');

const BLOCK_ROWS = 4096;
const WORDS = 9;
const SOURCE = ['normal', 'sync', 'reverse'];
const SHINY = ['none', 'star', 'square'];
const GENDER = ['male', 'female', 'genderless'];
const hex = value => (typeof value === 'string' ? Number.parseInt(value, 16) : Number(value)) >>> 0;
const hexText = value => value.toString(16).toUpperCase().padStart(8, '0');
const encodeEnum = (list, value) => list.indexOf(value) + 1;

function candidateRowId({ adv, species, source = 'normal', pid, ec }, seq, snapshotId) {
  return `${snapshotId ? `${snapshotId}/` : ''}${adv}:${species}:${source}:${hexText(hex(pid))}:${hexText(hex(ec))}:${seq}`;
}

class CandidateBlockStore {
  blocks = [];
  size = 0;

  word(index, offset) {
    return this.blocks[Math.floor(index / BLOCK_ROWS)][(index % BLOCK_ROWS) * WORDS + offset];
  }

  append(row) {
    const index = this.size++;
    const rowOffset = index % BLOCK_ROWS;
    if (!rowOffset) this.blocks.push(new Uint32Array(BLOCK_ROWS * WORDS));
    const block = this.blocks.at(-1);
    const offset = rowOffset * WORDS;
    let ivs = 0;
    for (const value of row.ivs ?? []) ivs = (ivs << 5) | value;
    let groups = 0;
    for (const value of row.matchedGroups ?? []) groups |= 1 << value;
    const source = row.source ?? (row.syncSource === 'sync' ? 'sync' : 'normal');
    block[offset] = row.adv;
    block[offset + 1] = row.species;
    block[offset + 2] = hex(row.pid);
    block[offset + 3] = hex(row.ec);
    block[offset + 4] = ivs;
    block[offset + 5] = encodeEnum(natures, row.nature) | (encodeEnum(characteristics, row.characteristic) << 5)
      | (encodeEnum(SHINY, row.shiny) << 10) | (encodeEnum(GENDER, row.gender) << 12)
      | (encodeEnum(SOURCE, source) << 14) | (((row.ability ?? -1) + 1) << 16)
      | ((row.syncSource === 'sync' ? 2 : row.syncSource === 'no_sync' ? 1 : 0) << 19)
      | ((row.characteristicId !== undefined ? 1 : 0) << 21)
      | ((row.matchedGroups !== undefined ? 1 : 0) << 22)
      | ((row.height !== undefined ? 1 : 0) << 23) | ((row.weight !== undefined ? 1 : 0) << 24);
    block[offset + 6] = (row.height ?? 0) | ((row.weight ?? 0) << 8);
    block[offset + 7] = groups;
    return index;
  }

  mark(index, revision) {
    this.blocks[Math.floor(index / BLOCK_ROWS)][(index % BLOCK_ROWS) * WORDS + 8] = revision;
  }

  at(index, snapshotId, revision, lockedRowId) {
    const flags = this.word(index, 5);
    const packedIvs = this.word(index, 4);
    const packedSize = this.word(index, 6);
    const reachRevision = this.word(index, 8);
    const characteristic = ((flags >>> 5) & 31) - 1;
    const syncSource = (flags >>> 19) & 3;
    const row = {
      adv: this.word(index, 0), species: this.word(index, 1), source: SOURCE[((flags >>> 14) & 3) - 1],
      pid: hexText(this.word(index, 2)), ec: hexText(this.word(index, 3)),
      nature: natures[(flags & 31) - 1], characteristic: characteristics[characteristic],
      shiny: SHINY[((flags >>> 10) & 3) - 1], gender: GENDER[((flags >>> 12) & 3) - 1],
      ability: (((flags >>> 16) & 7) - 1), ivs: Array.from({ length: 6 }, (_, i) => (packedIvs >>> ((5 - i) * 5)) & 31),
      reachable: reachRevision > 0 && reachRevision <= revision,
      ...(syncSource && { syncSource: syncSource === 2 ? 'sync' : 'no_sync' }),
      ...(flags & (1 << 21) && { characteristicId: characteristic }),
      ...(flags & (1 << 23) && { height: packedSize & 255 }),
      ...(flags & (1 << 24) && { weight: (packedSize >>> 8) & 255 }),
    };
    if (flags & (1 << 22)) {
      const groups = this.word(index, 7);
      row.matchedGroups = [];
      for (let i = 0; i < 32; i++) if (groups & (1 << i)) row.matchedGroups.push(i);
    }
    const rowId = candidateRowId(row, index, snapshotId);
    const tags = [];
    if (row.syncSource === 'sync') tags.push('synced');
    if (rowId === lockedRowId) tags.push('locked');
    return { ...row, id: rowId, rowId, snapshotId, tags };
  }
}

function createCandidateArchive({ isRoundVisible = () => true } = {}) {
  const snapshots = new Map();
  const preparations = new Set();
  const selected = ({ runId, round, snapshotId } = {}) => {
    const candidates = snapshotId === undefined ? snapshots.values() : [snapshots.get(snapshotId)];
    return Array.from(candidates).filter(entry => entry && (runId === undefined || entry.meta.runId === runId)
      && (round === undefined || entry.meta.round === round));
  };
  const metaOf = entry => entry && structuredClone(entry.meta);
  const sourceIndex = (entry, rowId, size = entry.data.size) => {
    if (typeof rowId !== 'string') return -1;
    const index = Number(rowId.slice(rowId.lastIndexOf(':') + 1));
    if (!Number.isSafeInteger(index) || index < 0 || index >= size) return -1;
    return rowAt(entry, index).rowId === rowId ? index : -1;
  };
  const rowAt = (entry, index, revision = entry.revision, lockedRowId = entry.meta.lockedRowId) =>
    entry.data.at(index, entry.meta.snapshotId, revision, lockedRowId ?? null);

  function beginEntry(meta) {
    if (snapshots.has(meta.snapshotId)) return snapshots.get(meta.snapshotId);
    const entry = { meta: { ...structuredClone(meta), status: 'searching', rawCount: 0, reachableCount: 0 },
      data: new CandidateBlockStore(), reverse: new CandidateBlockStore(), evidence: [], revision: 0 };
    if (isRoundVisible(meta)) snapshots.set(meta.snapshotId, entry);
    return entry;
  }

  function append(entry, rows) {
    if (!entry || entry.meta.status !== 'searching') return undefined;
    const start = entry.data.size;
    for (const row of rows) {
      const index = entry.data.append(row);
      if (row.reachable === true) {
        entry.data.mark(index, ++entry.revision);
        entry.meta.reachableCount++;
      }
    }
    entry.meta.rawCount = entry.data.size;
    entry.order = undefined;
    return start;
  }

  function markReachable(entry, start, mask) {
    if (!entry || entry.meta.status !== 'searching' || !Number.isSafeInteger(start) || start < 0
      || typeof mask !== 'string' || start + mask.length > entry.data.size || /[^01]/.test(mask)) return undefined;
    const revision = ++entry.revision;
    for (let i = 0; i < mask.length; i++) {
      const position = start + i;
      if (mask[i] !== '1' || entry.data.word(position, 8)) continue;
      entry.data.mark(position, revision);
      entry.meta.reachableCount++;
    }
    return metaOf(entry);
  }

  function lock(entry, rowId) {
    if (!entry) return undefined;
    const index = sourceIndex(entry, rowId);
    if (index < 0) return undefined;
    entry.meta.lockedRowId = rowId;
    entry.meta.lockedAdv = entry.data.word(index, 0);
    return rowAt(entry, index);
  }

  function finish(entry, { status, lockedRowId } = {}) {
    if (!entry || entry.meta.status !== 'searching') return metaOf(entry);
    if (lockedRowId !== undefined) lock(entry, lockedRowId);
    entry.meta.status = status ?? 'completed';
    return metaOf(entry);
  }

  function get(snapshotId) { return metaOf(snapshots.get(snapshotId)); }
  function list(scope) { return selected(scope).map(metaOf); }

  function orderFor(entry) {
    if (entry.order) return entry.order;
    const order = Uint32Array.from({ length: entry.data.size }, (_, index) => index);
    for (let index = 1; index < order.length; index++) {
      if (entry.data.word(index - 1, 0) <= entry.data.word(index, 0)) continue;
      order.sort((a, b) => entry.data.word(a, 0) - entry.data.word(b, 0) || a - b);
      break;
    }
    entry.order = order;
    return order;
  }

  function addEvidence(entry, { rows = [], ...details }) {
    if (!entry) return undefined;
    const { snapshotId } = entry.meta;
    const first = entry.reverse.size;
    for (const row of rows) entry.reverse.append({ ...row, source: 'reverse' });
    const item = { ...structuredClone(details), snapshotId, evidenceId: `${snapshotId}:reverse:${entry.evidence.length + 1}`,
      first, count: entry.reverse.size - first };
    entry.evidence.push(item);
    return materializeEvidence(entry, item);
  }

  function materializeEvidence(entry, item) {
    const { first, count, ...details } = item;
    const rows = Array.from({ length: count }, (_, i) => evidenceRowAt(entry, item, first + i));
    return { ...structuredClone(details), rows };
  }

  function evidenceRowAt(entry, item, index) {
    const row = entry.reverse.at(index, entry.meta.snapshotId, 0);
    row.tags.push('matched');
    if (item.matchKind === 'unique') row.tags.push('unique');
    return row;
  }

  function evidence({ snapshotId, evidenceId }) {
    const entry = snapshots.get(snapshotId);
    return entry?.evidence.filter(item => evidenceId === undefined || item.evidenceId === evidenceId)
      .map(item => materializeEvidence(entry, item)) ?? [];
  }

  async function page({ snapshotId, offset = 0, limit = 100, rowId, q, signal }) {
    signal?.throwIfAborted();
    const entry = snapshots.get(snapshotId);
    if (!entry) return { total: 0, rows: [] };
    const meta = metaOf(entry);
    const revision = entry.revision;
    const at = index => rowAt(entry, index, revision, meta.lockedRowId ?? null);
    const order = orderFor(entry);
    if (rowId !== undefined) {
      const index = sourceIndex(entry, rowId);
      if (index >= 0) return { meta, total: order.length, rows: [at(index)], foundIndex: order.indexOf(index) };
      const position = typeof rowId === 'string' ? Number(rowId.slice(rowId.lastIndexOf(':') + 1)) : -1;
      if (Number.isSafeInteger(position) && position >= 0 && position < entry.reverse.size) {
        const item = entry.evidence.find(({ first, count }) => position >= first && position < first + count);
        const row = item && evidenceRowAt(entry, item, position);
        if (row?.rowId === rowId) return { meta, total: order.length, rows: [row], evidenceId: item.evidenceId };
      }
      return { meta, total: order.length, rows: [] };
    }
    const start = Number.isSafeInteger(offset) ? Math.max(0, offset) : 0;
    const count = Number.isSafeInteger(limit) ? Math.max(0, Math.min(limit, 1000)) : 100;
    const text = typeof q === 'string' ? q.trim().toLowerCase() : '';
    if (!text) return { meta, total: order.length, rows: Array.from(order.subarray(start, start + count), at) };
    const term = text.replace(/^0x/, '');
    const rows = [];
    let total = 0;
    for (let i = 0; i < order.length; i++) {
      if (i && i % BLOCK_ROWS === 0) {
        await yieldTurn(undefined, { signal });
        if (snapshots.get(snapshotId) !== entry) return { total: 0, rows: [] };
      }
      const index = order[i];
      const nature = natures[(entry.data.word(index, 5) & 31) - 1];
      const pid = hexText(entry.data.word(index, 2)).toLowerCase();
      if (String(entry.data.word(index, 0)).includes(text) || nature?.toLowerCase().includes(text) || (term && pid.includes(term))) {
        if (total >= start && rows.length < count) rows.push(at(index));
        total++;
      }
    }
    return { meta, total, rows };
  }

  function pin(scope = {}) {
    const entries = selected(scope);
    const controller = new AbortController();
    const lease = { controller, saving: false, entries: new Set(entries) };
    const views = entries.flatMap(entry => {
      const meta = metaOf(entry);
      const size = entry.data.size;
      const revision = entry.revision;
      const index = scope.rowId === undefined ? undefined : sourceIndex(entry, scope.rowId, size);
      let evidenceRow;
      if (index === -1 && typeof scope.rowId === 'string') {
        const position = Number(scope.rowId.slice(scope.rowId.lastIndexOf(':') + 1));
        const evidence = entry.evidence.find(item => position >= item.first && position < item.first + item.count);
        if (evidence) evidenceRow = evidenceRowAt(entry, evidence, position);
        if (evidenceRow?.rowId !== scope.rowId) return [];
      } else if (index === -1) return [];
      const order = scope.rowId === undefined ? orderFor(entry) : undefined;
      const evidenceCount = entry.evidence.length;
      return [{ meta, rowCount: index === undefined ? size : 1, *rows() {
        if (evidenceRow) yield evidenceRow;
        else if (index !== undefined) yield rowAt(entry, index, revision, meta.lockedRowId ?? null);
        else for (const position of order) yield rowAt(entry, position, revision, meta.lockedRowId ?? null);
      }, *evidence() {
        if (scope.rowId !== undefined) return;
        for (let i = 0; i < evidenceCount; i++) {
          const { first, count, ...details } = entry.evidence[i];
          yield { ...structuredClone(details), count, *rows() {
            for (let j = first; j < first + count; j++) yield evidenceRowAt(entry, entry.evidence[i], j);
          } };
        }
      } }];
    });
    preparations.add(lease);
    return { snapshots: views, signal: controller.signal, cancel: () => { if (!lease.saving) controller.abort(); },
      startSaving() { controller.signal.throwIfAborted(); lease.saving = true; },
      release() { preparations.delete(lease); } };
  }

  function clear({ runId } = {}) {
    const removed = new Set();
    for (const entry of selected({ runId })) {
      snapshots.delete(entry.meta.snapshotId);
      removed.add(entry);
    }
    for (const lease of preparations) {
      if (!lease.saving && [...lease.entries].some(entry => removed.has(entry))) lease.controller.abort();
    }
    return removed.size;
  }

  // The hunt owns a handle to its current entry independently of the history index.
  // Removing the index entry also leaves any saving export's pinned view intact.
  function beginActive(meta) {
    const entry = beginEntry(meta);
    return {
      meta: metaOf(entry),
      append: rows => append(entry, rows),
      markReachable: (start, mask) => markReachable(entry, start, mask),
      lock: rowId => lock(entry, rowId),
      finish: options => finish(entry, options),
      addEvidence: details => addEvidence(entry, details),
    };
  }

  return { beginActive, isRoundVisible, begin: meta => metaOf(beginEntry(meta)),
    append: (id, rows) => append(snapshots.get(id), rows),
    markReachable: (id, start, mask) => markReachable(snapshots.get(id), start, mask),
    lock: (id, rowId) => lock(snapshots.get(id), rowId), finish: (id, options) => finish(snapshots.get(id), options),
    addEvidence: (id, details) => addEvidence(snapshots.get(id), details), get, list, page, evidence, pin, clear };
}

module.exports = { createCandidateArchive, candidateRowId };
