import type { LogEntry, LogSource } from '../contract/types';

export const LOG_LIMIT = 10_000;
const VISIBLE_LIMIT = 300;

/** 追加一条日志，保留最新一万条。只写新数组，旧快照可能仍在被 React 读取。 */
export function appendLog(logs: LogEntry[], entry: LogEntry): LogEntry[] {
  const result = logs.slice(1 - LOG_LIMIT);
  result.push(entry);
  return result;
}

/**
 * 实时日志面板：取指定来源最近 300 条信息及以上的日志，顺序与会话中的追加顺序一致。
 * 调试日志只给开发者定位问题，仍保留在完整日志和日志文件里，这里不显示。
 */
export function recentLogs(logs: LogEntry[], source: 'all' | LogSource): LogEntry[] {
  const rows: LogEntry[] = [];
  for (let i = logs.length - 1; i >= 0 && rows.length < VISIBLE_LIMIT; i--) {
    const row = logs[i];
    if (row.level !== 'debug' && (source === 'all' || row.source === source)) rows.push(row);
  }
  return rows.reverse();
}
