import { act, createElement, Profiler } from 'react';
import { expect, it, vi } from 'vitest';
import type { Backend, BackendEvent, LogEntry, LogSource } from '../contract/types';
import * as format from '../lib/format';
import { appendLog, recentLogs } from '../lib/logs';
import { connectBackend, getState, setState } from '../store';
import { Monitor } from '../ui/Shell';
import { mountSurface } from './tests/surface';

function entry(id: number): LogEntry {
  return { id, ts: 1_700_000_000_000 + id, source: id % 2 === 0 ? 'hunt' : 'app', level: 'info', text: `运行记录 ${id}` };
}

// 逐字保留归约器和实时列表的原算法，测试只比较内容、顺序与对象身份。
function originalAppend(logs: LogEntry[], next: LogEntry) {
  return [...(logs.length >= 10_000 ? logs.slice(-9_999) : logs), next];
}

// 参考模型：实时面板不显示调试日志，其余按来源取最近 300 条。
function originalShown(logs: LogEntry[], src: 'all' | LogSource) {
  return logs.filter(l => l.level !== 'debug' && (src === 'all' || l.source === src)).slice(-300);
}

function listen() {
  let send: (e: BackendEvent) => void;
  const close = connectBackend({
    subscribe(listener) { send = listener; return () => {}; },
    request() { throw new Error('实时日志只读取事件'); },
  } as Backend);
  return { send: send!, close };
}

// 在没有组件订阅的状态下测追加路径。分别计数原数组和切片向下游交付的已有条目引用。
function copyCount(logs: LogEntry[], send: (e: BackendEvent) => void) {
  let reads = 0;
  const track = (rows: LogEntry[]): LogEntry[] => new Proxy(rows, {
    get(target, key, receiver) {
      if (key === 'slice') return (start: number, end?: number) => track(Array.prototype.slice.call(receiver, start, end));
      if (typeof key === 'string' && /^\d+$/.test(key)) reads++;
      return Reflect.get(target, key, receiver);
    },
  });
  setState(() => ({ logs: track(logs) }));
  send({ type: 'log', entry: entry(logs.length + 1) });
  return reads;
}

function stats(samples: number[]) {
  const ordered = [...samples].sort((a, b) => a - b);
  return { median: ordered[Math.floor(samples.length / 2)], max: ordered.at(-1) };
}

it.each([1000, 10_000])('bench_log_render 起始 %i 条，连续增量', async size => {
  const initial = getState();
  const { send, close } = listen();
  const { root, nodes } = mountSurface();
  const entries = Array.from({ length: size }, (_, i) => entry(i + 1));
  const node = globalThis as unknown as { process: { memoryUsage(): { heapUsed: number } } };
  const reads = copyCount(entries, send);
  send({ type: 'log.reset', entries });
  const clock = vi.spyOn(format, 'fmtClock');
  let commits = 0;
  try {
    await act(async () => {
      root.render(createElement(Profiler, { id: 'log', onRender: () => { commits++; } },
        createElement(Monitor, { logOnly: true, onPreview() {} })));
    });
    const list = nodes.find(el => el.getAttribute('class') === 'log-list')!;
    expect(list.scrollTop).toBe(list.scrollHeight);
    const times = [], updates = [], heap = [];
    for (let i = 1; i <= 32; i++) {
      const next = entry(size + i);
      clock.mockClear();
      commits = 0;
      const start = performance.now();
      await act(async () => send({ type: 'log', entry: next }));
      const micros = Math.round((performance.now() - start) * 1000);
      expect(getState().logs.at(-1)).toBe(next);
      expect(getState().logs).toHaveLength(Math.min(10_000, size + i));
      expect(commits).toBe(1);
      expect(clock).toHaveBeenCalledTimes(1);
      expect(clock).toHaveBeenCalledWith(next.ts);
      if (i > 1) {
        times.push(micros);
        updates.push(commits);
        heap.push(node.process.memoryUsage().heapUsed);
      }
    }
    console.log(`log_render rows=${size} n=${times.length} refs=${reads} ${JSON.stringify({
      time_us: stats(times), commits: stats(updates), node_heap_bytes: stats(heap),
      query_bytes: new TextEncoder().encode(JSON.stringify(entries)).length,
    })}`);
    expect(reads).toBe(Math.min(9999, size));
  } finally {
    await act(async () => root.unmount());
    close();
    setState(() => initial);
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  }
});

it('日志 reset、来源筛选、告警计数与原环形窗口逐步一致', () => {
  const initial = getState();
  const { send, close } = listen();
  try {
    for (const length of [0, 1, 299, 300, 301, 9998, 9999, 10_000, 10_001, 12_345]) {
      const entries = Array.from({ length }, (_, i) => entry(i + 1));
      let expected = entries.slice(-10_000);
      let warnings = 0;
      send({ type: 'log.reset', entries });
      expect(getState().unseenWarn).toBe(0);
      expect(getState().logs).not.toBe(entries);
      for (const modal of [null, 'log'] as const) {
        setState(s => ({ ui: { ...s.ui, modal } }));
        for (const level of ['warn', 'error', 'info', 'debug'] as const) {
          const next = { ...entry(expected.length + length + 1), level };
          const previous = getState().logs;
          const preserved = previous.slice();
          send({ type: 'log', entry: next });
          expected = originalAppend(expected, next);
          if (modal !== 'log' && (level === 'warn' || level === 'error')) warnings++;
          const actual = getState();
          expect(actual.unseenWarn).toBe(warnings);
          expect(actual.logs).not.toBe(previous);
          expect(previous.every((row, i) => row === preserved[i])).toBe(true);
          expect(actual.logs.length).toBe(expected.length);
          expect(actual.logs.every((row, i) => row === expected[i])).toBe(true);
          for (const source of ['all', 'app', 'hunt', 'ocr'] as const) {
            const rows = recentLogs(actual.logs, source);
            const shown = originalShown(expected, source);
            expect(rows.length).toBe(shown.length);
            expect(rows.every((row, i) => row === shown[i])).toBe(true);
          }
        }
      }
    }
  } finally {
    close();
    setState(() => initial);
  }
});

it('bench_log_render 同进程交替测量原算法与当前算法', () => {
  const rows = Array.from({ length: 10_000 }, (_, i) => entry(i + 1));
  const next = entry(rows.length + 1);
  for (const [name, original, current] of [
    ['append', () => originalAppend(rows, next), () => appendLog(rows, next)],
    ['filter', () => originalShown(rows, 'hunt'), () => recentLogs(rows, 'hunt')],
  ] as const) {
    const before: number[] = [], after: number[] = [];
    const measure = (read: () => LogEntry[]) => {
      let last = 0;
      const start = performance.now();
      for (let i = 0; i < 64; i++) last += read().at(-1)!.id;
      const elapsed = (performance.now() - start) * 1000 / 64;
      expect(last).toBe(original().at(-1)!.id * 64);
      return elapsed;
    };
    for (let i = 0; i < 36; i++) {
      const first = measure(i % 2 ? current : original);
      const second = measure(i % 2 ? original : current);
      if (i >= 5) {
        before.push(i % 2 ? second : first);
        after.push(i % 2 ? first : second);
      }
    }
    console.log(`log_${name} rows=10000 n=${before.length} us ${JSON.stringify({
      before: stats(before), after: stats(after), speedup: stats(before).median / stats(after).median,
    })}`);
  }
});

it('跟随滚动在手动向上浏览时暂停，重置与相同 id 的新内容仍然重绘', async () => {
  const initial = getState();
  const { root, nodes } = mountSurface();
  const { send, close } = listen();
  const clock = vi.spyOn(format, 'fmtClock');
  try {
    send({ type: 'log.reset', entries: [entry(1), entry(2)] });
    await act(async () => root.render(createElement(Monitor, { logOnly: true, onPreview() {} })));
    const list = nodes.find(el => el.getAttribute('class') === 'log-list')!;
    expect(list.scrollTop).toBe(list.scrollHeight);
    list.scrollTop = 5;
    await act(async () => { list.dispatchEvent(new Event('scroll')); });
    await act(async () => send({ type: 'log', entry: entry(3) }));
    expect(list.scrollTop).toBe(5);
    clock.mockClear();
    const changed = { ...entry(1), ts: 12, text: '内容替换' };
    await act(async () => send({ type: 'log.reset', entries: [changed] }));
    expect(clock).toHaveBeenCalledWith(changed.ts);
    expect(list.scrollTop).toBe(5);
  } finally {
    await act(async () => root.unmount());
    close();
    setState(() => initial);
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  }
});

it('时区切换后逐行按原时间戳刷新，包含当前偏移相同而夏令时规则不同的时区', async () => {
  const initial = getState();
  const { root, nodes } = mountSurface();
  const { send, close } = listen();
  const winter = Date.UTC(2026, 0, 1, 23, 45);
  const summer = Date.UTC(2026, 6, 1, 23, 45);
  const NativeDate = Date;
  let offsets = [0, 0];
  // 只切换测试进程中这次渲染的本地时间读数，覆盖整点、非整点、同一时区的冬夏差异及切回。
  vi.stubGlobal('Date', class extends NativeDate {
    getTimezoneOffset() { return offsets[this.getTime() === summer ? 1 : 0]; }
    getHours() { return new NativeDate(this.getTime() - this.getTimezoneOffset() * 60_000).getUTCHours(); }
    getMinutes() { return new NativeDate(this.getTime() - this.getTimezoneOffset() * 60_000).getUTCMinutes(); }
  });
  try {
    const rows = [{ ...entry(1), ts: winter }, { ...entry(2), ts: summer }];
    send({ type: 'log.reset', entries: rows.slice() });
    await act(async () => root.render(createElement(Monitor, { logOnly: true, onPreview() {} })));
    for (offsets of [[-480, -480], [-480, -540], [330, 330], [330, 330], [0, 0]]) {
      const next = { ...entry(rows.length + 1), ts: winter };
      rows.push(next);
      await act(async () => send({ type: 'log', entry: next }));
      const displayed = nodes.filter(node => node.tagName === 'TIME').map(node => node.textContent);
      // 原实时列表在每次追加时重新格式化全部可见行。
      expect(displayed, `冬夏偏移 ${offsets}`).toEqual(rows.map(row => format.fmtClock(row.ts)));
    }
  } finally {
    await act(async () => root.unmount());
    close();
    setState(() => initial);
    vi.unstubAllGlobals();
  }
});
