const { randomUUID } = require('node:crypto');
const fs = require('node:fs/promises');
const path = require('node:path');
const { homedir } = require('node:os');

const LOG_RETENTION_DAYS = 7;
const DAILY_LOG_NAME = /^run_(\d{4}-\d{2}-\d{2})\.log$/;
const RECORD_COLUMNS = [
  'runId', 'round', 'kind', 'startedAt', 'endedAt', 'outcome', 'seed0', 'seed1', 'target', 'lockedAdv',
  'delay', 'strategy', 'candidateCount', 'actualDelay', 'researchCount', 'warnings',
  'candidateId', 'adv', 'species', 'shiny', 'nature', 'characteristic', 'characteristicId',
  'ivs', 'ability', 'gender', 'ec', 'pid', 'height', 'weight', 'matchedGroups', 'syncSource', 'reverseStatus', 'tags',
  'stopCode', 'stopDetail', 'inputsStopped', 'framePreserved', 'framePath', 'stopReport', 'timeline',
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
  return typeof runId === 'string' && runId.length > 0 && Number.isSafeInteger(round) && round > 0;
}

function formatLog(entry) {
  const context = entry.runId ? ` [${entry.runId}${entry.round === undefined ? '' : ` #${entry.round}`}]` : '';
  return `${new Date(entry.ts).toISOString()} [${entry.level.toUpperCase()}] [${entry.source}]${context} ${entry.text}`;
}

const pad = (number, width = 2) => String(number).padStart(width, '0');

function localDay(date) {
  return `${pad(date.getFullYear(), 4)}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
}

function isCalendarDay(day) {
  const parsed = new Date(`${day}T00:00:00.000Z`);
  return Number.isFinite(parsed.getTime()) && parsed.toISOString().startsWith(day);
}

function makeHomeRedactor() {
  const variants = new Set();
  for (const home of [process.env.USERPROFILE, homedir()]) {
    const normalized = home?.trim().replace(/[\\/]+$/, '');
    if (!normalized || normalized.length < 3) continue;
    variants.add(normalized);
    variants.add(normalized.replaceAll('\\', '/'));
    const windowsPath = normalized.replaceAll('/', '\\');
    variants.add(windowsPath);
    variants.add(windowsPath.replaceAll('\\', '\\\\'));
  }
  if (!variants.size) return text => text;
  const pattern = [...variants].sort((a, b) => b.length - a.length)
    .map(value => value.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')).join('|');
  const regexp = new RegExp(pattern, 'gi');
  return text => text.replace(regexp, '%USERPROFILE%');
}

function formatDailyLog(entry, fallbackDate, redactHome) {
  const timestamp = new Date(entry.ts);
  const date = Number.isFinite(timestamp.getTime()) ? timestamp : fallbackDate;
  const time = `${localDay(date)} ${pad(date.getHours())}:${pad(date.getMinutes())}:${pad(date.getSeconds())}.${pad(date.getMilliseconds(), 3)}`;
  const level = String(entry.level ?? 'INFO').toUpperCase().replace(/[^A-Z0-9_-]+/g, '_');
  const source = redactHome(String(entry.source ?? 'app')).replace(/[\s\]]+/g, ' ').trim();
  const context = entry.runId ? ` [${entry.runId}${entry.round === undefined ? '' : ` #${entry.round}`}]` : '';
  const prefix = `${time} [${level}] [${source}]${context} `;
  return redactHome(String(entry.text ?? '')).split(/\r\n|\r|\n/).map(line => `${prefix}${line}\n`).join('');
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

function recordLine(summary, candidate, report, timeline, separator, includeDetails) {
  const values = {
    ...summary, ...candidate,
    target: summary.frozen?.target, delay: summary.frozen?.delay, strategy: summary.frozen?.strategy,
    candidateId: candidate?.id,
    syncSource: candidate?.syncSource ?? (candidate?.tags?.includes('synced') ? 'sync' : undefined),
    reverseStatus: candidate?.tags?.includes('unique') ? 'unique' : candidate?.tags?.includes('matched') ? 'matched' : undefined,
    stopCode: report?.code, stopDetail: report?.detail, inputsStopped: report?.inputsStopped,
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
  loadSettings, saveSettings, onLogError, clock = Date.now, fileSystem = fs }) {
  const runs = new Map();
  const activeRuns = new Set();
  let exportingLogs = false;
  let exportingRecords = false;
  let archiveRevision = 0;
  let autoSave = Boolean(logDirectory);
  let diskError;
  let preparedDay;
  const redactHome = makeHomeRedactor();

  const getRecord = ({ runId, round }) => runs.get(runId)?.get(round);
  const settings = () => ({ autoSave, logDirectory: logDirectory ?? '', ...(diskError ? { error: diskError } : {}) });

  async function prepareDay(date) {
    const today = localDay(date);
    if (preparedDay === today) return today;
    await fileSystem.mkdir(logDirectory, { recursive: true });
    const firstDate = new Date(date);
    firstDate.setDate(firstDate.getDate() - (LOG_RETENTION_DAYS - 1));
    const cutoff = localDay(firstDate);
    for (const file of await fileSystem.readdir(logDirectory, { withFileTypes: true })) {
      if (!file.isFile()) continue;
      const day = DAILY_LOG_NAME.exec(file.name)?.[1];
      if (day && isCalendarDay(day) && (day < cutoff || day > today)) {
        await fileSystem.unlink(path.join(logDirectory, file.name)).catch(error => {
          if (error.code !== 'ENOENT') throw error;
        });
      }
    }
    preparedDay = today;
    return today;
  }

  function reportDiskFailure(message, error) {
    diskError = `${message}：${error.message ?? error}`;
    try { onLogError?.(diskError); }
    catch { /* Diagnostics must not interrupt the session. */ }
  }

  let diskTail = Promise.resolve().then(async () => {
    if (loadSettings) autoSave = (await loadSettings())?.autoSave !== false && Boolean(logDirectory);
    if (autoSave) await prepareDay(new Date(clock()));
  }).catch(error => {
    autoSave = false;
    reportDiskFailure('无法启用日志自动保存', error);
  });

  function enqueueDisk(task) {
    const operation = diskTail.then(task);
    diskTail = operation.catch(() => {});
    return operation;
  }

  async function updateSettings({ autoSave: enabled }) {
    if (typeof enabled !== 'boolean') throw new Error('日志自动保存设置无效。');
    return enqueueDisk(async () => {
      if (enabled) {
        if (!logDirectory) throw new Error('日志目录不可用。');
        try { await prepareDay(new Date(clock())); }
        catch (error) {
          reportDiskFailure('无法启用日志自动保存', error);
          throw new Error(diskError, { cause: error });
        }
      }
      await saveSettings?.({ autoSave: enabled });
      autoSave = enabled;
      diskError = undefined;
      if (!enabled) preparedDay = undefined;
      return settings();
    });
  }

  function saveLog(entry) {
    const receivedAt = new Date(clock());
    const snapshot = { ...entry };
    void enqueueDisk(async () => {
      if (!autoSave) return;
      try {
        const today = await prepareDay(receivedAt);
        await fileSystem.appendFile(path.join(logDirectory, `run_${today}.log`), formatDailyLog(snapshot, receivedAt, redactHome), 'utf8');
      } catch (error) {
        preparedDay = undefined;
        autoSave = false;
        reportDiskFailure('写入日志失败，已暂停自动保存', error);
      }
    });
  }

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
        updateCandidate(record, event.candidate);
        break;
      }
      case 'log':
        if (logDirectory) saveLog(event.entry);
        break;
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

  function updateCandidate(record, row) {
    record.candidates.set(row.id, structuredClone(row));
    record.ordered = undefined;
  }

  function orderedCandidates(record) {
    return record.ordered ??= [...record.candidates.values()].sort((a, b) => (a.adv ?? 0) - (b.adv ?? 0));
  }

  function setCandidates({ runId, round, rows, append = false }) {
    const record = getRecord({ runId, round });
    if (!record || record.report) return;
    if (!append) {
      record.candidates.clear();
      record.ordered = undefined;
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

  function queryCandidates({ runId, round, offset = 0, limit = 100, candidateId, q }) {
    const record = getRecord({ runId, round });
    if (!record) return { total: 0, rows: [] };
    const ordered = orderedCandidates(record);
    if (candidateId !== undefined) {
      const row = record.candidates.get(candidateId);
      if (!row) return { total: ordered.length, rows: [] };
      return { total: ordered.length, rows: [structuredClone(row)], foundIndex: ordered.indexOf(row) };
    }
    const start = Number.isSafeInteger(offset) ? Math.max(0, offset) : 0;
    const count = Number.isSafeInteger(limit) ? Math.max(0, limit) : 100;
    const search = typeof q === 'string' ? q.trim().toLowerCase() : '';
    const selected = search ? ordered.filter(row => candidateMatches(row, search)) : ordered;
    return { total: selected.length, rows: structuredClone(selected.slice(start, start + count)) };
  }

  function clearRecords({ runId }) {
    if (runId !== undefined) {
      if (activeRuns.has(runId)) return { cleared: 0 };
      const cleared = runs.get(runId)?.size ?? 0;
      runs.delete(runId);
      if (cleared) archiveRevision++;
      return { cleared };
    }
    let cleared = 0;
    for (const [id, rounds] of runs) {
      if (activeRuns.has(id)) continue;
      cleared += rounds.size;
      runs.delete(id);
    }
    if (cleared) archiveRevision++;
    return { cleared };
  }

  function transferSnapshot({ runId, round, candidateId }) {
    if ((round !== undefined && !validKey(runId, round)) || (candidateId !== undefined && round === undefined)) {
      throw new Error('记录范围无效。');
    }
    return queryRounds({ runId }).filter(summary => round === undefined || summary.round === round).flatMap(summary => {
      const record = getRecord(summary);
      const picked = candidateId === undefined ? undefined : record.candidates.get(candidateId);
      if (candidateId !== undefined && !picked) return [];
      return [{ summary, candidates: picked ? [picked] : orderedCandidates(record),
        report: record.report, timeline: record.timeline.slice() }];
    });
  }

  function* recordChunks(snapshot, separator) {
    yield `${RECORD_COLUMNS.join(separator)}\r\n`;
    for (const { summary, candidates, report, timeline } of snapshot) {
      let chunk = '';
      const count = Math.max(1, candidates.length);
      for (let index = 0; index < count; index++) {
        chunk += recordLine(summary, candidates[index], report, timeline, separator, index === 0);
        if (chunk.length >= 64 * 1024) {
          yield chunk;
          chunk = '';
        }
      }
      if (chunk) yield chunk;
    }
  }

  async function transferRecords(payload, parent, exportFile) {
    if (exportFile && exportingRecords) throw new Error('已有记录正在导出。');
    if (exportFile) exportingRecords = true;
    try {
      const revision = archiveRevision;
      const snapshot = transferSnapshot(payload);
      const rows = snapshot.reduce((count, run) => count + Math.max(1, run.candidates.length), 0);
      if (!rows) return { rows: 0 };
      if (!exportFile) {
        if (!writeClipboard) throw new Error('系统剪贴板不可用。');
        const chunks = [];
        for (const chunk of recordChunks(snapshot, '\t')) {
          chunks.push(chunk);
          await new Promise(resolve => setImmediate(resolve));
          if (revision !== archiveRevision) return { rows: 0, cancelled: true };
        }
        await writeClipboard(chunks.join(''));
        return { rows };
      }
      const result = await showSaveDialog(parent, {
        defaultPath: '轮次记录.csv', filters: [{ name: 'CSV', extensions: ['csv'] }],
      });
      if (result?.canceled || !result?.filePath || revision !== archiveRevision) return { rows: 0, cancelled: true };
      await writeTextAtomic(result.filePath, async handle => {
        await handle.writeFile('\uFEFF', 'utf8');
        for (const chunk of recordChunks(snapshot, ',')) await handle.writeFile(chunk, 'utf8');
      }, fileSystem);
      return { path: result.filePath, rows };
    } finally {
      if (exportFile) exportingRecords = false;
    }
  }

  async function exportLogs(payload, parent) {
    if (exportingLogs) throw new Error('已有日志正在导出。');
    exportingLogs = true;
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
      await writeTextAtomic(result.filePath, handle => handle.writeFile(text ? `${text}\r\n` : '', 'utf8'), fileSystem);
      return { path: result.filePath, rows: rows.length };
    } finally {
      exportingLogs = false;
    }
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
      case 'records.candidates': return queryCandidates(payload);
      case 'records.timeline': return structuredClone(getRecord(payload)?.timeline ?? []);
      case 'records.stopReport': return structuredClone(getRecord(payload)?.report ?? null);
      case 'records.clear': return clearRecords(payload);
      case 'records.copy': return transferRecords(payload, parent, false);
      case 'records.export': return transferRecords(payload, parent, true);
      case 'logs.query': return queryLogs(payload);
      case 'logs.export': return exportLogs(payload, parent);
      case 'logs.settings': await diskTail; return settings();
      case 'logs.saveSettings': return updateSettings(payload);
      case 'logs.openFolder': return openLogFolder();
      default: throw new Error(`未知的记录或日志指令：${command}`);
    }
  }

  return { request, onEvent, setCandidates, flush: () => diskTail };
}

module.exports = { createRecordsLogs };
