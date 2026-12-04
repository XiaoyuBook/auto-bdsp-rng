const { randomUUID } = require('node:crypto');
const fs = require('node:fs/promises');
const path = require('node:path');
const { serialize, deserialize } = require('node:v8');
const { setImmediate: yieldTurn } = require('node:timers/promises');
const { createCandidateArchive } = require('./candidate-archive.cjs');
const { createLogDiskWriter } = require('./log-disk-writer.cjs');

const MAX_CLIPBOARD_CHARS = 32_000_000;
const RECORD_COLUMNS = [
  'runId', 'round', 'kind', 'startedAt', 'endedAt', 'outcome', 'seed0', 'seed1', 'target', 'lockedAdv',
  'delay', 'strategy', 'candidateCount', 'actualDelay', 'researchCount', 'warnings',
  'candidateId', 'adv', 'species', 'shiny', 'nature', 'characteristic', 'characteristicId',
  'ivs', 'ability', 'gender', 'ec', 'pid', 'height', 'weight', 'matchedGroups', 'syncSource', 'reverseStatus', 'tags',
  'stopCode', 'stopDetail', 'inputsStopped', 'framePreserved', 'framePath', 'stopReport', 'timeline',
  'snapshotId', 'seedEpoch', 'snapshotKind', 'snapshotStatus', 'parentSnapshotId', 'reachableCount',
  'rowId', 'source', 'reachable', 'evidenceId', 'matchKind', 'shinyGuardTriggered', 'reverseDelays',
  'controllerNeutral', 'candidateRefs',
];

const STOP_OUTCOMES = {
  reverseGuard: 'reverseGuard',
  shinyFound: 'shiny',
  starterShiny: 'shiny',
  starterUnknown: 'unknown',
  sameSeedNoCandidate: 'noCandidate',
  missedTrigger: 'missed',
};

function validKey(runId, round) {
  return typeof runId === 'string' && runId.length > 0 && Number.isSafeInteger(round) && round >= 0;
}

function formatLog(entry) {
  const context = entry.runId ? ` [${entry.runId}${entry.round === undefined ? '' : ` #${entry.round}`}]` : '';
  return `${new Date(entry.ts).toISOString()} [${entry.level.toUpperCase()}] [${entry.source}]${context} ${entry.text}`;
}

function candidateMatches(row, search) {
  const pid = String(row.pid ?? '').toLowerCase();
  const hexSearch = search.replace(/^0x/, '');
  return String(row.adv).includes(search) || String(row.nature ?? '').toLowerCase().includes(search) ||
    pid.includes(search) || (hexSearch !== '' && pid.replace(/^0x/, '').includes(hexSearch));
}

function cell(value, separator) {
  if (value === undefined || value === null) return '';
  const text = typeof value === 'object' ? JSON.stringify(value) : String(value);
  return text.includes(separator) || /[\r\n"]/.test(text) ? `"${text.replaceAll('"', '""')}"` : text;
}

function recordLine(summary, candidate, report, timeline, separator, includeDetails, evidence) {
  const values = {
    ...summary, ...candidate,
    evidenceId: evidence?.evidenceId, matchKind: evidence?.matchKind,
    shinyGuardTriggered: evidence?.shinyGuardTriggered, reverseDelays: evidence?.delays,
    target: summary.frozen?.target, delay: summary.frozen?.delay, strategy: summary.frozen?.strategy,
    candidateId: candidate?.id,
    syncSource: candidate?.syncSource ?? (candidate?.tags?.includes('synced') ? 'sync' : undefined),
    reverseStatus: candidate?.tags?.includes('unique') ? 'unique' : candidate?.tags?.includes('matched') ? 'matched' : undefined,
    stopCode: report?.code, stopDetail: report?.detail, inputsStopped: report?.inputsStopped,
    controllerNeutral: report?.controllerNeutral, candidateRefs: report?.candidateRefs,
    framePreserved: report?.framePreserved, framePath: report?.framePath,
    stopReport: includeDetails ? report : undefined, timeline: includeDetails ? timeline : undefined,
  };
  return `${RECORD_COLUMNS.map(key => cell(values[key], separator)).join(separator)}\r\n`;
}

async function writeTextAtomic(destination, write, fileSystem) {
  const target = path.resolve(destination);
  const temp = path.join(path.dirname(target), `.logs-${randomUUID()}.tmp`);
  let handle;
  let ownsTemp = false;
  try {
    handle = await fileSystem.open(temp, 'wx', 0o600);
    ownsTemp = true;
    await write(handle);
    await handle.sync();
    await handle.close();
    handle = undefined;
    await fileSystem.rename(temp, target);
    ownsTemp = false;
  } finally {
    try {
      await handle?.close();
    } finally {
      if (ownsTemp) await fileSystem.unlink(temp).catch(error => { if (error.code !== 'ENOENT') throw error; });
    }
  }
}

function createRecordsLogs({ queryLogs, showSaveDialog, writeClipboard, logDirectory, openFolder,
  loadSettings, saveSettings, onLogError, emit, onLogSettings, activity, clock = Date.now, fileSystem = fs }) {
  const runs = new Map();
  const activeRuns = new Map();
  const operations = new Map();
  let closed = false;
  function publishLogSettings(settings) {
    emit?.({ type: 'logs.settings', settings });
    onLogSettings?.(settings);
  }
  const writer = createLogDiskWriter({ logDirectory, loadSettings, saveSettings, onLogError,
    onChange: publishLogSettings, clock, fileSystem });
  if (emit || onLogSettings) void writer.getSettings().then(publishLogSettings).catch(() => {});

  const getRecord = ({ runId, round }) => runs.get(runId)?.get(round);
  const candidateArchive = createCandidateArchive({ isRoundVisible: scope => Boolean(getRecord(scope)) });

  function startRound(summary) {
    if (!validKey(summary.runId, summary.round) || summary.round <= (activeRuns.get(summary.runId)?.clearedThroughRound ?? -1)) return;
    let run = runs.get(summary.runId);
    if (!run) {
      run = new Map();
      runs.set(summary.runId, run);
    }
    if (run.has(summary.round)) return;
    run.set(summary.round, { summary: structuredClone(summary), timeline: [] });
  }

  function onEvent(event) {
    switch (event.type) {
      case 'run.preparing':
      case 'run.started':
        activeRuns.set(event.runId, { ...activeRuns.get(event.runId), ...event });
        break;
      case 'round.started':
        startRound(event.summary);
        break;
      case 'round.updated': {
        const record = getRecord(event.summary);
        if (record && !record.report) record.summary = structuredClone(event.summary);
        break;
      }
      case 'timeline':
        getRecord(event.item)?.timeline.push(structuredClone(event.item));
        break;
      case 'target.locked': {
        const record = getRecord(event);
        if (!record || record.report || !event.candidate?.id || event.snapshotId || event.candidate.snapshotId) break;
        updateCandidate(record, event.candidate);
        break;
      }
      case 'search.snapshot': {
        const record = getRecord(event.snapshot);
        if (record && !record.report) record.latestSnapshot = event.snapshot.snapshotId;
        break;
      }
      case 'target.cleared': {
        const record = getRecord(event);
        if (record && !record.report) record.summary = { ...record.summary, lockedAdv: undefined };
        break;
      }
      case 'log':
        if (logDirectory) writer.saveLog(event.entry);
        break;
      case 'run.stopped': {
        const { runId, round, outcome } = event.report;
        const started = activeRuns.get(runId);
        if (round === 0 && !getRecord(event.report)) {
          startRound({ runId, round, startedAt: started?.startedAt ?? clock(), kind: started?.kind ?? event.report.kind ?? 'hunt',
            outcome: 'running', frozen: {}, candidateCount: 0, warnings: [], researchCount: 0,
            ...(started?.deviceGeneration && { deviceGeneration: started.deviceGeneration }) });
        }
        activeRuns.delete(runId);
        const record = getRecord(event.report);
        if (!record || record.report) break;
        record.report = structuredClone(event.report);
        const mappedOutcome = Object.hasOwn(STOP_OUTCOMES, event.report.code) ? STOP_OUTCOMES[event.report.code] : undefined;
        record.summary = {
          ...record.summary,
          endedAt: record.summary.endedAt ?? clock(),
          outcome: outcome ?? mappedOutcome ?? (record.summary.outcome === 'running' ? 'stopped' : record.summary.outcome),
        };
        break;
      }
      default:
        break;
    }
  }

  function updateCandidate(record, row) {
    // Compatibility for older native callers that submit arbitrary candidate IDs.
    // Current Hunt sends packed rows straight to candidateArchive, including locks.
    record.legacyCandidates ??= new Map();
    record.legacyCandidates.set(row.id, { adv: row.adv ?? 0, bytes: serialize(row) });
    record.legacyOrder = undefined;
  }

  function orderedCandidates(record) {
    return record.legacyOrder ??= [...(record.legacyCandidates?.values() ?? [])].sort((a, b) => a.adv - b.adv);
  }

  function setCandidates({ runId, round, rows, append = false }) {
    const record = getRecord({ runId, round });
    if (!record || record.report) return;
    if (!append) {
      record.legacyCandidates?.clear();
      record.legacyOrder = undefined;
    }
    for (const row of rows) updateCandidate(record, row);
  }

  function queryRounds({ runId }) {
    const selected = runId === undefined ? runs.values() : [runs.get(runId)];
    const summaries = [];
    for (const run of selected) {
      if (!run) continue;
      for (const { summary } of run.values()) summaries.push(structuredClone(summary));
    }
    return summaries.sort((a, b) => b.startedAt - a.startedAt || b.round - a.round);
  }

  function queryCandidates({ runId, round, offset = 0, limit = 100, candidateId, snapshotId, rowId, q }) {
    const record = getRecord({ runId, round });
    if (!record) return { total: 0, rows: [] };
    const activeId = Object.hasOwn(record.summary, 'snapshotId') ? record.summary.snapshotId : record.latestSnapshot;
    const chosen = snapshotId ?? activeId;
    const meta = candidateArchive.get(chosen);
    if (meta && meta.runId === runId && meta.round === round) {
      return candidateArchive.page({ snapshotId: chosen, offset, limit, rowId: rowId ?? candidateId, q });
    }
    if (snapshotId !== undefined) return { total: 0, rows: [] };
    const ordered = orderedCandidates(record);
    const id = rowId ?? candidateId;
    if (id !== undefined) {
      const row = record.legacyCandidates?.get(id);
      if (!row) return { total: ordered.length, rows: [] };
      return { total: ordered.length, rows: [deserialize(row.bytes)], foundIndex: ordered.indexOf(row) };
    }
    const start = Number.isSafeInteger(offset) ? Math.max(0, offset) : 0;
    const count = Number.isSafeInteger(limit) ? Math.min(1000, Math.max(0, limit)) : 100;
    const search = typeof q === 'string' ? q.trim().toLowerCase() : '';
    if (!search) return { total: ordered.length, rows: ordered.slice(start, start + count).map(item => deserialize(item.bytes)) };
    const rows = [];
    let total = 0;
    for (const item of ordered) {
      const row = deserialize(item.bytes);
      if (!candidateMatches(row, search)) continue;
      if (total >= start && rows.length < count) rows.push(row);
      total++;
    }
    return { total, rows };
  }

  function clearRecords({ runId }) {
    let cleared = 0;
    const removed = new Set();
    for (const [id, rounds] of runs) {
      if (runId !== undefined && runId !== id) continue;
      const active = activeRuns.get(id);
      if (active) {
        for (const round of rounds.keys()) active.clearedThroughRound = Math.max(active.clearedThroughRound ?? -1, round);
      }
      cleared += rounds.size;
      runs.delete(id);
      removed.add(id);
    }
    for (const operation of operations.values()) {
      if (operation.scope?.some(id => removed.has(id))) cancel(operation);
    }
    candidateArchive.clear({ runId });
    return { cleared };
  }

  function transferSnapshot({ runId, round, candidateId, snapshotId, rowId, scope }, operation) {
    const rowRef = rowId ?? candidateId;
    if ((round !== undefined && !validKey(runId, round)) || (rowRef !== undefined && round === undefined && snapshotId === undefined)) {
      throw new Error('记录范围无效。');
    }
    if (scope !== undefined && !['snapshot', 'round', 'session'].includes(scope)) throw new Error('记录范围无效。');
    if ((scope === 'snapshot' && snapshotId === undefined) || (scope === 'round' && round === undefined) ||
      (scope !== undefined && scope !== 'snapshot' && (snapshotId !== undefined || rowRef !== undefined))) throw new Error('记录范围无效。');
    const meta = snapshotId === undefined ? undefined : candidateArchive.get(snapshotId);
    if (snapshotId !== undefined && (!meta || (runId !== undefined && meta.runId !== runId) ||
      (round !== undefined && meta.round !== round))) return [];
    const summaries = queryRounds({ runId: runId ?? meta?.runId }).filter(summary => {
      const selectedRound = round ?? meta?.round;
      return selectedRound === undefined || summary.round === selectedRound;
    });
    operation.scope = summaries.map(summary => summary.runId);
    operation.pin = candidateArchive.pin({ runId, round, snapshotId, rowId: rowRef });
    const perRound = new Map();
    for (const view of operation.pin.snapshots) {
      const key = JSON.stringify([view.meta.runId, view.meta.round]);
      const views = perRound.get(key) ?? [];
      views.push(view);
      perRound.set(key, views);
    }
    return summaries.flatMap(summary => {
      const record = getRecord(summary);
      const report = record.report;
      const timeline = record.timeline.slice();
      const activeSnapshotId = Object.hasOwn(summary, 'snapshotId') ? summary.snapshotId : record.latestSnapshot;
      const views = perRound.get(JSON.stringify([summary.runId, summary.round]));
      if (views?.length) return views
        .filter(view => snapshotId !== undefined || rowRef === undefined || view.meta.snapshotId === activeSnapshotId)
        .map(view => {
          const meta = view.meta;
          const evidence = Array.from(view.evidence());
          const isCurrent = meta.snapshotId === activeSnapshotId;
          const scopedReport = isCurrent || report?.candidateRefs?.some(ref => ref.snapshotId === meta.snapshotId) ? report : undefined;
          const scopedTimeline = isCurrent ? timeline : timeline.filter(item => item.data?.snapshotId === meta.snapshotId);
          const scopedSummary = { ...summary, snapshotId: meta.snapshotId, seedEpoch: meta.seedEpoch,
            snapshotKind: meta.kind, snapshotStatus: meta.status, parentSnapshotId: meta.parentSnapshotId,
            seed0: meta.seed?.seed0, seed1: meta.seed?.seed1, lockedAdv: meta.lockedAdv,
            candidateCount: meta.rawCount, reachableCount: meta.reachableCount,
            actualDelay: isCurrent ? summary.actualDelay : undefined };
          return { summary: scopedSummary, report: scopedReport, timeline: scopedTimeline, rows: view.rows, evidence, rowCount: view.rowCount,
            count: Math.max(1, view.rowCount) + evidence.reduce((n, item) => n + Math.max(1, item.count), 0) };
        });
      if (snapshotId !== undefined || (rowRef !== undefined && candidateArchive.get(activeSnapshotId))) return [];
      const picked = rowRef === undefined ? undefined : record.legacyCandidates?.get(rowRef);
      if (rowRef !== undefined && !picked) return [];
      const candidates = picked ? [picked] : orderedCandidates(record);
      return [{ summary, report, timeline, count: Math.max(1, candidates.length), rowCount: candidates.length, evidence: [], *rows() {
        for (const item of candidates) yield deserialize(item.bytes);
      } }];
    });
  }

  function* recordChunks(snapshot, separator) {
    yield `${RECORD_COLUMNS.join(separator)}\r\n`;
    for (const entry of snapshot) {
      const { summary, report, timeline, evidence } = entry;
      let chunk = '';
      let first = true;
      function* lines() {
        for (const item of entry.rows()) yield { item };
        if (entry.rowCount === 0) yield {};
        for (const proof of evidence) {
          if (!proof.count) yield { proof };
          else for (const item of proof.rows()) yield { item, proof };
        }
      }
      for (const { item, proof } of lines()) {
        chunk += recordLine(summary, item, report, timeline, separator, first, proof);
        first = false;
        if (chunk.length >= 64 * 1024) {
          yield chunk;
          chunk = '';
        }
      }
      if (chunk) yield chunk;
    }
  }

  function cancel(operation) {
    if (!operation || operation.stage !== 'preparing') return false;
    operation.controller.abort();
    return true;
  }

  function cancelTransfer({ operationId }, domain) {
    const matching = [...operations.values()].filter(operation => operation.domain === domain &&
      (operationId === undefined || operation.id === operationId));
    return { cancelled: matching.map(cancel).includes(true) };
  }

  function runTransfer({ operationId = randomUUID() }, domain, label, work) {
    if (closed) throw new Error('记录与日志服务已关闭。');
    if (typeof operationId !== 'string' || !operationId || operations.has(operationId)) throw new Error('传输标识无效。');
    if ([...operations.values()].some(operation => operation.label === label)) throw new Error(`已有${label}正在处理。`);
    const controller = new AbortController();
    const operation = { id: operationId, domain, label, controller, stage: 'preparing' };
    const release = activity?.register({ id: operationId, kind: 'export', stage: 'preparing', label, cancellable: true,
      cancel: () => cancel(operation) });
    operations.set(operationId, operation);
    operation.done = (async () => {
      try { return await work(operation); }
      finally {
        operation.pin?.release();
        operations.delete(operationId);
        release?.();
      }
    })();
    return operation.done;
  }

  function canceled(operation) {
    return operation.controller.signal.aborted || operation.pin?.signal.aborted;
  }

  async function askDestination(parent, options, operation) {
    if (canceled(operation)) return undefined;
    const signal = operation.controller.signal;
    let notifyCancel;
    const cancellation = new Promise(resolve => { notifyCancel = () => resolve(undefined); });
    signal.addEventListener('abort', notifyCancel, { once: true });
    operation.pin?.signal.addEventListener('abort', notifyCancel, { once: true });
    try {
      const result = await Promise.race([showSaveDialog(parent, options), cancellation]);
      if (canceled(operation) || result?.canceled || !result?.filePath) return undefined;
      operation.pin?.startSaving();
      operation.stage = 'saving';
      if (activity && !activity.updateStage(operation.id, 'saving')) {
        operation.stage = 'preparing';
        return undefined;
      }
      return result.filePath;
    } finally {
      signal.removeEventListener('abort', notifyCancel);
      operation.pin?.signal.removeEventListener('abort', notifyCancel);
    }
  }

  function transferRecords(payload, parent, exportFile) {
    return runTransfer(payload, 'records', exportFile ? '导出记录' : '复制记录', async operation => {
      const snapshot = transferSnapshot(payload, operation);
      const rows = snapshot.reduce((count, entry) => count + entry.count, 0);
      if (!rows) return { rows: 0 };
      if (!exportFile) {
        if (!writeClipboard) throw new Error('系统剪贴板不可用。');
        const chunks = [];
        let length = 0;
        for (const chunk of recordChunks(snapshot, '\t')) {
          if (canceled(operation)) return { rows: 0, cancelled: true };
          length += chunk.length;
          if (length > MAX_CLIPBOARD_CHARS) throw new Error('记录超过剪贴板容量，请使用文件导出。');
          chunks.push(chunk);
          await yieldTurn();
        }
        if (canceled(operation)) return { rows: 0, cancelled: true };
        await writeClipboard(chunks.join(''));
        return { rows };
      }
      const destination = await askDestination(parent, {
        defaultPath: '轮次记录.csv', filters: [{ name: 'CSV', extensions: ['csv'] }],
      }, operation);
      if (!destination) return { rows: 0, cancelled: true };
      await writeTextAtomic(destination, async handle => {
        await handle.writeFile('\uFEFF', 'utf8');
        for (const chunk of recordChunks(snapshot, ',')) await handle.writeFile(chunk, 'utf8');
      }, fileSystem);
      return { path: destination, rows };
    });
  }

  function exportLogs(payload, parent) {
    return runTransfer(payload, 'logs', '导出日志', async operation => {
      const { operationId, ...query } = payload;
      const rows = await queryLogs({ ...query, limit: query.limit ?? Number.MAX_SAFE_INTEGER });
      if (canceled(operation)) return { cancelled: true };
      const runId = typeof payload.runId === 'string' && /^[a-z0-9_-]{1,64}$/i.test(payload.runId) ? payload.runId : 'session';
      const filename = `日志_${runId}.txt`;
      const destination = await askDestination(parent, {
        defaultPath: logDirectory ? path.join(logDirectory, filename) : filename,
        filters: [{ name: '文本', extensions: ['txt'] }],
      }, operation);
      if (!destination) return { cancelled: true };
      await writeTextAtomic(destination, async handle => {
        if (!rows.length) await handle.writeFile('', 'utf8');
        for (let offset = 0; offset < rows.length; offset += 256) {
          const chunk = rows.slice(offset, offset + 256).map(formatLog).join('\r\n');
          await handle.writeFile(`${chunk}\r\n`, 'utf8');
        }
      }, fileSystem);
      return { path: destination, rows: rows.length };
    });
  }

  async function openLogFolder() {
    if (!logDirectory || !openFolder) throw new Error('日志目录不可用。');
    await fileSystem.mkdir(logDirectory, { recursive: true });
    const error = await openFolder(logDirectory);
    if (error) throw new Error(`无法打开日志目录：${error}`);
    return { path: logDirectory };
  }

  async function request(command, payload = {}, parent) {
    switch (command) {
      case 'records.rounds': return queryRounds(payload);
      case 'records.snapshots': return candidateArchive.list({ runId: payload.runId, round: payload.round });
      case 'records.reverseEvidence': return candidateArchive.evidence(payload);
      case 'records.candidates': return queryCandidates(payload);
      case 'records.timeline': return structuredClone(getRecord(payload)?.timeline ?? []);
      case 'records.stopReport': return structuredClone(getRecord(payload)?.report ?? null);
      case 'records.clear': return clearRecords(payload);
      case 'records.copy': return transferRecords(payload, parent, false);
      case 'records.export': return transferRecords(payload, parent, true);
      case 'logs.query': return queryLogs(payload);
      case 'logs.export': return exportLogs(payload, parent);
      case 'records.cancelTransfer': return cancelTransfer(payload, 'records');
      case 'logs.cancelTransfer': return cancelTransfer(payload, 'logs');
      case 'logs.settings': return writer.getSettings();
      case 'logs.saveSettings': return writer.updateSettings(payload);
      case 'logs.openFolder': return openLogFolder();
      default: throw new Error(`未知的记录或日志指令：${command}`);
    }
  }

  async function flush() {
    await Promise.allSettled([writer.flush(), ...Array.from(operations.values())
      .filter(operation => operation.stage === 'saving').map(operation => operation.done)]);
  }

  async function close() {
    closed = true;
    const pending = Array.from(operations.values());
    for (const operation of pending) cancel(operation);
    await Promise.allSettled([writer.close(), ...pending.map(operation => operation.done)]);
  }

  return { request, onEvent, setCandidates, getCandidateArchive: () => candidateArchive, flush, close };
}

module.exports = { createRecordsLogs };
