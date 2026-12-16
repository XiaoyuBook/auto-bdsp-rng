import { act, createElement } from 'react';
import { expect, it, vi } from 'vitest';
import type { Backend, PreviewFrame } from '../contract/types';
import { mountSurface } from '../desktop/tests/surface';
import { editSession, startLivePreview } from '../desktop/live-preview';
import { emptyLabel } from '../lib/labels';
import { connectBackend, getState, navigate, setState } from '../store';
import { LabelPage } from './LabelEditor';
import { OcrPage } from './Tools';

const region = { x: 600, y: 360, w: 80, h: 40 };
const label = { ...emptyLabel('图标'), target: region, range: { x: 0, y: 0, w: 1920, h: 1080 }, templateUrl: 'template' };
const video = { status: 'connected' as const, sourceId: '7', sourceWidth: 1920, sourceHeight: 1080 };
const frame = (id: number): PreviewFrame => ({ ...video, frameId: String(id), ts: id, url: `blob:${id}` });

// X91：驱动真实画布事件。记录后端定格池，保留按下取消与连续 13 帧两个反例。
for (const page of ['ocr', 'label'] as const) {
  it.each([1, 13])(`${page} 编辑 %i 帧后离页，定格池为空`, async count => {
    const initial = getState();
    const { root, images, nodes, dispatch, drawImage } = mountSurface();
    const pins = new Set<string>();
    const commits: string[] = [];
    let fail = false;
    const request = vi.fn(async (command: string, payload) => {
      // 样例画布的编辑只应发业务命令。若又向设备申请定格，按原池容量记录残留。
      if (command.startsWith('devices.') && payload.frameId !== undefined) {
        pins.add(payload.frameId);
        if (pins.size > 12) pins.delete([...pins][0]);
        return;
      }
      switch (command) {
        case 'ocr.regions': return [{ id: 'nature', label: '性格', group: 'pokemon', rect: region, isDefault: false }];
        case 'labels.list': return [label];
        case 'ocr.setRegion': case 'labels.captureTemplate':
          commits.push(payload.frameId);
          if (fail) throw new Error('写入失败');
          return { draftId: 'draft', rect: payload.rect, url: 'png' };
        default: throw new Error(`意外请求 ${command}`);
      }
    });
    const stop = connectBackend({ request, subscribe: () => () => {} } as Backend);
    try {
      setState(s => ({ nav: { page, seq: 1 }, connected: true, devices: { ...s.devices, video } }));
      await act(async () => root.render(createElement(page === 'ocr' ? OcrPage : LabelPage)));
      const target = nodes.find(node => node.getAttribute('class')?.startsWith('stage '))!;
      const pointer = (type: string, p: number) => act(async () => dispatch(target, type, {
        pointerId: 1, button: 0, clientX: p, clientY: p,
      }));
      for (let id = 1; id <= count; id++) {
        const next = frame(id);
        await act(async () => setState(() => ({ frame: next })));
        const image = images.find(image => image.src === next.url)!;
        await act(async () => { image.onload!(new Event('load')); });
        expect(drawImage.mock.lastCall?.[0]).toBe(image);
        fail = id % 2 === 0;
        const action = (id - 1) % 5;
        if (action === 4) {
          await act(async () => dispatch(target, 'keydown', { key: 'ArrowRight' }));
        } else {
          await pointer('pointerdown', 10);
          await pointer(['pointercancel', 'lostpointercapture', 'pointerup', 'pointerup'][action], action === 3 ? 32 : 10);
        }
        if (action >= 3) expect(commits.at(-1)).toBe(String(id));
      }
      await act(async () => { navigate('hunt'); root.render(null); });
      expect(pins.size, `${page} 离页后仍持有 ${[...pins]}`).toBe(0);
    } finally {
      await act(async () => root.unmount());
      stop();
      setState(() => initial);
      vi.unstubAllGlobals();
    }
  });
}

// 交付、解码和业务回执分别推进。保留清单只从真实发出的 GET 读取。
async function editor(page: 'ocr' | 'label', method = 1, uniqueSessions = false) {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'performance'] });
  const initial = getState();
  const surface = mountSurface();
  const { root, images, nodes, dispatch } = surface;
  const source = { ...video, previewUrl: 'http://bdsp-preview.localhost/live/7' };
  const requests: URLSearchParams[] = [];
  const retained = new Set<string>();
  const retainedBySession = new Map<string, Set<string>>();
  const sessionOrder: string[] = [];
  let sessionNumber = 0;
  let activeSession = '';
  let respond!: (response: Response) => void;
  vi.stubGlobal('fetch', (url: URL) => {
    const params = new URL(url).searchParams;
    requests.push(params);
    const keep = params.get('keep')?.split(',');
    const sessionRetained = uniqueSessions
      ? (retainedBySession.get(params.get('sessionId') ?? '') ?? retained)
      : retained;
    for (const id of sessionRetained) if (!keep?.includes(id)) sessionRetained.delete(id);
    if (params.get('sessionId')) retainedBySession.set(params.get('sessionId')!, sessionRetained);
    return new Promise<Response>(resolve => { respond = resolve; });
  });
  let finish!: () => void;
  const command = new Promise<void>(resolve => { finish = resolve; });
  const request = vi.fn(async (name: string, payload) => {
    switch (name) {
      case 'devices.beginFrameEdit': {
        const sessionId = uniqueSessions ? String(++sessionNumber) : '99';
        activeSession = sessionId;
        retainedBySession.set(sessionId, new Set());
        if (uniqueSessions) {
          sessionOrder.push(sessionId);
          if (sessionOrder.length > 2) {
            // SPEC-27：后端单窗最多两个会话，只有确实未先结束的最旧会话才会被淘汰。
            const evicted = sessionOrder.shift()!;
            retainedBySession.get(evicted)?.clear();
          }
        }
        return { sessionId };
      }
      case 'devices.endFrameEdit':
        retainedBySession.get(payload.sessionId)?.clear();
        const endedIndex = sessionOrder.indexOf(payload.sessionId);
        if (endedIndex >= 0) sessionOrder.splice(endedIndex, 1);
        if (!uniqueSessions) retained.clear();
        return;
      case 'ocr.regions': return [{ id: 'nature', label: '性格', group: 'pokemon', rect: region, isDefault: false }];
      case 'labels.list': return [{ ...label, method, text: '测试' }];
      case 'ocr.setRegion':
        if (uniqueSessions && ![...retainedBySession.values()].some(ids => ids.has(payload.frameId))) {
          throw new Error('FRAME_EXPIRED');
        }
        return command;
      case 'ocr.testAll': await command; return { results: {} };
      case 'ocr.cancel': return;
      case 'labels.save': await command; return payload.label;
      case 'labels.captureTemplate': return { draftId: 'draft', rect: payload.rect, url: 'png' };
      case 'labels.test': await command; return { score: 100 };
      case 'ocr.test':
        if (uniqueSessions && ![...retainedBySession.values()].some(ids => ids.has(payload.frameId))) {
          throw new Error('FRAME_EXPIRED');
        }
        await command; return { text: '勤奋', ok: true };
      default: throw new Error(`意外请求 ${name}`);
    }
  });
  const stopBackend = connectBackend({ request, subscribe: () => () => {} } as Backend);
  setState(s => ({ connected: true, nav: { page, seq: 1 }, devices: { ...s.devices, video: source },
    frame: { ...frame(100), frameSequence: '100' } }));
  let stop: (() => void) | undefined;
  await act(async () => {
    stop = startLivePreview(page, source);
    root.render(createElement(page === 'ocr' ? OcrPage : LabelPage));
  });
  const target = nodes.find(node => node.getAttribute('class')?.startsWith('stage '))!;
  const pointer = (type: string, p: number) => act(async () => dispatch(target, type, {
    pointerId: 1, button: 0, clientX: p, clientY: p,
  }));
  const load = (image = images.at(-1)!) => act(async () => { image.onload!(new Event('load')); });
  const next = async (id: number, decode = true, width = 1920) => {
    const sessionRetained = uniqueSessions
      ? (retainedBySession.get(activeSession) ?? retained)
      : retained;
    sessionRetained.add(String(id));
    await act(async () => respond(new Response(new Uint8Array([id]), { headers: {
      'X-Stream-Gen': '7', 'X-Frame-Key': String(id), 'X-Frame-Seq': String(id + 10),
      'X-Source-Width': String(width), 'X-Source-Height': width === 1920 ? '1080' : '720',
    } })));
    if (decode) await load();
    await act(async () => { await vi.advanceTimersByTimeAsync(34); });
    return requests.at(-1)!.get('keep')?.split(',').sort();
  };
  const leave = () => act(async () => { stop?.(); root.render(null); });
  const close = async () => {
    await act(async () => { finish(); stop?.(); root.unmount(); });
    stopBackend();
    setState(() => initial);
    vi.unstubAllGlobals();
    vi.useRealTimers();
  };
  return {
    ...surface, requests, request, retained, retainedBySession, finish, load, pointer, next, leave, close, source,
  };
}

it.each(['ocr', 'label'] as const)('%s 连续 13 帧逐次取消、提交和方向键，离页后清单为空', async page => {
  const e = await editor(page);
  try {
    e.finish();
    const target = e.nodes.find(node => node.getAttribute('class')?.startsWith('stage '))!;
    for (let id = 1; id <= 13; id++) {
      expect(await e.next(id)).toEqual([String(id)]);
      expect([...e.retained]).toEqual([String(id)]);
      if (id % 4 === 0) {
        await act(async () => e.dispatch(target, 'keydown', { key: 'ArrowRight' }));
      } else {
        await e.pointer('pointerdown', 10);
        await e.pointer(['pointercancel', 'lostpointercapture', 'pointerup'][id % 4 - 1], 32);
      }
    }
    await e.leave();
    expect(e.request).toHaveBeenLastCalledWith('devices.endFrameEdit', { sessionId: '99' });
    expect(e.retained.size).toBe(0);
  } finally { await e.close(); }
});

it('SPEC-27：按钮与拖动共用一张图，取消手势后仍保留识别的首帧，切页等待在途回执', async () => {
  const e = await editor('ocr');
  try {
    await e.next(1);
    await e.pointer('pointerdown', 10);
    const all = e.nodes.find(n => n.getAttribute('title') === '识别已保存的笔记框')!;
    await act(async () => e.dispatch(all, 'click'));
    expect(e.request).toHaveBeenCalledWith('ocr.testAll', { sourceId: '7', frameId: '1' });
    await e.pointer('pointercancel', 10);
    expect(await e.next(2)).toEqual(['1', '2']);
    const cancel = e.nodes.find(n => n.tagName === 'BUTTON' && n.textContent === '取消识别')!;
    await act(async () => e.dispatch(cancel, 'click'));
    expect(e.request).toHaveBeenLastCalledWith('ocr.cancel', {});
    await e.leave();
    const reopen = startLivePreview('label', e.source);
    await act(async () => { await vi.advanceTimersByTimeAsync(0); });
    expect(e.request.mock.calls.filter(([cmd]) => cmd === 'devices.beginFrameEdit')).toHaveLength(2);
    await act(async () => e.finish());
    expect(e.request.mock.calls.slice(-2)).toEqual([
      ['devices.beginFrameEdit', { sourceId: '7' }], ['devices.endFrameEdit', { sessionId: '99' }],
    ]);
    expect(e.retained.size).toBe(0);
    reopen?.();
  } finally { await e.close(); }
});

it('G1：空闲旧会话结束回执先于新会话，在途旧会话不阻塞首帧', async () => {
  const initial = getState();
  const calls: Array<[string, any]> = [];
  let nextSession = 0;
  let resolveEnd!: () => void;
  const endPending = new Promise<void>(resolve => { resolveEnd = resolve; });
  const backend = {
    request: vi.fn(async (command: string, payload: any) => {
      calls.push([command, payload]);
      if (command === 'devices.beginFrameEdit') return { sessionId: String(++nextSession) };
      if (command === 'devices.endFrameEdit' && payload.sessionId === '1') return endPending;
      return;
    }),
    subscribe: () => () => {},
  } as Backend;
  const stopBackend = connectBackend(backend);
  try {
    const first = editSession('7');
    await first.prepare(new URL('http://preview/live/7'));
    first.close();

    const second = editSession('7');
    const preparing = second.prepare(new URL('http://preview/live/7'));
    await vi.waitFor(() => expect(calls.filter(([command]) => command === 'devices.endFrameEdit')).toHaveLength(1));
    expect(calls.filter(([command]) => command === 'devices.beginFrameEdit')).toHaveLength(1);
    resolveEnd();
    await preparing;
    expect(calls.filter(([command]) => command === 'devices.beginFrameEdit')).toHaveLength(2);
    second.close();

    const third = editSession('7');
    await third.prepare(new URL('http://preview/live/7'));
    const frame = { frameId: '1', sourceId: '7' } as PreviewFrame;
    third.frames.accept(frame);
    const release = third.frames.hold(frame);
    third.close();
    const fourth = editSession('7');
    await fourth.prepare(new URL('http://preview/live/7'));
    expect(calls.filter(([command]) => command === 'devices.beginFrameEdit')).toHaveLength(4);
    release();
    fourth.close();
  } finally {
    stopBackend();
    setState(() => initial);
  }
});

it('G1：在途旧帧、空闲切页和重开会话保持独立清单', async () => {
  const e = await editor('ocr', 1, true);
  let stopSecond: (() => void) | undefined;
  let stopThird: (() => void) | undefined;
  try {
    await e.next(1);
    await e.pointer('pointerdown', 10);
    await e.pointer('pointerup', 32);
    expect(e.request).toHaveBeenCalledWith('ocr.setRegion', expect.objectContaining({ frameId: '1' }));

    await e.leave();
    stopSecond = startLivePreview('label', e.source);
    await act(async () => { await vi.advanceTimersByTimeAsync(0); });
    await e.next(2, false);
    expect(getState().frame?.frameId).toBe('2');
    stopSecond?.();
    await vi.waitFor(() => expect(e.request).toHaveBeenCalledWith(
      'devices.endFrameEdit',
      { sessionId: '2' },
    ));

    stopThird = startLivePreview('ocr', e.source);
    await act(async () => { await vi.advanceTimersByTimeAsync(0); });
    await e.next(3, false);
    expect(getState().frame?.frameId).toBe('3');
    let beginSeen = 0;
    const beginThird = e.request.mock.calls.findIndex(([command]) => {
      if (command !== 'devices.beginFrameEdit') return false;
      beginSeen += 1;
      return beginSeen === 3;
    });
    const endSecond = e.request.mock.calls.findIndex(([command, payload]) =>
      command === 'devices.endFrameEdit' && payload.sessionId === '2');
    expect(endSecond).toBeGreaterThanOrEqual(0);
    expect(beginThird).toBeGreaterThan(endSecond);

    const readS1 = e.request('ocr.test', { frameId: '1', sourceId: '7' });
    e.finish();
    await expect(readS1).resolves.toEqual({ text: '勤奋', ok: true });
    stopThird?.();
    await vi.waitFor(() => expect(e.request.mock.calls.filter(([command]) => command === 'devices.endFrameEdit')).toHaveLength(3));
    expect([...e.retainedBySession.values()].every(ids => ids.size === 0)).toBe(true);
  } finally {
    stopSecond?.();
    stopThird?.();
    await e.close();
  }
});

it.each([
  { name: '空闲→空闲→空闲', busy: [false, false, false] },
  { name: '空闲→空闲→在途', busy: [false, false, true] },
  { name: '空闲→在途→空闲', busy: [false, true, false] },
  { name: '空闲→在途→在途', busy: [false, true, true] },
  { name: '在途→空闲→空闲', busy: [true, false, false] },
  { name: '在途→空闲→在途', busy: [true, false, true] },
  { name: '在途→在途→空闲', busy: [true, true, false] },
  { name: '在途→在途→在途', busy: [true, true, true] },
])('H2：小范围穷举切页顺序 $name', async ({ busy }) => {
  const initial = getState();
  const calls: Array<[string, any]> = [];
  const sessions: Array<{ sessionId: string; release?: () => void }> = [];
  let nextSession = 0;
  let resolveLastEnd!: () => void;
  const lastEnd = new Promise<void>(resolve => { resolveLastEnd = resolve; });
  const backend = {
    request: vi.fn(async (command: string, payload: any) => {
      calls.push([command, payload]);
      if (command === 'devices.beginFrameEdit') return { sessionId: String(++nextSession) };
      if (command === 'devices.endFrameEdit' && payload.sessionId === '3') return lastEnd;
      return;
    }),
    subscribe: () => () => {},
  } as Backend;
  const stopBackend = connectBackend(backend);
  try {
    for (let index = 0; index < busy.length; index++) {
      const session = editSession('7');
      await session.prepare(new URL('http://preview/live/7'));
      const frame = { frameId: String(index + 1), sourceId: '7' } as PreviewFrame;
      session.frames.accept(frame);
      const release = busy[index] ? session.frames.hold(frame) : undefined;
      sessions.push({ sessionId: String(index + 1), release });
      session.close();
      if (release) release();
      await vi.waitFor(() => expect(calls.filter(([command]) => command === 'devices.endFrameEdit')).toHaveLength(index + 1));
    }
    expect(calls.filter(([command]) => command === 'devices.beginFrameEdit')).toHaveLength(3);
    expect(calls.filter(([command]) => command === 'devices.endFrameEdit').map(([, payload]) => payload.sessionId)).toEqual(['1', '2', '3']);

    const fourth = editSession('7');
    const preparing = fourth.prepare(new URL('http://preview/live/7'));
    await vi.waitFor(() => expect(calls.filter(([command]) => command === 'devices.endFrameEdit')).toHaveLength(3));
    if (!busy[2]) expect(calls.filter(([command]) => command === 'devices.beginFrameEdit')).toHaveLength(3);
    resolveLastEnd();
    await preparing;
    expect(calls.filter(([command]) => command === 'devices.beginFrameEdit')).toHaveLength(4);
    fourth.close();
  } finally {
    for (const session of sessions) session.release?.();
    stopBackend();
    setState(() => initial);
  }
});

it('SPEC-27：首帧解码失败后取回同一静帧，清帧中断解码也可恢复', async () => {
  const e = await editor('ocr');
  try {
    expect(await e.next(1, false)).toEqual(['1']);
    const failed = e.images.at(-1)!;
    await act(async () => { failed.onerror!(new Event('error')); });
    await e.next(1, false);
    expect(e.requests.at(-1)?.has('after')).toBe(false);
    expect(e.requests.at(-1)?.get('keep')).toBe('');
    expect(await e.next(1)).toEqual(['1']);
    expect(e.drawImage.mock.lastCall?.[0]).not.toBe(failed);
    await e.next(2, false);
    const interrupted = e.images.at(-1)!;
    await act(async () => setState(() => ({ frame: null })));
    await e.next(3, false);
    expect(interrupted.onload).toBeNull();
    expect(e.requests.at(-1)?.has('after')).toBe(false);
    expect(await e.next(3)).toEqual(['3']);
  } finally { await e.close(); }
});

it('SPEC-27：在途时按下，慢解码、拖动和松手切页均保留真正提交的帧', async () => {
  const e = await editor('ocr');
  try {
    expect(e.requests[0].has('after')).toBe(false);
    expect(e.requests[0].get('keep')).toBe('');
    expect(await e.next(1)).toEqual(['1']);
    expect(await e.next(2, false)).toEqual(['1', '2']);
    await e.pointer('pointerdown', 10);
    const slow = e.images.at(-1)!;
    expect(await e.next(3, false)).toEqual(['1', '2']);
    expect(e.images.at(-1)).toBe(slow);
    expect(e.requests.at(-1)?.get('after')).toBe('12');
    await e.load(slow);
    expect(await e.next(3, false)).toEqual(['1', '3']);
    e.drawImage.mockClear();
    await e.pointer('pointerup', 32);
    expect(e.drawImage.mock.calls.some(([im]) => im === slow)).toBe(false);
    expect(e.request).toHaveBeenCalledWith('ocr.setRegion', expect.objectContaining({ frameId: '1', sourceId: '7' }));
    await e.load();
    expect(await e.next(4)).toEqual(['1', '4']);
    await e.leave();
    expect(e.request.mock.calls.some(([cmd]) => cmd === 'devices.endFrameEdit')).toBe(false);
    await act(async () => e.finish());
    expect(e.request).toHaveBeenLastCalledWith('devices.endFrameEdit', { sessionId: '99' });
    expect(e.requests.map(p => p.get('requestId'))).toEqual(['1', '2', '3', '4', '5', '6']);
  } finally { await e.close(); }
});

it('SPEC-27：同代变尺寸先于设备状态，按新原图像素提交', async () => {
  const e = await editor('ocr');
  try {
    await e.next(1);
    await e.next(2, true, 1280);
    expect(getState().devices.video.sourceWidth).toBe(1920);
    expect(getState().frame?.sourceWidth).toBe(1280);
    await e.pointer('pointerdown', 12);
    await e.pointer('pointerup', 42);
    expect(e.request).toHaveBeenCalledWith('ocr.setRegion', {
      id: 'nature', frameId: '2', sourceId: '7', rect: { x: 40, y: 40, w: 100, h: 100 },
    });
  } finally { await e.close(); }
});

it.each(['range', 'ocr107', 'busy'] as const)('搜图 %s 松手无截取请求时立即注销手势', async mode => {
  const e = await editor('label', mode === 'ocr107' ? 107 : 1);
  try {
    await e.next(1);
    if (mode === 'range') {
      const range = e.nodes.find(n => n.getAttribute('title') === '只在这个范围内寻找目标，范围越小越快越稳')!;
      await act(async () => e.dispatch(range, 'click'));
    }
    if (mode === 'busy') {
      // 先产生有效草稿，下一次拖动未完成时用 Ctrl+S 提交已有草稿。
      await e.pointer('pointerdown', 10);
      await e.pointer('pointerup', 32);
      expect(e.request).toHaveBeenCalledWith('labels.captureTemplate', expect.objectContaining({ frameId: '1' }));
    }
    await e.pointer('pointerdown', 50);
    if (mode === 'busy') {
      await act(async () => { document.dispatchEvent(Object.assign(new Event('keydown'), { ctrlKey: true, key: 's' })); });
      expect(e.request).toHaveBeenCalledWith('labels.save', expect.anything());
    }
    await e.pointer('pointerup', 70);
    expect(e.request.mock.calls.filter(([cmd]) => cmd === 'labels.captureTemplate')).toHaveLength(mode === 'busy' ? 1 : 0);
    expect(await e.next(2)).toEqual(['2']);
  } finally { await e.close(); }
});
