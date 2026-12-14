import { afterEach, describe, expect, it, vi } from 'vitest';
import type { BackendEvent } from '../contract/types';
import { SampleBackend } from '../sample/backend';
import { errorText } from './frames';
import { connectBackend, getState, preflightItems, setState, stopTask } from '../store';

const preparing = {
  type: 'run.preparing', runId: 'run', kind: 'tid', startPoint: 'script', loop: { kind: 'once' }, startedAt: 1,
} satisfies BackendEvent;

afterEach(() => {
  setState(() => ({ task: null }));
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

describe('任务受理与取消', () => {
  it('使用受理的运行 ID 停止准备，并忽略迟到的启动事件', async () => {
    let push: (event: BackendEvent) => void = () => {};
    const request = vi.fn(async () => undefined as never);
    const off = connectBackend({ request, subscribe(listener) { push = listener; return () => {}; } });
    push(preparing);
    expect(getState().task).toMatchObject({ runId: 'run', status: 'preparing', round: 0 });
    await stopTask();
    expect(request).toHaveBeenCalledWith('task.stop', { runId: 'run' });
    push({ ...preparing, type: 'run.started' });
    expect(getState().task?.status).toBe('cancelling');
    push({ type: 'run.stopped', report: { runId: 'run', round: 0, phase: 'idle', code: 'user', title: '', detail: '',
      evidence: [], candidateIds: [], suggestions: [], inputsStopped: true, controllerNeutral: { status: 'notNeeded' } } });
    expect(getState().task?.report?.controllerNeutral?.status).toBe('notNeeded');
    off();
  });

  it('按请求标识和配置版本丢弃过期预检结果', () => {
    const reply = { requestId: 'old', configRevision: 1, items: [] };
    expect(preflightItems(reply, 'old', 1)).toEqual([]);
    expect(preflightItems(reply, 'new', 1)).toBeUndefined();
    expect(preflightItems(reply, 'old', 2)).toBeUndefined();
  });

  it('样例后端取消准备后不再启动任务', async () => {
    vi.useFakeTimers();
    vi.stubGlobal('Image', class {});
    vi.stubGlobal('window', { setTimeout, setInterval });
    const backend = new SampleBackend();
    const events: BackendEvent[] = [];
    const configRequest = backend.request('tid.getConfig', {});
    await vi.advanceTimersByTimeAsync(150);
    const config = await configRequest;
    const off = backend.subscribe((event) => events.push(event));
    const start = backend.request('tid.start', { config });
    await vi.advanceTimersByTimeAsync(150);
    const { runId } = await start;
    expect(events).toContainEqual(expect.objectContaining({ type: 'run.preparing', runId }));
    const stop = backend.request('task.stop', { runId });
    await vi.advanceTimersByTimeAsync(150);
    await stop;
    await vi.advanceTimersByTimeAsync(500);
    expect(events.some((event) => event.type === 'run.started')).toBe(false);
    expect(events).toContainEqual(expect.objectContaining({ type: 'run.stopped', report: expect.objectContaining({ runId, round: 0 }) }));
    off();
  });

  // SPEC-22/LOCK：成功受理是保存边界，预检失败和随后被拒绝的第二份草稿都不得写入。
  it.each(['preflight', 'busy'])('样例 TID 启动拒绝时保留上一次有效目标池 %s', async (stage) => {
    vi.useFakeTimers();
    vi.stubGlobal('Image', class {});
    vi.stubGlobal('window', { setTimeout, setInterval });
    const backend = new SampleBackend();
    const original = { ...backend.tid, targets: [123456] };
    const first = backend.request(stage === 'busy' ? 'tid.start' : 'tid.saveConfig', { config: original });
    await vi.advanceTimersByTimeAsync(150);
    await first;
    const draft = { ...original, targets: stage === 'busy' ? [456789] : [] };
    const failed = expect(backend.request('tid.start', { config: draft })).rejects.toThrow(
      stage === 'busy' ? '已有任务正在运行' : '启动条件未满足',
    );
    await Promise.all([failed, vi.advanceTimersByTimeAsync(150)]);
    expect(backend.tid).toEqual(original);
    backend.dispose();
  });
});


it('显示 IPC 序列化的中文错误和容量操作提示', () => {
  expect(errorText({ message: '当前结果超过上限。', guidance: '请按 Adv 排序。' }))
    .toBe('当前结果超过上限。 请按 Adv 排序。');
  expect(errorText({ message: '超限。请按 Adv 排序。', guidance: '请按 Adv 排序。' })).toBe('超限。请按 Adv 排序。');
  expect(errorText(new Error('关闭失败'))).toBe('关闭失败');
});
