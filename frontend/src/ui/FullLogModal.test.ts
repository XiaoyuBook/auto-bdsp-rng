import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { expect, it, vi } from 'vitest';
import verifyRecordsLogs from '../../scripts/verify-records-logs.mjs?raw';
import { getState, setState } from '../store';
import { LogModal } from './FullLogModal';

vi.mock('../desktop/backend', () => ({ isTauri: true }));

// 设置尚未返回、明确关闭或开启时，桌面弹窗都按同一跨会话轮转策略解释自动保存。
it.each([undefined, false, true])('完整日志自动保存文案与分段保留策略一致，autoSave=%s', autoSave => {
  const original = getState();
  try {
    setState(() => ({ logSettings: autoSave === undefined ? undefined : { autoSave, logDirectory: 'logs' } }));
    const html = renderToStaticMarkup(createElement(LogModal));
    const label = html.match(/<label[^>]*><input[^>]*\/>自动保存[^<]*<\/label>/)?.[0];
    expect(label).toBeDefined();
    expect(label).not.toContain('自动保存（7 天）');
    expect(label).toContain('自动保存（保留最近 8 段，每段 32 MiB）');
    expect(label).toContain('所有会话合计');
    expect(label).toContain('保留旧版 session-*.jsonl 文件');
    // SPEC-19：实际验收也要能勾选同一复选框，随后才能核对设置写入与清空后的实时恢复。
    const selector = verifyRecordsLogs.match(/getByRole\('checkbox', \{ name: '(自动保存[^']+)'/)?.[1];
    expect(selector).toBe(label?.match(/\/>(自动保存[^<]+)</)?.[1]);
  } finally {
    setState(() => original);
  }
});
