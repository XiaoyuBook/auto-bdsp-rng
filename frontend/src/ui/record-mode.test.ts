import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { afterEach, expect, it } from 'vitest';
import type { LogEntry } from '../contract/types';
import { getState, setState } from '../store';
import { LogLine } from './Shell';
import { Timeline } from './run';

const initial = getState();
afterEach(() => setState(() => initial));

const record = (on: boolean) => setState((s) => ({ ui: { ...s.ui, record: on } }));
const PATHS = [
  ['C:\\Users\\alice\\Videos\\stop 1.png', 'alice', '…\\stop 1.png'],
  ['D:\\\\Users\\\\bob\\\\logs\\\\session.jsonl', 'bob', '…\\session.jsonl'],
  ['/home/carol/frames/f.png', 'carol', '…/f.png'],
] as const;

it.each(PATHS)('干净模式下日志与时间线只显示文件名：%s', (path, user, shown) => {
  const text = `已保存停机帧 ${path}，可在轮次记录查看`;
  const log: LogEntry = { id: 1, ts: 0, source: 'hunt', level: 'info', text };
  const render = () => [
    renderToStaticMarkup(createElement(LogLine, { l: log })),
    renderToStaticMarkup(createElement(Timeline, { items: [{ id: 1, ts: 0, runId: 'r', round: 1, phase: 'waitTrigger', kind: 'info', text }] })),
  ];
  // 默认关闭：原样显示，便于用户核对真实路径。
  for (const html of render()) expect(html).toContain(user);
  record(true);
  for (const html of render()) {
    expect(html).not.toContain(user);
    expect(html).toContain(`已保存停机帧 ${shown}，可在轮次记录查看`);
  }
  record(false);
  for (const html of render()) expect(html).toContain(user);
});

it('干净模式默认关闭', () => {
  expect(initial.ui.record).toBe(false);
});
