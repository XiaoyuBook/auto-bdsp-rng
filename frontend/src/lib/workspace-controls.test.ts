import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { BackendEvent, Commands, ControllerKeyboard, RoundSummary } from '../contract/types';
import { SampleBackend } from '../sample/backend';
import { closeVirtualPad, connectBackend, getState, handleVirtualPadShortcut, openVirtualPad, showRecordingPad, setState, setUi, syncControllerKeyboard, toggleVirtualPad } from '../store';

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

const escapeKey = (patch: Partial<KeyboardEvent> = {}) => ({
  key: 'Escape', preventDefault: vi.fn(), ...patch,
}) as unknown as KeyboardEvent;

it.each([
  ['浮窗关闭按钮', closeVirtualPad],
  ['伊机控菜单和命令面板', toggleVirtualPad],
  ['Ctrl+Esc', () => handleVirtualPadShortcut(escapeKey({ ctrlKey: true }))],
] as const)('%s 关闭手柄并发送一次关闭命令', async (_entry, close) => {
  const backend = new SampleBackend();
  const off = connectBackend(backend);
  const commands = vi.spyOn(backend, 'request');
  try {
    await request(backend, 'controller.setKeyboard', { enabled: true });
    await request(backend, 'scripts.record', { action: 'start' });
    setUi({ pad: true });
    close();
    closeVirtualPad(); // A second close while the first request is pending must be a no-op.
    expect(getState().ui.pad).toBe(false);
    await vi.advanceTimersByTimeAsync(150);
    expect(getState().controllerKeyboard?.enabled).toBe(false);
    expect(getState().script.recording).toBe('off');
    expect(commands.mock.calls.filter(([cmd]) => cmd === 'controller.closeGamepad')).toEqual([['controller.closeGamepad', {}]]);
    expect(commands.mock.calls.filter(([cmd]) => cmd === 'controller.toggleKeyboard')).toHaveLength(0);
    const lines = getState().recordedSeq;
    await vi.advanceTimersByTimeAsync(2000);
    expect(getState().recordedSeq - lines).toBe(0);
  } finally {
    off();
  }
});

it.each([toggleVirtualPad, openVirtualPad])('手动开窗成功后启用，自动显示保留待机或已启用状态', async (open) => {
  const backend = new SampleBackend();
  const off = connectBackend(backend);
  const commands = vi.spyOn(backend, 'request');
  const original = getState();
  try {
    setState(() => ({ devices: backend.devices, controllerKeyboard: { enabled: false, available: true } }));
    setUi({ pad: false });
    open();
    expect(getState().ui.pad).toBe(false);
    expect(commands.mock.calls).toEqual([['controller.openGamepad', {}]]);
    await vi.advanceTimersByTimeAsync(300);
    expect(commands.mock.calls).toEqual([
      ['controller.openGamepad', {}],
      ['controller.setKeyboard', { enabled: true }],
    ]);
    expect(getState().ui.pad).toBe(true);
    expect(getState().controllerKeyboard?.enabled).toBe(true);
    for (const enabled of [false, true]) {
      setState(s => ({ controllerKeyboard: { enabled, available: true }, script: { ...s.script, recording: 'on' } }));
      commands.mockClear();
      const recording = showRecordingPad();
      await vi.advanceTimersByTimeAsync(150);
      await recording;
      expect(commands.mock.calls).toEqual([['controller.openGamepad', {}]]);
      expect(getState().controllerKeyboard?.enabled).toBe(enabled);
    }
  } finally { off(); setState(() => original); }
});

it('无设备、平台不支持或租约占用时，手动打开不接管键盘', async () => {
  const backend = new SampleBackend();
  const off = connectBackend(backend);
  const commands = vi.spyOn(backend, 'request');
  const original = getState();
  try {
    for (const [status, available, busy] of [['disconnected', false, false], ['connected', false, false], ['connected', true, true]] as const) {
      setState(s => ({
        devices: { ...backend.devices, easycon: { status } },
        controllerKeyboard: { enabled: false, available },
        script: { ...s.script, status: busy ? 'running' : 'idle' },
      }));
      commands.mockClear();
      const open = openVirtualPad();
      await vi.advanceTimersByTimeAsync(150);
      await open;
      expect(commands.mock.calls).toEqual(status === 'connected' ? [['controller.openGamepad', {}]] : []);
      expect(getState().controllerKeyboard?.enabled).toBe(false);
    }
  } finally { off(); setState(() => original); }
});

it.each(['controller.openGamepad', 'controller.setKeyboard'])('浮窗 %s 失败回滚，随后可重试', async (failure) => {
  const original = getState();
  let fail = true;
  const request = vi.fn(async (command: string) => {
    if (fail && command === failure) throw new Error('fixture');
    return (command === 'controller.openGamepad' ? { open: true } : { enabled: true, available: true }) as never;
  });
  const off = connectBackend({ request, subscribe: () => () => {} });
  try {
    setUi({ pad: false });
    setState(s => ({ devices: { ...s.devices, easycon: { status: 'connected' } }, controllerKeyboard: { enabled: false, available: true } }));
    await openVirtualPad();
    expect(getState().ui.pad).toBe(false);
    expect(request.mock.calls.map(([cmd]) => cmd)).toEqual(failure === 'controller.openGamepad'
      ? [failure] : ['controller.openGamepad', failure, 'controller.closeGamepad']);
    fail = false;
    await openVirtualPad();
    expect(getState().ui.pad).toBe(true);
    expect(getState().controllerKeyboard?.enabled).toBe(true);
  } finally { off(); setState(() => original); }
});

it.each(['保持打开', '回执前', '回执后'])('Tauri 浮窗的最终状态遵循真实关闭事件：%s', async timing => {
  const original = getState();
  let push!: (event: BackendEvent) => void;
  let opened!: () => void;
  let reply!: () => void;
  const visible = new Promise<void>(resolve => { opened = resolve; });
  const response = new Promise<void>(resolve => { reply = resolve; });
  const off = connectBackend({
    subscribe(listener) { push = listener; return () => {}; },
    async request(command) {
      if (command !== 'controller.openGamepad') return undefined as never;
      opened();
      await response;
      return { open: true, keyboard: { enabled: true, available: true } } as never;
    },
  }, { mainTauriWindow: true });
  try {
    setState(s => ({ connected: true, devices: { ...s.devices, easycon: { status: 'connected' } } }));
    setUi({ pad: false });
    const opening = openVirtualPad();
    await visible;
    const close = () => {
      push({ type: 'controller.keyboard', state: { enabled: false, available: false } });
      push({ type: 'controller.gamepadClosed' });
    };
    if (timing === '回执前') close();
    reply();
    await opening;
    if (timing === '回执后') close();
    expect(getState().ui.pad).toBe(timing === '保持打开');
    expect(getState().controllerKeyboard?.enabled).toBe(timing === '保持打开');
  } finally { reply(); off(); setState(() => original); }
});

it('Esc 切换启用与待机，按住时不重复切换，收到后台关闭事件时隐藏浮窗', async () => {
  let push: (event: BackendEvent) => void = () => {};
  const backend = new SampleBackend();
  const off = connectBackend({ request: backend.request.bind(backend), subscribe(listener) { push = listener; return backend.subscribe(listener); } });
  const devices = await request(backend, 'devices.list', {});
  try {
    setState(() => ({ devices, controllerKeyboard: { enabled: false, available: true } }));
    setUi({ pad: true, popover: null, modal: null });
    expect(handleVirtualPadShortcut(escapeKey())).toBe(true);
    await vi.advanceTimersByTimeAsync(150);
    expect(getState().controllerKeyboard?.enabled).toBe(true);
    expect(handleVirtualPadShortcut(escapeKey({ repeat: true }))).toBe(true);
    await vi.advanceTimersByTimeAsync(150);
    expect(getState().controllerKeyboard?.enabled).toBe(true);
    setUi({ popover: 'easycon' });
    expect(handleVirtualPadShortcut(escapeKey())).toBe(false);
    setUi({ popover: null });
    expect(handleVirtualPadShortcut(escapeKey())).toBe(true);
    await vi.advanceTimersByTimeAsync(150);
    expect(getState().controllerKeyboard?.enabled).toBe(false);
    expect(getState().ui.pad).toBe(true);
    push({ type: 'controller.gamepadClosed' });
    expect(getState().ui.pad).toBe(false);
    expect(handleVirtualPadShortcut(escapeKey())).toBe(false);
  } finally {
    off();
    setUi({ pad: false });
  }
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

it('脚本样例只回放状态，暂停和停止会保持租约一致', async () => {
  const backend = new SampleBackend();
  const events: BackendEvent[] = [];
  backend.subscribe((event) => events.push(event));
  const script = () => events.filter((event) => event.type === 'script.state').at(-1)?.state;
  const path = '我的/高级.txt';
  const source = 'PRINT "native"\nA DOWN\nWAIT 20000\n';

  await request(backend, 'controller.setKeyboard', { enabled: true });
  await request(backend, 'scripts.run', { path, text: source });
  expect(script()).toMatchObject({ status: 'running', canPause: true, line: 1, source: path });
  expect(events).toContainEqual(expect.objectContaining({ type: 'controller.keyboard', state: { enabled: false, available: true } }));
  expect(backend.devices.easycon.busyBy).toBe('editor');

  await request(backend, 'scripts.pause', {});
  await vi.advanceTimersByTimeAsync(400);
  expect(script()).toMatchObject({ status: 'paused', canPause: true, line: 1, source: path });
  await expect(request(backend, 'scripts.resume', { text: 'PRINT "invalid' })).resolves.toMatchObject({ ok: false });
  expect(script()?.status).toBe('paused');
  await expect(request(backend, 'scripts.resume', { text: source })).resolves.toEqual({ ok: true });
  expect(script()?.status).toBe('running');

  await request(backend, 'scripts.stop', {});
  await vi.advanceTimersByTimeAsync(400);
  expect(script()?.status).toBe('idle');
  expect(backend.devices.easycon.busyBy).toBeNull();
});

it.each(['hunt', 'tid'] as const)('%s 接管和结束不会自动恢复键盘，Esc 可主动重新启用', async (kind) => {
  const backend = new SampleBackend();
  const off = connectBackend(backend);
  try {
    setState(() => ({ devices: backend.devices, task: null }));
    setUi({ pad: true, popover: null, modal: null });
    await request(backend, 'controller.setKeyboard', { enabled: true });
    // SPEC-LOCK/29：接管应结束当前录制，整个准备和运行阶段不能经另一条命令恢复录制。
    await request(backend, 'scripts.record', { action: 'start' });
    // SPEC-05：样例预检会验证脚本文件，接管用例应选用内置撞闪脚本。
    const { runId } = kind === 'hunt'
      ? await request(backend, 'hunt.start', { config: { ...backend.hunt, scripts: { ...backend.hunt.scripts, shiny: '阿尔宙斯.txt' } } })
      : await request(backend, 'tid.start', { config: backend.tid });
    expect(getState().task?.status).toBe('preparing');
    expect(getState().controllerKeyboard?.enabled).toBe(false);
    expect(getState().script.recording).toBe('off');
    await expect(backend.request('scripts.record', { action: 'start' })).rejects.toThrow('录制');
    handleVirtualPadShortcut(escapeKey());
    await vi.advanceTimersByTimeAsync(500);
    expect(getState().task?.status).toBe('running');
    expect(getState().controllerKeyboard?.enabled).toBe(false);
    // 录制已经由接管结束，迟到的 resume 在 off 状态无效。
    await backend.request('scripts.record', { action: 'resume' });
    await expect(backend.request('scripts.record', { action: 'start' })).rejects.toThrow('录制');
    expect(getState().script.recording).toBe('off');
    await request(backend, 'task.stop', { runId });
    await vi.advanceTimersByTimeAsync(1500);
    expect(getState().task?.status).toBe('stopped');
    expect(getState().controllerKeyboard?.enabled).toBe(false);
    handleVirtualPadShortcut(escapeKey());
    await vi.advanceTimersByTimeAsync(150);
    expect(getState().controllerKeyboard?.enabled).toBe(true);
    await request(backend, 'scripts.record', { action: 'start' });
    expect(getState().script.recording).toBe('on');
    await request(backend, 'scripts.record', { action: 'stop' });
  } finally {
    off();
    setState((s) => ({ ui: { ...s.ui, pad: false }, task: null }));
  }
});

it.each([{ throughRound: 2 }, { runId: 'run', round: 2 }])('清理 %o 后继续接收摘要更新，下一轮不会恢复已删除历史', (scope) => {
  // SPEC-LOOP：轮间清理只能影响已归档的指定轮次，末轮摘要仍允许接收判定结果。
  let push!: (event: BackendEvent) => void;
  const off = connectBackend({ request: async () => undefined as never, subscribe(listener) { push = listener; return () => {}; } });
  const round = (round: number): RoundSummary => ({ runId: 'run', round, kind: 'hunt', startedAt: round, outcome: 'running',
    frozen: { species: 387, delay: 74, strategy: 'fixed', scriptWaitFrames: 0 }, candidateCount: 0, warnings: [], researchCount: 0 });
  try {
    push({ type: 'run.started', runId: 'run', kind: 'hunt', startPoint: 'script', loop: { kind: 'once' }, startedAt: 0 });
    push({ type: 'round.started', summary: round(1) });
    push({ type: 'round.started', summary: round(2) });
    expect(getState().task?.history.map((item) => item.round)).toEqual([1]);
    const revision = getState().recordsRevision;
    push({ type: 'records.cleared', ...scope });
    expect(getState().recordsRevision).toBe(revision + 1);
    const retained = scope.round === 2 ? [1] : [];
    expect(getState().task?.summary?.round).toBe(2);
    expect(getState().task?.history.map((item) => item.round)).toEqual(retained);
    push({ type: 'round.updated', summary: { ...round(2), outcome: 'reverseGuard' } });
    expect(getState().task?.summary?.outcome).toBe('reverseGuard');
    push({ type: 'round.started', summary: round(3) });
    expect(getState().task?.history.map((item) => item.round)).toEqual(retained);
    push({ type: 'round.started', summary: round(4) });
    expect(getState().task?.history.map((item) => item.round)).toEqual([...retained, 3]);
  } finally {
    off();
    setState(() => ({ task: null }));
  }
});

it.each([
  ['停止前', { throughRound: 3 }], ['停止后', { throughRound: 3 }],
  ['停止前', { round: 3 }], ['停止后', { round: 3 }],
] as const)('在%s收到删除回执 %o 时，只清理命中的 TID 轮次并保留停机凭据', (order, scope) => {
  // SPEC-24/SPEC-LOOP：账本归档与停机广播之间可能收到单轮或批量清理，随后不应再显示被删行表。
  let push!: (event: BackendEvent) => void;
  const off = connectBackend({ request: async () => undefined as never, subscribe(listener) { push = listener; return () => {}; } });
  const runId = 'tid-run';
  const summary = (round: number): RoundSummary => ({ runId, round, kind: 'tid', startedAt: round, outcome: 'running',
    frozen: { species: 0, delay: 74, strategy: 'fixed', scriptWaitFrames: 0 }, candidateCount: 1, warnings: [], researchCount: 0 });
  const stop = () => push({ type: 'run.stopped', report: { runId, round: 3, phase: 'naming', code: 'completed',
    title: '已取名', detail: '', evidence: [], candidateIds: [], suggestions: [] } });
  try {
    push({ type: 'run.started', runId, kind: 'tid', startPoint: 'script', loop: { kind: 'infinite' }, startedAt: 0 });
    for (const round of [1, 2, 3]) push({ type: 'round.started', summary: summary(round) });
    const rows: BackendEvent = { type: 'tid.rows', runId, round: 3, total: 12, matches: [11] };
    const item = { runId, round: 3, id: 1, ts: 1, phase: 'naming', kind: 'info', text: '取名' } as const;
    push(rows);
    push({ type: 'timeline', item });
    push({ type: 'naming.result', result: { runId, round: 3, status: 'done', targetTid: 1, targetAdv: 11, triggerAdv: 10, actualAdv: 10, waitedMs: 1 } });
    push({ type: 'records.cleared', runId: 'other', round: 3 });
    const exact = 'round' in scope;
    push({ type: 'records.cleared', runId, ...(exact ? { round: 2 } : { throughRound: 1 }) });
    expect(getState().task).toMatchObject({ tidMatches: [11], history: [{ round: exact ? 1 : 2 }], timeline: [item] });
    push({ type: 'run.releasing', runId });
    if (order === '停止后') stop();
    push({ type: 'records.cleared', runId, ...scope });
    push(rows);
    push({ type: 'timeline', item });
    if (order === '停止前') stop();
    expect(getState().task?.tidMatches).toBeUndefined();
    expect(getState().task).toMatchObject({ status: 'stopped', report: { title: '已取名' }, naming: { status: 'done' },
      summary: { round: 3 }, history: exact ? [{ round: 1 }] : [], timeline: [] });
  } finally {
    off();
    setState(() => ({ task: null }));
  }
});

it('清空只卸载已停止且轮次匹配的自动 TID 行表，保留活跃和手动生成的表', async () => {
  const backend = new SampleBackend();
  const off = connectBackend(backend);
  try {
    backend.applyScene('tid');
    const { runId, round } = getState().task!;
    const active = { runId, round, offset: 0, limit: 1 };
    const { tableId } = await request(backend, 'tid.table.generate', { seed0: '1', seed1: '2', range: 4 });
    const manual = { tableId, offset: 0, limit: 5 };
    const rows = await request(backend, 'tid.rows', active);
    const matches = getState().task?.tidMatches;
    expect(rows.rows).toHaveLength(1);
    expect(matches?.length).toBeGreaterThan(0);
    const revision = getState().recordsRevision;
    // SPEC-LOOP：真实账本只清除第一轮，活跃轮摘要和表保留到下一次清理。
    await expect(request(backend, 'records.clear', { runId })).resolves.toEqual({ cleared: 1 });
    await expect(request(backend, 'records.rounds', { runId })).resolves.toMatchObject([{ runId, round }]);
    expect(getState().recordsRevision).toBe(revision + 1);
    expect(getState().task?.tidMatches).toBe(matches);
    await expect(request(backend, 'tid.rows', active)).resolves.toEqual(rows);
    await expect(request(backend, 'tid.rows', { ...active, round: round - 1 })).resolves.toEqual({ total: 0, rows: [] });
    await request(backend, 'task.stop', { runId });
    await vi.advanceTimersByTimeAsync(1500);
    expect(getState().task?.status).toBe('stopped');
    await request(backend, 'records.clear', { runId: 'another-run' });
    expect(getState().task?.tidMatches).toBe(matches);
    await expect(request(backend, 'records.clear', {})).resolves.toEqual({ cleared: 1 });
    expect(getState().task?.tidMatches).toBeUndefined();
    await expect(request(backend, 'tid.rows', active)).resolves.toEqual({ total: 0, rows: [] });
    for (const name of ['tid.table.copy', 'tid.table.export'] as const) {
      await expect(request(backend, name, { runId, round })).resolves.toEqual({ rows: 0 });
    }
    await expect(request(backend, 'tid.rows', manual)).resolves.toMatchObject({ total: 5 });
  } finally {
    off();
    setState(() => ({ task: null }));
  }
});

// SPEC-09：预览的样本号取自毫秒时间。两个模式的相同轮号不能共享划除标记，旧调用优先唯一匹配。
it.each([false, true])('样例划除只影响指定的模式，重号时旧调用使用已保存模式 %s', async (saved) => {
  const backend = new SampleBackend();
  backend.applyScene('starterUnknown');
  const species = 387;
  const samples = async (starter: boolean) => (await request(backend, 'hunt.delaySamples', { species, starter, offset: 0, limit: 10 })).rows;
  const [latest, earlier] = await samples(true);
  // 同一时间再回放普通反查。只有已知读数来自夹具，读写全部走实际命令。
  vi.setSystemTime(latest.round);
  backend.hunt.starterAuto = false;
  backend['startHuntRun']('ordinary');
  backend['updateRound']({ actualDelay: 68 });
  backend.hunt.starterAuto = saved;
  const change = { species, round: latest.round, excluded: true };
  for (const starter of [false, true]) {
    await request(backend, 'hunt.setDelaySampleExcluded', { ...change, starter });
    expect((await samples(starter))[0].excluded).toBe(true);
    expect((await samples(!starter))[0].excluded).toBe(false);
    await request(backend, 'hunt.setDelaySampleExcluded', { ...change, starter, excluded: false });
  }
  await request(backend, 'hunt.setDelaySampleExcluded', change);
  await request(backend, 'hunt.setDelaySampleExcluded', { ...change, round: earlier.round });
  expect((await samples(true)).map((row) => row.excluded)).toEqual([saved, true]);
  expect((await samples(false)).map((row) => row.excluded)).toEqual([!saved]);
  await request(backend, 'hunt.clearDelaySamples', { species });
  expect(await samples(false)).toEqual([]);
  expect(await samples(true)).toEqual([]);
  await expect(request(backend, 'hunt.setDelaySampleExcluded', change)).rejects.toThrow('已清除');
});

// SPEC-09/LOOP：会话历史与 Delay 样本清理是两个独立操作，按各自入口清理。
it('清空轮次不清除样例反查样本，划除结果保留到按物种清空', async () => {
  const backend = new SampleBackend();
  backend.applyScene('guard');
  const query = { species: 493, starter: false, offset: 0, limit: 10 };
  const page = () => request(backend, 'hunt.delaySamples', query);
  const { rows } = await page();
  expect(rows.map((row) => row.candidates)).toEqual([[81], [79]]);
  await request(backend, 'hunt.setDelaySampleExcluded', { species: 493, starter: false, round: rows[0].round, excluded: true });
  await request(backend, 'records.clear', {});
  expect(await request(backend, 'records.rounds', {})).toEqual([]);
  expect((await page()).rows.map((row) => row.excluded)).toEqual([true, false]);
  await request(backend, 'hunt.clearDelaySamples', { species: 387 });
  expect((await page()).total).toBe(2);
  await request(backend, 'hunt.clearDelaySamples', { species: 493 });
  expect((await page()).total).toBe(0);
});

// SPEC-19：样例也要在同一轮保留原候选与追加的反查行，定位失败不得复制空摘要覆盖剪贴板。
it('反查证据按快照行号定位，锁定帧同号仍有独立候选 ID', async () => {
  const backend = new SampleBackend();
  const writeText = vi.fn();
  vi.stubGlobal('navigator', { clipboard: { writeText } });
  backend.applyScene('guard');
  const rounds = await request(backend, 'records.rounds', {});
  const seen = new Set<string>();
  for (const { runId, round } of rounds) {
    const key = { runId, round };
    const [snapshot] = await request(backend, 'records.snapshots', key);
    const page = await request(backend, 'records.candidates', { ...key, offset: 0, limit: 100 });
    for (const row of page.rows) {
      expect(seen.has(row.id)).toBe(false);
      seen.add(row.id);
    }
    const report = await request(backend, 'records.stopReport', key);
    if (report?.code !== 'reverseGuard') continue;
    const { snapshotId } = snapshot;
    const [proof] = await request(backend, 'records.reverseEvidence', { snapshotId });
    expect(proof?.matchKind).toBe('unique');
    const hit = proof.rows![0];
    expect(report.candidateIds).toEqual([hit.id]);
    expect(page.rows.filter((row) => row.adv === hit.adv).map((row) => row.source)).toEqual(['normal', 'reverse']);
    expect(hit.rowId).not.toBe(hit.id);
    const selected = { ...key, snapshotId, rowId: hit.rowId! };
    const located = await request(backend, 'records.candidates', { ...selected, offset: 0, limit: 1 });
    expect(located.rows).toEqual([hit]);
    expect(page.rows[located.foundIndex!]).toEqual(hit);
    await expect(request(backend, 'records.copy', selected)).resolves.toEqual({ rows: 1 });
    expect(writeText).toHaveBeenCalledWith(expect.stringContaining('unique'));
    await expect(request(backend, 'records.copy', { ...selected, rowId: 'absent' })).resolves.toEqual({ rows: 0 });
  }
  expect(writeText).toHaveBeenCalledTimes(1);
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


// 属性回归：任一浏览器场景都只回放固定事件，不能启动前端计时器或 RNG 推进。
it.each([
  ['setup', null], ['fresh', null], ['capture', 'capture'], ['waiting', 'waitTrigger'], ['shiny', 'shiny'], ['ocr', 'ocr'],
  ['guard', 'reverseGuard'], ['starter', 'starterDialog'], ['starterUnknown', 'starterUnknown'],
  ['tid', 'waitTrigger'], ['tidDone', 'completed'],
] as const)('场景 %s 只发固定快照，经过时间不产生新进度', async (scene, expected) => {
  const backend = new SampleBackend();
  const events: BackendEvent[] = [];
  backend.subscribe((event) => events.push(event));
  backend.applyScene(scene);
  expect(events.map((event) => event.type)).toContain('progress.clear');
  const stop = events.filter((event) => event.type === 'run.stopped').at(-1);
  const phase = events.filter((event) => event.type === 'phase').at(-1);
  expect(stop?.report.code ?? phase?.phase ?? null).toBe(expected);
  const snapshots = events.filter((event) => event.type === 'progress');
  expect(snapshots).toHaveLength(expected === 'waitTrigger' || expected === 'starterDialog' || expected === 'shiny' ? 1 : 0);
  if (snapshots.length) {
    const round = events.filter((event) => event.type === 'round.updated').at(-1)!.summary;
    const { progress } = snapshots[0];
    expect(progress).toMatchObject({ runId: round.runId, round: round.round, targetAdv: round.lockedAdv,
      triggerAdv: round.lockedAdv! - round.frozen.delay - round.frozen.scriptWaitFrames });
    // 撞闪场景停在刚到触发帧的最后一份采样，其余场景仍在等待。
    if (expected === 'shiny') expect(progress.currentAdv).toBe(progress.triggerAdv);
    else expect(progress.currentAdv).toBeLessThan(progress.triggerAdv);
    if (progress.targetEtaMs !== undefined) expect(progress.targetEtaMs).toBeGreaterThanOrEqual(progress.etaMs);
  }
  expect(backend['timers'].size).toBe(0);
  const first = structuredClone(events);
  await vi.advanceTimersByTimeAsync(300_000);
  expect(events).toEqual(first);
});

// SPEC-09: 固定视图必须自洽，锁定个体与徽标标明的命中组不能相互矛盾。
it.each(['waiting', 'ocr', 'guard'] as const)('%s 的候选与闪光、性格条件组一致', (scene) => {
  const backend = new SampleBackend();
  const events: BackendEvent[] = [];
  backend.subscribe((event) => events.push(event));
  backend.applyScene(scene);
  const candidate = events.find((event) => event.type === 'target.locked')!.candidate;
  const group = backend.hunt.target.groups[candidate.matchedGroups![0]];
  // 「星闪或方闪」同时接受两种闪光，按条件组的匹配口径核对。
  const accepts = { any: ['none', 'star', 'square'], none: ['none'], star: ['star'], square: ['square'], either: ['star', 'square'] };
  expect(accepts[group.shiny ?? 'any']).toContain(candidate.shiny);
  expect(group.natures).toContain(candidate.nature);
});

// SPEC-15: 托管只固定时序，样例应支持与桌面相同的截取模板入口。
it('样例御三家可截模板并保留锁定的 NPC 与时序字段', async () => {
  const backend = new SampleBackend();
  const seed = backend.seedConfigs.find((entry) => entry.kind === 'starter')!;
  expect(seed.locked).toEqual(['npc', 'advanced', 'onePkNpc']);
  const saved = await request(backend, 'config.saveSeed', { mode: 'update', config: { ...seed, threshold: 0.84, npc: 12 } });
  expect(saved).toMatchObject({ npc: seed.npc, advanced: seed.advanced, threshold: 0.84 });
});

// SPEC-LOOP/24：拼错范围或显式空值不能清空会话。单轮清理只广播该轮，保留其它轮的号码。
it('样例清理拒绝不完整范围且精确到单轮', async () => {
  const backend = new SampleBackend();
  backend.applyScene('tidDone');
  const before = await request(backend, 'records.rounds', {});
  expect(before).toHaveLength(2);
  const { runId } = before[0];
  const events: BackendEvent[] = [];
  backend.subscribe((event) => { if (event.type === 'records.cleared') events.push(event); });
  for (const scope of [[], { runID: 'other' }, { runId: null }, { round: 1 }, { runId, round: null }, { runId, rounds: 2 }, { snapshotId: 'other' }]) {
    await expect(request(backend, 'records.clear', scope as never)).rejects.toThrow();
    expect(await request(backend, 'records.rounds', {})).toEqual(before);
  }
  expect(events).toEqual([]);
  await expect(request(backend, 'records.clear', { runId, round: 1 })).resolves.toEqual({ cleared: 1 });
  expect(events).toEqual([{ type: 'records.cleared', runId, round: 1 }]);
  await expect(request(backend, 'records.rounds', {})).resolves.toMatchObject([{ runId, round: 2 }]);
  expect((await request(backend, 'tid.rows', { runId, round: 2, offset: 0, limit: 1 })).rows).toHaveLength(1);
});
