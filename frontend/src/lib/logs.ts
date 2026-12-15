import type { LogEntry, LogSource } from '../contract/types';

export const LOG_LIMIT = 10_000;
const VISIBLE_LIMIT = 300;

/** 追加一条日志，保留最新一万条。只写新数组，旧快照可能仍在被 React 读取。 */
export function appendLog(logs: LogEntry[], entry: LogEntry): LogEntry[] {
  const result = logs.slice(1 - LOG_LIMIT);
  result.push(entry);
  return result;
}

/** 取指定来源的最近 300 条，返回顺序与会话中的追加顺序一致。 */
export function recentLogs(logs: LogEntry[], source: 'all' | LogSource): LogEntry[] {
  if (source === 'all') return logs.slice(-VISIBLE_LIMIT);
  const rows: LogEntry[] = [];
  for (let i = logs.length - 1; i >= 0 && rows.length < VISIBLE_LIMIT; i--) {
    if (logs[i].source === source) rows.push(logs[i]);
  }
  return rows.reverse();
}
