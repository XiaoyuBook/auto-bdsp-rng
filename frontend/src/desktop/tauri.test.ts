import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it, vi } from 'vitest';
import type { BackendEvent, Devices, SeedConfig, TidConfig } from '../contract/types';
import { beginSeedEdit, connectBackend, controllerOccupied, etaNow, getState, openEyeCanvas, setState, stopTask } from '../store';
import { SeedConfigField } from '../ui/SeedConfigEditor';
import { createDesktopBackend } from './backend';
import { TauriBackend, type TauriEvent, type TauriRuntime, type TauriSnapshot } from './tauri';

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (reason: unknown) => void;
  const promise = new Promise<T>((ok, fail) => { resolve = ok; reject = fail; });
  return { promise, resolve, reject };
}

function host() {
  let deliver: ((event: { payload: unknown }) => void) | undefined;
  const off = vi.fn();
  const registration = deferred<typeof off>();
  const listen = vi.fn((_event: string, handler: (event: { payload: unknown }) => void) => {
    deliver = handler;
    return registration.promise;
  });
  const invoke = vi.fn<(command: string, args?: Record<string, unknown>) => Promise<unknown>>();
  const runtime = { invokeApi: { invoke }, eventApi: { listen } } as TauriRuntime;
  return { runtime, invoke, listen, off, registration, send: (payload: BackendEvent | TauriEvent) => deliver!({ payload }) };
}

const hello: BackendEvent = { type: 'hello', sample: false, version: '1.0.0' };
const disconnected: Devices = { video: { status: 'disconnected' }, easycon: { status: 'disconnected' }, cameras: [], ports: [] };
const synthetic: Devices = {
  video: { status: 'connected', device: 'synthetic:live-blink', sourceId: '17', sourceWidth: 1920, sourceHeight: 1080 },
  easycon: { status: 'connected', port: 'VIRTUAL-EASYCON' }, cameras: ['synthetic:live-blink'], ports: ['VIRTUAL-EASYCON'],
};
const keyboard: BackendEvent = { type: 'controller.keyboard', state: { enabled: false, available: true } };
const log = (id: number): BackendEvent => ({ type: 'log', entry: { id, ts: 0, level: 'info', source: 'app', text: String(id) } });
const snapshot = (patch: Partial<TauriSnapshot> = {}): TauriSnapshot => ({ sessionEpoch: 'a', watermarks: {}, cursors: {}, snapshot: [hello], ...patch });
const starter: SeedConfig = {
  id: 'starter.json', kind: 'starter', roi: { x: 900, y: 480, w: 120, h: 80 }, threshold: 0.8, hasTemplate: false,
  npc: 1, advanced: { timeDelay: 0, advanceDelay: 41, advanceDelay2: 48, timelineNpc: -1, pokemonNpc: 2 }, onePkNpc: false,
  locked: ['npc', 'advanced', 'onePkNpc'], needsTemplateCapture: true, usedBy: [],
};

describe('Tauri 宿主适配器', () => {
  it('优先选择 Tauri，映射请求、编辑态、悬浮窗与独立预览命令', async () => {
    const h = host();
    h.invoke.mockResolvedValue(null);
    const backend = createDesktopBackend({ __TAURI_INTERNALS__: h.runtime.invokeApi, __TAURI__: { event: h.runtime.eventApi } } as unknown as Window)!;
    await backend.request('devices.connectVideo', { device: 'synthetic:live-blink', api: 'auto' });
    await backend.request('devices.connectEasyCon', { port: 'VIRTUAL-EASYCON' });
    await backend.request('controller.setTypingInInput', { typing: true });
    await backend.request('pad.move', { dx: 12, dy: -8, dragId: 'a' });
    await backend.openPreview();
    expect(h.invoke.mock.calls).toEqual([
      ['host_request', { command: 'devices.connectVideo', payload: { device: 'synthetic:live-blink', api: 'auto' } }],
      ['host_request', { command: 'devices.connectEasyCon', payload: { port: 'VIRTUAL-EASYCON' } }],
      ['host_request', { command: 'controller.setTypingInInput', payload: { typingInInput: true } }],
      ['host_request', { command: 'pad.move', payload: { dx: 12, dy: -8, dragId: 'a' } }],
      ['host_request', { command: 'preview.open', payload: {} }],
    ]);
  });

  it('监听注册成功后获取快照，以 BigInt 分别比较切片水位并分发原生事件', async () => {
    const h = host();
    const read = deferred<TauriSnapshot>();
    h.invoke.mockReturnValue(read.promise);
    const receive = vi.fn();
    const off = new TauriBackend(h.runtime).subscribe(receive);
    expect(h.listen).toHaveBeenCalledWith('backend-event', expect.any(Function));
    expect(h.invoke).not.toHaveBeenCalled();
    h.registration.resolve(h.off);
    await vi.waitFor(() => expect(h.invoke).toHaveBeenCalledWith('host_snapshot'));
    const old = { type: 'devices', devices: disconnected } as const;
    const live = { type: 'device.status', devices: synthetic } as const;
    h.send({ sessionEpoch: 'a', slice: 'devices', sliceSeq: '9007199254740993', event: old });
    h.send({ sessionEpoch: 'a', slice: 'devices', sliceSeq: '9007199254740994', event: live });
    h.send(keyboard);
    read.resolve(snapshot({ watermarks: { devices: '9007199254740993' }, snapshot: { events: [hello, old] } }));
    await vi.waitFor(() => expect(receive).toHaveBeenCalledTimes(4));
    h.send({ sessionEpoch: 'a', slice: 'devices', sliceSeq: '9007199254740994', event: live });
    expect(receive.mock.calls.flat()).toEqual([hello, old, {
      ...live, devices: { ...synthetic, video: { ...synthetic.video, previewUrl: 'http://bdsp-preview.localhost/live/17' } },
    }, keyboard]);
    off();
    h.send(keyboard);
    await vi.waitFor(() => expect(h.off).toHaveBeenCalledOnce());
    expect(receive).toHaveBeenCalledTimes(4);
  });

  // SPEC-LOCK、SPEC-LOOP：停止 IPC 和运行事件走不同通道。准备中与运行中各按一次停止，核验期间唯一的进度和重试。
  it.each(['hunt', 'starter', 'tid'] as const)('%s 停止请求失败恢复本轮最新进度，停机确认优先于迟到的错误', async kind => {
    const previous = getState();
    vi.useFakeTimers();
    const h = host();
    const run = { runId: 'stop', kind, startPoint: 'script', loop: { kind: 'infinite' }, startedAt: 1 } as const;
    h.invoke.mockResolvedValueOnce(snapshot({ events: [hello, { ...run, type: 'run.preparing' }] }));
    h.registration.resolve(h.off);
    const off = connectBackend(new TauriBackend(h.runtime));
    let seq = 0;
    const send = (event: BackendEvent) => h.send({ sessionEpoch: 'a', slice: 'run', sliceSeq: ++seq, event });
    const { runId } = run;
    const species = kind === 'starter' ? 387 : kind === 'tid' ? 0 : 483;
    try {
      await vi.advanceTimersByTimeAsync(0);
      for (const round of [1, 2]) {
        const pending = deferred<void>();
        h.invoke.mockReturnValueOnce(pending.promise);
        const stop = stopTask();
        await stopTask();
        expect(h.invoke).toHaveBeenCalledTimes(1 + round);
        expect(h.invoke).toHaveBeenLastCalledWith('host_request', { command: 'task.stop', payload: { runId } });
        if (round === 1) send({ ...run, type: 'run.started', startedAt: 2 });
        send({ type: 'round.started', summary: { runId, round, kind, startedAt: 2, outcome: 'running', candidateCount: 0,
          frozen: { delay: 8, strategy: 'fixed', species, scriptWaitFrames: 0 }, warnings: [], researchCount: 0 } });
        send({ type: 'phase', runId, round, phase: 'capture', label: '测种' });
        const blink = { type: 'capture.progress', runId, round, done: 7, total: kind === 'tid' ? 64 : 40, mode: kind === 'tid' ? 'tid' : 'seed' } as const;
        send(blink);
        send({ ...blink, round: round - 1, done: 26 });
        expect(getState().task?.status).toBe('cancelling');
        expect(controllerOccupied(getState())).toBe(true);
        const progress = { runId, round, at: Date.now(), baseAdv: 1, currentAdv: 42, targetAdv: 73, triggerAdv: 65, etaMs: 23000 };
        const wait = () => {
          send({ type: 'phase', runId, round, phase: 'waitTrigger', label: '等待触发' });
          send({ type: 'progress', progress });
          send({ type: 'progress', progress: { ...progress, runId: 'old', currentAdv: 99 } });
        };
        if (round === 2) wait();
        pending.reject({ message: '未送达' });
        await stop;
        expect.soft(getState().task).toMatchObject({ status: 'running', startedAt: 2, round, summary: { round } });
        expect.soft(getState().toasts.at(-1)?.text).toBe('停止请求失败：未送达');
        if (round === 1) {
          expect.soft(getState().task?.capture?.done).toBe(7);
          wait();
        }
        expect.soft(getState().task?.progress).toMatchObject(progress);
      }
      const last = deferred<void>();
      h.invoke.mockReturnValueOnce(last.promise);
      const stopped = stopTask();
      // 任何一个停机事件都可能先于 IPC 错误到达，包括设备掉线直接送达的报告。
      if (kind === 'hunt') send({ type: 'run.stopping', runId, by: 'user' });
      if (kind === 'starter') send({ type: 'run.releasing', runId });
      if (kind === 'tid') send({ type: 'run.stopped', report: { runId, round: 2, phase: 'waitTrigger', code: 'deviceLost',
        title: '设备断开', detail: '', evidence: [], candidateIds: [], suggestions: [] } });
      send({ type: 'capture.progress', runId, round: 2, done: 32, total: 40, mode: 'seed' });
      last.reject(new Error('迟到的错误'));
      await stopped;
      expect(getState().task?.status).toBe(kind === 'tid' ? 'stopped' : 'releasing');
      if (kind === 'tid') expect(getState().deviceFault?.title).toBe('设备断开');
      expect(getState().task?.capture).toBeUndefined();
      expect(getState().toasts.at(-1)?.text).not.toContain('迟到的错误');
    } finally {
      off();
      setState(() => previous);
      vi.useRealTimers();
    }
  });

  // SPEC-LOCK：换代后运行编号、点击毫秒都能相同，旧错误不能解锁新请求或提示玩家重试。
  it('重连复用运行编号时仅本次停止失败能恢复按钮', async () => {
    const previous = getState();
    vi.useFakeTimers();
    const h = host();
    const run = { type: 'run.preparing', runId: 'same', kind: 'tid', startPoint: 'script', loop: { kind: 'once' }, startedAt: 1 } as const;
    const old = deferred<void>(), current = deferred<void>();
    h.invoke.mockResolvedValueOnce(snapshot({ events: [hello, run] })).mockReturnValueOnce(old.promise)
      .mockResolvedValueOnce(snapshot({ sessionEpoch: 'b', events: [hello, run] })).mockReturnValueOnce(current.promise);
    h.registration.resolve(h.off);
    const off = connectBackend(new TauriBackend(h.runtime));
    try {
      await vi.advanceTimersByTimeAsync(0);
      const first = stopTask();
      h.send({ sessionEpoch: 'b', slice: 'activity', sliceSeq: 1, event: hello });
      await vi.advanceTimersByTimeAsync(0);
      expect(getState().task?.status).toBe('preparing');
      const second = stopTask();
      old.reject(new Error('旧会话'));
      await first;
      expect.soft(getState().task?.status).toBe('cancelling');
      expect.soft(getState().toasts).toEqual(previous.toasts);
      current.reject(new Error('新会话'));
      await second;
      expect(getState().task).toMatchObject({ status: 'preparing', round: 0 });
      expect(getState().toasts.at(-1)?.text).toContain('新会话');
    } finally {
      off();
      setState(() => previous);
      vi.useRealTimers();
    }
  });

  // SPEC-03/14、对接契约 §3：快照和增量均从采样时刻倒数，收到重复事件也不能重开等待。
  it.each(['hunt', 'tid'] as const)('%s 重连和增量扣除传输耗时，时钟调整与乱序不改变已采样的 Adv', async kind => {
    const at = 1_700_000_000_000;
    vi.useFakeTimers({ now: at + 400, toFake: ['Date', 'performance'] });
    const previous = getState();
    const h = host();
    const progress = (sample: number, etaMs: number): BackendEvent => ({ type: 'progress', progress: {
      runId: 'eta', round: 1, at: sample, etaMs, baseAdv: 1, currentAdv: 10, triggerAdv: 11, targetAdv: 111,
    } });
    h.invoke.mockResolvedValue(snapshot({ watermarks: { run: 10 }, events: [hello,
      { type: 'run.started', runId: 'eta', kind, loop: { kind: 'once' }, startedAt: at - 100, startPoint: 'capture' },
      progress(at, 900),
    ] }));
    h.registration.resolve(h.off);
    const off = connectBackend(new TauriBackend(h.runtime));
    const send = (seq: number, event: BackendEvent) => h.send({ sessionEpoch: 'a', slice: 'run', sliceSeq: seq, event });
    const current = () => getState().task?.progress;
    try {
      await vi.advanceTimersByTimeAsync(0);
      expect.soft(etaNow(current(), Date.now())).toBe(500);
      expect.soft(etaNow(current())).toBe(500);
      vi.advanceTimersByTime(100);
      send(11, progress(at, 900));
      expect.soft(etaNow(current())).toBe(400);
      vi.advanceTimersByTime(300);
      send(13, progress(at + 500, 400));
      send(12, progress(at + 600, 555));
      expect(current()).toMatchObject({ at: at + 500, etaMs: 400 });
      expect.soft(etaNow(current())).toBe(100);
      // 收件后手动调钟不能改变这一拍的余量。接收下一拍时可重新对齐系统时间。
      vi.setSystemTime(at - 60_000);
      vi.advanceTimersByTime(50);
      expect.soft(etaNow(current())).toBe(50);
      vi.setSystemTime(at + 60_000);
      expect.soft(etaNow(current())).toBe(50);
      vi.advanceTimersByTime(50);
      expect(etaNow(current())).toBe(0);
      expect(current()?.currentAdv).toBe(10);
      vi.setSystemTime(at + 400);
      send(14, progress(at, 300));
      expect.soft(etaNow(current(), Date.now())).toBe(0);
      send(15, progress(at + 500, 300));
      expect(etaNow(current())).toBe(300);
      vi.advanceTimersByTime(100);
      expect(etaNow(current())).toBe(200);
      send(16, { type: 'progress.clear', runId: 'eta' });
      send(15, progress(at, 900));
      expect(current()).toBeUndefined();
    } finally {
      off();
      setState(() => previous);
      vi.useRealTimers();
    }
  });

  it.each(['快照前', '快照后', '再次读取期间'] as const)('浮窗最终呈现宿主当前键盘状态：切换发生于%s', async timing => {
    const states = [{ enabled: true, available: true }, { enabled: false, available: true }, { enabled: false, available: false }];
    const event = (state: typeof states[number]): BackendEvent => ({ type: 'controller.keyboard', state });
    for (const previous of states) for (const next of states.filter(value => value !== previous)) {
      const h = host();
      let current = previous;
      let reads = 0;
      h.invoke.mockImplementation(async command => {
        expect(command).toBe('host_snapshot');
        reads++;
        if (reads === 1 && timing !== '快照后') {
          h.send(event(previous)); // 在权威快照采样前收到的旧广播。
          current = next;
        }
        const captured = current;
        if (reads === 1 && timing === '快照后') { current = next; h.send(event(next)); }
        if (reads === 2 && timing === '再次读取期间') { current = previous; h.send(event(previous)); }
        return snapshot({ events: [hello, event(captured)] });
      });
      const original = getState();
      const off = connectBackend(new TauriBackend(h.runtime));
      try {
        h.registration.resolve(h.off);
        await new Promise(resolve => setTimeout(resolve, 0)); // 同步与所有已就绪 IPC 回执处理完成。
        expect(getState().controllerKeyboard, JSON.stringify({ previous, next, timing })).toEqual(current);
        expect(reads).toBe(2); // 无序号旧格式发生冲突时至多补读一次。
        h.send(event(next));
        expect(getState().controllerKeyboard).toEqual(next);
        h.send(event(previous));
        expect(getState().controllerKeyboard).toEqual(previous);
      } finally { off(); setState(() => original); }
    }
  });

  it.each([1, 2, 16])('键盘连续切换 %i 次时首个快照即完成初始化', async changes => {
    const h = host();
    const unresolved = deferred<TauriSnapshot>();
    const receive = vi.fn();
    const event = (revision: number) => ({ type: 'controller.keyboard' as const,
      state: { enabled: revision % 2 === 1, available: true, revision } });
    let reads = 0;
    h.invoke.mockImplementation(async () => {
      if (++reads > changes) return unresolved.promise;
      h.send(event(reads + 1)); // 每次读取快照之后、回执之前都发生新的切换。
      return snapshot({ events: [hello, event(reads)] });
    });
    const off = new TauriBackend(h.runtime).subscribe(receive);
    try {
      h.registration.resolve(h.off);
      await new Promise(resolve => setTimeout(resolve, 0));
      expect(receive.mock.calls.flat()).toContainEqual(hello);
      expect(reads).toBe(1);
      expect(receive.mock.lastCall?.[0]).toEqual(event(2));
      for (let n = 0; n < changes; n++) {
        h.send(event(n + 3));
        h.send(event(n + 2)); // 较晚到达的旧广播也不能倒退指示状态。
        expect(receive.mock.lastCall?.[0]).toEqual(event(n + 3));
      }
    } finally { off(); unresolved.resolve(snapshot()); }
  });

  it('快照和实时事件都不让原帧通告覆盖 /live，仍传递清屏和非实时源画面', async () => {
    const h = host();
    const frame = { frameId: '2', sourceId: '17', ts: 0, sourceWidth: 2, sourceHeight: 2, url: '' };
    const notice = { type: 'frame', frame } as const;
    h.invoke.mockResolvedValue(snapshot({ events: [{ type: 'devices', devices: synthetic }, notice] }));
    h.registration.resolve(h.off);
    const receive = vi.fn();
    const off = new TauriBackend(h.runtime).subscribe(receive);
    await vi.waitFor(() => expect(receive).toHaveBeenCalledTimes(1));
    h.send(notice);
    h.send({ type: 'frame.clear' });
    expect(receive.mock.calls.map(([e]) => e.type)).toEqual(['devices', 'frame.clear']);
    h.send({ type: 'device.status', devices: { ...synthetic, video: { ...synthetic.video, previewUrl: 'http://localhost/stream' } } });
    h.send(notice);
    expect(receive.mock.lastCall?.[0].frame.frameId).toBe('2');
    off();
  });

  it('按流比较日志、时间轴和录制游标，遇到 Ahead 时替换旧日志窗口', async () => {
    const h = host();
    h.invoke.mockResolvedValue(snapshot({ cursors: { log: 100, timeline: 3, recorded: 9 }, events: [hello, log(100)] }));
    h.registration.resolve(h.off);
    const receive = vi.fn();
    const off = new TauriBackend(h.runtime).subscribe(receive);
    await vi.waitFor(() => expect(receive).toHaveBeenCalledTimes(2));
    const timeline: BackendEvent = { type: 'timeline', item: { id: 4, runId: 'run', round: 1, ts: 0, phase: 'capture', kind: 'info', text: '捕获' } };
    const recorded: BackendEvent = { type: 'script.recorded', lines: ['WAIT 100'] };
    h.send({ sessionEpoch: 'a', cursor: 100, event: log(100) });
    h.send({ sessionEpoch: 'a', slice: 'run', sliceSeq: 50, cursor: 3, event: timeline });
    h.send({ sessionEpoch: 'a', cursor: 4, event: timeline });
    h.send({ sessionEpoch: 'a', cursor: 9, event: recorded });
    h.send({ sessionEpoch: 'a', cursor: 10, event: recorded });
    const gap: TauriEvent = { sessionEpoch: 'a', cursor: 2, gap: 'Ahead', event: log(2) };
    h.send(gap);
    h.send(log(3));
    h.send(gap);
    expect(receive.mock.calls.flat()).toEqual([hello, log(100), timeline, recorded, { type: 'log.reset', entries: [] }, log(2), log(3)]);
    off();
  });

  it('收到不同会话时读取新快照，清除旧读模型并忽略迟到旧事件', async () => {
    const h = host();
    h.invoke.mockResolvedValueOnce(snapshot({ events: [hello, log(100)] }))
      .mockResolvedValueOnce(snapshot({ sessionEpoch: 'b', cursors: { log: 1 }, events: [hello, log(1)] }));
    h.registration.resolve(h.off);
    const receive = vi.fn();
    const off = new TauriBackend(h.runtime).subscribe(receive);
    await vi.waitFor(() => expect(receive).toHaveBeenCalledTimes(2));
    h.send({ sessionEpoch: 'b', cursor: 2, event: log(2) });
    await vi.waitFor(() => expect(receive.mock.calls.flat()).toEqual([hello, log(100), { type: 'sync.reset' }, hello, log(1), log(2)]));
    h.send({ sessionEpoch: 'a', cursor: 101, event: log(101) });
    expect(h.invoke).toHaveBeenCalledTimes(2);
    off();
  });

  it('一个窗口在监听注册期间关闭时不会再拉快照', async () => {
    const h = host();
    const stop = new TauriBackend(h.runtime).subscribe(vi.fn());
    stop();
    h.registration.resolve(h.off);
    await vi.waitFor(() => expect(h.off).toHaveBeenCalledOnce());
    expect(h.invoke).not.toHaveBeenCalled();
  });

  it('使用按需预览协议并保留自动 TID 配置原样', async () => {
    const h = host();
    const frame = { frameId: 40, sourceId: '17', ts: 10, sourceWidth: 1920, sourceHeight: 1080 };
    const tid: TidConfig = { targets: [], seedConfigId: 'tid.json', range: 100, delay: 0, start: 'capture', loop: { kind: 'once' }, scripts: {} };
    h.invoke.mockResolvedValueOnce(synthetic).mockResolvedValueOnce(frame).mockResolvedValueOnce({ draftId: '2' })
      .mockResolvedValueOnce(tid);
    const backend = new TauriBackend(h.runtime);
    expect((await backend.request('devices.list', {})).video.previewUrl).toBe('http://bdsp-preview.localhost/live/17');
    expect((await backend.request('devices.captureSnapshot', {})).url).toBe('http://bdsp-preview.localhost/pinned/17/40');
    expect((await backend.request('config.captureTemplate', { configId: starter.id, rect: starter.roi, frameId: 40, sourceId: '17' })).url).toBe('http://bdsp-preview.localhost/draft/2');
    // SPEC-24: IPC 适配器不再为自动 TID 添加额外的屏幕核对设置。
    expect(await backend.request('tid.getConfig', {})).toEqual(tid);
  });

  it('主窗的编辑会话与快照释放身份原样交给宿主，u64 不经 JS 数值转换', async () => {
    const h = host();
    const backend = new TauriBackend(h.runtime);
    const sourceId = '9007199254740995';
    const sessionId = '18446744073709551615';
    const frameId = '9007199254740993';
    h.invoke.mockResolvedValueOnce({ sessionId });
    const session = await backend.request('devices.beginFrameEdit', { sourceId });
    expect(session).toEqual({ sessionId });
    await backend.request('devices.endFrameEdit', session);
    await backend.request('devices.releaseSnapshot', { sourceId, frameId });
    expect(h.invoke.mock.calls).toEqual([
      ['host_request', { command: 'devices.beginFrameEdit', payload: { sourceId } }],
      ['host_request', { command: 'devices.endFrameEdit', payload: { sessionId } }],
      ['host_request', { command: 'devices.releaseSnapshot', payload: { sourceId, frameId } }],
    ]);
  });

  it('御三家可截取模板，显式锁定的字段只读', async () => {
    const h = host();
    h.invoke.mockResolvedValueOnce([starter]).mockResolvedValueOnce([{ ...starter, hasTemplate: true, locked: ['template', ...starter.locked!] }]);
    const backend = new TauriBackend(h.runtime);
    const previous = getState();
    try {
      setState(() => ({ seedConfigs: [] }));
      const list = await backend.request('config.listSeed', {});
      setState(() => ({ seedConfigs: list }));
      await beginSeedEdit('edit', starter.id, 'hunt.seed');
      const field = () => renderToStaticMarkup(createElement(SeedConfigField, { value: starter.id, scope: 'hunt.seed' }));
      expect(field()).toContain('data-testid="open-template"');
      expect(field()).toContain('data-testid="seed-needs-template"');
      openEyeCanvas('template');
      expect(getState().framing).toMatchObject({ mode: 'template', locked: false });
      const oldList = await backend.request('config.listSeed', {});
      setState(() => ({ seedConfigs: oldList }));
      await beginSeedEdit('edit', starter.id, 'hunt.seed');
      expect(field()).not.toContain('data-testid="open-template"');
    } finally {
      setState(() => previous);
    }
  });

  it('普通浏览器使用样例入口', () => {
    expect(createDesktopBackend({} as Window)).toBeNull();
  });
});
