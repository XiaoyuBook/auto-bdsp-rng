const { randomUUID } = require('node:crypto');
const fs = require('node:fs/promises');
const path = require('node:path');

const STOP_OUTCOMES = {
  reverseGuard: 'reverseGuard',
  shinyFound: 'shiny',
  starterShiny: 'shiny',
  starterUnknown: 'unknown',
  sameSeedNoCandidate: 'noCandidate',
  missedTrigger: 'missed',
};

function validKey(runId, round) {
  return typeof runId === 'string' && runId.length > 0 && Number.isSafeInteger(round) && round > 0;
}

function formatLog(entry) {
  const context = entry.runId ? ` [${entry.runId}${entry.round === undefined ? '' : ` #${entry.round}`}]` : '';
  return `${new Date(entry.ts).toISOString()} [${entry.level.toUpperCase()}] [${entry.source}]${context} ${entry.text}`;
}

async function writeTextAtomic(destination, text, fileSystem) {
  const target = path.resolve(destination);
  const temp = path.join(path.dirname(target), `.logs-${randomUUID()}.tmp`);
  let handle;
  let ownsTemp = false;
  try {
    handle = await fileSystem.open(temp, 'wx', 0o600);
    ownsTemp = true;
    await handle.writeFile(text, 'utf8');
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

function createRecordsLogs({ queryLogs, showSaveDialog, logDirectory, clock = Date.now, fileSystem = fs }) {
  const runs = new Map();
  const activeRuns = new Set();
  let saving = false;

  const getRecord = ({ runId, round }) => runs.get(runId)?.get(round);

  function startRound(summary) {
    if (!validKey(summary.runId, summary.round)) return;
    let run = runs.get(summary.runId);
    if (!run) {
      run = new Map();
      runs.set(summary.runId, run);
    }
    if (run.has(summary.round)) return;
    run.set(summary.round, { summary: structuredClone(summary), timeline: [], candidates: new Map() });
  }

  function onEvent(event) {
    switch (event.type) {
      case 'run.started':
        activeRuns.add(event.runId);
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
        if (!record || record.report || !event.candidate?.id) break;
        record.candidates.set(event.candidate.id, structuredClone(event.candidate));
        break;
      }
      case 'run.stopped': {
        activeRuns.delete(event.report.runId);
        const record = getRecord(event.report);
        if (!record || record.report) break;
        record.report = structuredClone(event.report);
        const outcome = Object.hasOwn(STOP_OUTCOMES, event.report.code) ? STOP_OUTCOMES[event.report.code] : undefined;
        record.summary = {
          ...record.summary,
          endedAt: record.summary.endedAt ?? clock(),
          outcome: outcome ?? (record.summary.outcome === 'running' ? 'stopped' : record.summary.outcome),
        };
        break;
      }
      default:
        break;
    }
  }

  function setCandidates({ runId, round, rows }) {
    const record = getRecord({ runId, round });
    if (!record || record.report) return;
    record.candidates = new Map(rows.map(row => [row.id, structuredClone(row)]));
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

  function queryCandidates({ runId, round, offset = 0, limit = 100, candidateId }) {
    const candidates = getRecord({ runId, round })?.candidates;
    if (!candidates) return { total: 0, rows: [] };
    if (candidateId !== undefined) {
      const row = candidates.get(candidateId);
      if (!row) return { total: candidates.size, rows: [] };
      const foundIndex = Array.from(candidates.keys()).indexOf(candidateId);
      return { total: candidates.size, rows: [structuredClone(row)], foundIndex };
    }
    const start = Number.isSafeInteger(offset) ? Math.max(0, offset) : 0;
    const count = Number.isSafeInteger(limit) ? Math.max(0, limit) : 100;
    const rows = [];
    if (count > 0 && start < candidates.size) {
      let index = 0;
      for (const row of candidates.values()) {
        if (index++ < start) continue;
        rows.push(structuredClone(row));
        if (rows.length === count) break;
      }
    }
    return { total: candidates.size, rows };
  }

  function clearRecords({ runId }) {
    if (runId !== undefined) {
      if (activeRuns.has(runId)) return { cleared: 0 };
      const cleared = runs.get(runId)?.size ?? 0;
      runs.delete(runId);
      return { cleared };
    }
    let cleared = 0;
    for (const [id, rounds] of runs) {
      if (activeRuns.has(id)) continue;
      cleared += rounds.size;
      runs.delete(id);
    }
    return { cleared };
  }

  async function exportLogs(payload, parent) {
    if (saving) throw new Error('已有日志正在导出。');
    saving = true;
    try {
      // Capture exactly the requested scope at the time export was initiated.
      const rows = await queryLogs({ ...payload, limit: payload.limit ?? Number.MAX_SAFE_INTEGER });
      const runId = typeof payload.runId === 'string' && /^[a-z0-9_-]{1,64}$/i.test(payload.runId) ? payload.runId : 'session';
      if (logDirectory) await fileSystem.mkdir(logDirectory, { recursive: true });
      const filename = `日志_${runId}.txt`;
      const result = await showSaveDialog(parent, {
        defaultPath: logDirectory ? path.join(logDirectory, filename) : filename,
        filters: [{ name: '文本', extensions: ['txt'] }],
      });
      if (result?.canceled || !result?.filePath) return { cancelled: true };
      const text = rows.map(formatLog).join('\r\n');
      await writeTextAtomic(result.filePath, text ? `${text}\r\n` : '', fileSystem);
      return { path: result.filePath, rows: rows.length };
    } finally {
      saving = false;
    }
  }

  async function request(command, payload = {}, parent) {
    switch (command) {
      case 'records.rounds': return queryRounds(payload);
      case 'records.candidates': return queryCandidates(payload);
      case 'records.timeline': return structuredClone(getRecord(payload)?.timeline ?? []);
      case 'records.stopReport': return structuredClone(getRecord(payload)?.report ?? null);
      case 'records.clear': return clearRecords(payload);
      case 'logs.query': return queryLogs(payload);
      case 'logs.export': return exportLogs(payload, parent);
      default: throw new Error(`未知的记录或日志指令：${command}`);
    }
  }

  return { request, onEvent, setCandidates };
}

module.exports = { createRecordsLogs };
