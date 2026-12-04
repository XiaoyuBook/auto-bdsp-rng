import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { BackendEvent, Commands, ControllerKeyboard, RoundSummary } from '../contract/types';
import { SampleBackend } from '../sample/backend';
import { connectBackend, getState, setState, syncControllerKeyboard } from '../store';

beforeEach(() => {
  vi.useFakeTimers();
  vi.stubGlobal('Image', class {});
  vi.stubGlobal('window', { setTimeout, setInterval });
});

afterEach(() => {
  setState(() => ({ controllerKeyboard: null }));
  vi.clearAllTimers();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

async function request<K extends keyof Commands>(backend: SampleBackend, cmd: K, payload: Commands[K]['req']) {
  const result = backend.request(cmd, payload);
  void result.catch(() => {});
  await vi.advanceTimersByTimeAsync(150);
  return result;
}

it('预览两个开关可独立保存，并在新窗口恢复', async () => {
  const storage = new Map<string, string>();
  vi.stubGlobal('localStorage', {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
  });
  const preview = new SampleBackend();
  await expect(request(preview, 'preview.prefs.set', { showOverlay: false })).resolves.toEqual({ alwaysOnTop: false, showOverlay: false });
  await expect(request(preview, 'preview.prefs.set', { alwaysOnTop: true })).resolves.toEqual({ alwaysOnTop: true, showOverlay: false });
  await expect(request(preview, 'preview.prefs.set', { zoomFactor: 0.8 } as never)).rejects.toThrow('预览展示偏好无效');
  await expect(request(new SampleBackend(), 'preview.prefs.get', {})).resolves.toEqual({ alwaysOnTop: true, showOverlay: false });
});

it('任务接管广播优先于迟到的启用响应，任务结束与重连不会覆盖停用状态', async () => {
  let push: (event: BackendEvent) => void = () => {};
  let resolveKeyboard!: (state: ControllerKeyboard) => void;
  const response = new Promise<ControllerKeyboard>((resolve) => { resolveKeyboard = resolve; });
  const off = connectBackend({
    request: () => response as Promise<never>,
    subscribe(listener) { push = listener; return () => {}; },
  });
  try {
    const pending = syncControllerKeyboard(true);
    push({ type: 'controller.keyboard', state: { enabled: false, available: true } });
    resolveKeyboard({ enabled: true, available: true });
    await pending;
    push({ type: 'script.state', state: { status: 'idle' } });
    push({ type: 'devices', devices: { video: { status: 'disconnected' }, easycon: { status: 'connected' }, ports: [], cameras: [] } });
    expect(getState().controllerKeyboard).toEqual({ enabled: false, available: true });
  } finally {
    off();
  }
});

it('脚本接管停用键盘，暂停等待冻结，无效草稿可修正后继续', async () => {
  const backend = new SampleBackend();
  const events: BackendEvent[] = [];
  backend.subscribe((event) => events.push(event));
  const script = () => events.filter((event) => event.type === 'script.state').at(-1)?.state;
  const path = '我的/高级.txt';
  const prefix = '$items = [1, 2]\nPRINT "native"\nA DOWN\nWAIT 20000\n';
  await request(backend, 'controller.setKeyboard', { enabled: true });
  await request(backend, 'scripts.run', { path, text: prefix + 'PRINT "old"' });
  expect(events).toContainEqual({ type: 'controller.keyboard', state: { enabled: false, available: true } });
  await vi.advanceTimersByTimeAsync(500);
  await request(backend, 'scripts.pause', {});
  await vi.advanceTimersByTimeAsync(400);
  expect(script()).toMatchObject({ status: 'paused', canPause: true, line: 4, source: path });
  const remaining = script()?.waitLeftMs;
  expect(remaining).toBeGreaterThan(0);
  await vi.advanceTimersByTimeAsync(500);
  expect(script()?.waitLeftMs).toBe(remaining);
  await expect(request(backend, 'scripts.resume', { text: prefix + 'PRINT "new' })).resolves.toMatchObject({ ok: false, reason: expect.stringContaining('第 5 行') });
  expect(script()).toMatchObject({ status: 'paused', waitLeftMs: remaining });
  await expect(request(backend, 'scripts.resume', { text: prefix + 'PRINT "new"' })).resolves.toEqual({ ok: true });
  await vi.advanceTimersByTimeAsync(21_000);
  const output = events.flatMap((event) => event.type === 'log' && event.entry.source === 'script' ? [event.entry.text] : []);
  expect(output.filter((text) => text === '"native"')).toHaveLength(1);
  expect(output.filter((text) => text === '"new"')).toHaveLength(1);
  expect(output).not.toContain('"old"');
  await expect(request(backend, 'controller.getKeyboard', {})).resolves.toMatchObject({ enabled: false });
});

it('清空后活跃轮次继续接收更新，但此后不会进入已展示历史', () => {
  const push = (event: BackendEvent) => emit(event);
  let emit: (event: BackendEvent) => void = () => {};
  const off = connectBackend({ request: async () => undefined as never, subscribe(listener) { emit = listener; return () => {}; } });
  const round = (round: number): RoundSummary => ({ runId: 'run', round, kind: 'hunt', startedAt: round, outcome: 'running',
    frozen: { species: 387, delay: 74, strategy: 'fixed', scriptWaitFrames: 0 }, candidateCount: 0, warnings: [], researchCount: 0 });
  try {
    push({ type: 'run.started', runId: 'run', kind: 'hunt', startPoint: 'script', loop: { kind: 'once' }, startedAt: 0 });
    push({ type: 'round.started', summary: round(1) });
    push({ type: 'round.started', summary: round(2) });
    expect(getState().task?.history.map((item) => item.round)).toEqual([1]);
    const revision = getState().recordsRevision;
    push({ type: 'records.cleared', throughRound: 2 });
    expect(getState().recordsRevision).toBe(revision + 1);
    expect(getState().task).toMatchObject({ summary: { round: 2 }, history: [] });
    push({ type: 'round.updated', summary: { ...round(2), outcome: 'reverseGuard' } });
    expect(getState().task?.summary?.outcome).toBe('reverseGuard');
    push({ type: 'round.started', summary: round(3) });
    expect(getState().task?.history).toEqual([]);
    push({ type: 'round.started', summary: round(4) });
    expect(getState().task?.history.map((item) => item.round)).toEqual([3]);
  } finally {
    off();
    setState(() => ({ task: null }));
  }
});

it('清空轮次与候选分页后，可以读取下一次运行的新候选', async () => {
  const backend = new SampleBackend();
  backend.applyScene('guard');
  const rounds = await request(backend, 'records.rounds', {});
  const [first, second] = rounds.filter(({ candidateCount }) => candidateCount > 5).map(({ runId, round }) => ({ runId, round }));
  for (const key of [first, second]) {
    const [snapshot] = await request(backend, 'records.snapshots', key);
    expect(snapshot.rawCount).toBeGreaterThan(5);
    const page = await request(backend, 'records.candidates', { ...key, snapshotId: snapshot.snapshotId, offset: 5, limit: 5 });
    expect(page.rows).toHaveLength(5);
  }
  await expect(request(backend, 'records.clear', {})).resolves.toEqual({ cleared: rounds.length });
  await expect(request(backend, 'records.rounds', {})).resolves.toEqual([]);
  for (const key of [first, second]) {
    await expect(request(backend, 'records.snapshots', key)).resolves.toEqual([]);
    await expect(request(backend, 'records.candidates', { ...key, offset: 5, limit: 5 })).resolves.toEqual({ total: 0, rows: [] });
  }
  backend.applyScene('starter');
  const current = await request(backend, 'records.rounds', {});
  const { runId, round } = current[0];
  const page = await request(backend, 'records.candidates', { runId, round, offset: 0, limit: 5 });
  expect(page.rows).toHaveLength(5);
});
