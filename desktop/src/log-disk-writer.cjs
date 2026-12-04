const fs = require('node:fs/promises');
const path = require('node:path');
const { homedir } = require('node:os');

const LOG_RETENTION_DAYS = 7;
const DAILY_LOG_NAME = /^run_(\d{4}-\d{2}-\d{2})\.log$/;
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

function createLogDiskWriter({ logDirectory, loadSettings, saveSettings, onLogError, onChange,
  clock = Date.now, fileSystem = fs, retryMs = 60_000, warningIntervalMs = 5 * 60_000 } = {}) {
  let autoSave = Boolean(logDirectory);
  let writeError;
  let retentionWarning;
  let lastWarning = -Infinity;
  let ensuredDirectory = false;
  let retentionDay;
  let retentionTask;
  let retry;
  let closed = false;
  const redactHome = makeHomeRedactor();

  function settings() {
    return { autoSave, logDirectory: logDirectory ?? '',
      ...(writeError && { error: writeError, writeError }), ...(retentionWarning && { retentionWarning }) };
  }

  function publish(message) {
    if (message) {
      try { onLogError?.(message); } catch { /* Diagnostics cannot interrupt log I/O. */ }
    }
    try { onChange?.(settings()); } catch { /* Diagnostics cannot interrupt log I/O. */ }
  }

  function pauseWrites(message, error) {
    autoSave = false;
    ensuredDirectory = false;
    clearTimeout(retry);
    retry = undefined;
    writeError = `${message}：${error.message ?? error}`;
    publish(writeError);
  }

  async function ensureDirectory() {
    if (!ensuredDirectory) {
      await fileSystem.mkdir(logDirectory, { recursive: true });
      ensuredDirectory = true;
    }
  }

  async function pruneExpired(date) {
    const cutoffDate = new Date(date);
    cutoffDate.setDate(cutoffDate.getDate() - (LOG_RETENTION_DAYS - 1));
    const cutoff = localDay(cutoffDate);
    const failures = [];
    for (const file of await fileSystem.readdir(logDirectory, { withFileTypes: true })) {
      if (closed || !autoSave) break;
      const day = file.isFile() && DAILY_LOG_NAME.exec(file.name)?.[1];
      if (!day || day >= cutoff || !isCalendarDay(day)) continue;
      try { await fileSystem.unlink(path.join(logDirectory, file.name)); }
      catch (error) { if (error.code !== 'ENOENT') failures.push(error); }
    }
    if (failures.length) throw failures[0];
  }

  function scheduleRetention() {
    if (!autoSave || closed || retentionTask || !ensuredDirectory || retry) return;
    const date = new Date(clock());
    const day = localDay(date);
    if (retentionDay === day) return;
    retentionTask = pruneExpired(date).then(() => {
      if (closed || !autoSave) return;
      retentionDay = day;
      if (retentionWarning) {
        retentionWarning = undefined;
        publish();
      }
    }, error => {
      if (closed || !autoSave) return;
      const message = `无法清理过期日志：${error.message ?? error}`;
      const changed = retentionWarning !== message;
      retentionWarning = message;
      if (clock() - lastWarning >= warningIntervalMs) {
        lastWarning = clock();
        publish(message);
      } else if (changed) publish();
      retry = setTimeout(() => { retry = undefined; scheduleRetention(); }, retryMs);
      retry.unref?.();
    }).finally(() => {
      retentionTask = undefined;
      scheduleRetention();
    });
  }

  let diskTail = Promise.resolve().then(async () => {
    if (loadSettings) {
      try { autoSave = (await loadSettings())?.autoSave !== false && Boolean(logDirectory); }
      catch (error) { publish(`无法读取日志设置：${error.message ?? error}`); }
    }
    if (!autoSave) return;
    try { await ensureDirectory(); }
    catch (error) { pauseWrites('无法启用日志自动保存', error); return; }
    scheduleRetention();
  });

  function enqueue(task) {
    const operation = diskTail.then(task);
    diskTail = operation.catch(() => {});
    return operation;
  }

  function saveLog(entry) {
    if (closed) return;
    const receivedAt = new Date(clock());
    const line = formatDailyLog(entry, receivedAt, redactHome);
    void enqueue(async () => {
      if (!autoSave) return;
      try {
        await ensureDirectory();
        // The receipt date is stable even if this queued write crosses midnight.
        await fileSystem.appendFile(path.join(logDirectory, `run_${localDay(receivedAt)}.log`), line, 'utf8');
      } catch (error) {
        pauseWrites('写入日志失败，已暂停自动保存', error);
        return;
      }
      scheduleRetention();
    });
  }

  function updateSettings({ autoSave: enabled }) {
    if (typeof enabled !== 'boolean') throw new Error('日志自动保存设置无效。');
    if (closed) throw new Error('日志自动保存已关闭。');
    return enqueue(async () => {
      if (enabled) {
        if (!logDirectory) throw new Error('日志目录不可用。');
        try { await ensureDirectory(); }
        catch (error) {
          pauseWrites('无法启用日志自动保存', error);
          throw new Error(writeError, { cause: error });
        }
      }
      await saveSettings?.({ autoSave: enabled });
      autoSave = enabled;
      writeError = undefined;
      if (enabled) scheduleRetention();
      else {
        clearTimeout(retry);
        retry = undefined;
        retentionDay = undefined;
        retentionWarning = undefined;
        ensuredDirectory = false;
      }
      publish();
      return settings();
    });
  }

  async function close() {
    closed = true;
    clearTimeout(retry);
    await diskTail;
  }

  return { saveLog, updateSettings, getSettings: async () => { await diskTail; return settings(); },
    flush: () => diskTail, close };
}

module.exports = { createLogDiskWriter };
