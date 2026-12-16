import { act, createElement } from 'react';
import { expect, it, vi } from 'vitest';
import type { Backend, BackendEvent, PreviewFrame, SeedConfig } from '../contract/types';
import { mountSurface } from '../desktop/tests/surface';
import { beginSeedEdit, cancelEyeCanvas, cancelSeedEdit, connectBackend, getState, navigate, openEyeCanvas, saveSeedEdit, setState } from '../store';
import { FramingWorkspace } from './Framing';

const config: SeedConfig = {
  id: 'config_test.json', kind: 'normal', threshold: 0.8, roi: { x: 20, y: 20, w: 200, h: 100 },
  npc: 0, onePkNpc: false, hasTemplate: false, usedBy: [],
  advanced: { timeDelay: 0, advanceDelay: 0, advanceDelay2: 0, timelineNpc: -1, pokemonNpc: 0 },
};
const video = { status: 'connected' as const, sourceId: '7', sourceWidth: 1920, sourceHeight: 1080 };
const snap = (id: number, snapshotId?: string): PreviewFrame => ({
  ...video, frameId: String(id), ...(snapshotId === undefined ? { snapshotId: String(id) } : { snapshotId }), ts: id, url: `pinned:${id}`,
});

async function workspace(capture: () => Promise<PreviewFrame>, save = async () => config) {
  const initial = getState();
  const surface = mountSurface();
  let receive!: (event: BackendEvent) => void;
  const releases: unknown[] = [];
  let slot: { snapshotId?: string; frameId: string; sourceId: string } | undefined;
  let latestSuccessfulCapture = 0;
  let captureSerial = 0;
  const request = vi.fn(async (command: string, payload) => {
    switch (command) {
      case 'devices.captureSnapshot': {
        const serial = ++captureSerial;
        const result = await capture();
        if (serial >= latestSuccessfulCapture) {
          latestSuccessfulCapture = serial;
          slot = { snapshotId: result.snapshotId, frameId: String(result.frameId), sourceId: result.sourceId ?? '' };
        }
        return result;
      }
      case 'devices.releaseSnapshot':
        releases.push(payload);
        if (slot && payload.frameId === slot.frameId && payload.sourceId === slot.sourceId
          && (!payload.snapshotId || payload.snapshotId === slot.snapshotId)) {
          slot = undefined;
        }
        return;
      case 'config.saveSeed': return save();
      case 'config.previewRoi': return;
      case 'config.captureTemplate':
        if (!slot || String(payload.frameId) !== slot.frameId || payload.sourceId !== slot.sourceId) {
          throw new Error('FRAME_EXPIRED');
        }
        return { draftId: 'test', rect: payload.rect, url: 'png' };
      default: throw new Error(`意外请求 ${command}`);
    }
  });
  const stop = connectBackend({ request, subscribe: listener => { receive = listener; return () => {}; } } as Backend);
  setState(s => ({ connected: true, devices: { ...s.devices, video }, seedConfigs: [config], frame: { ...snap(99), url: 'live' } }));
  await beginSeedEdit('edit', config.id);
  openEyeCanvas('template');
  await act(async () => surface.root.render(createElement(FramingWorkspace)));
  const click = (action: string) => act(async () => {
    // 宿主替身记录了所有历史节点。重开画布时事件只派发到新挂载的按钮。
    const button = [...surface.nodes].reverse().find(n => n.getAttribute('data-testid') === `framing-${action}`)!;
    surface.dispatch(button, 'click');
  });
  const close = async () => {
    await act(async () => surface.root.unmount());
    stop();
    setState(() => initial);
    vi.unstubAllGlobals();
  };
  return { ...surface, receive, releases, request, stop, click, close };
}

// X92：同一抓拍成功后穷举画布退出、草稿替换与设备失效。释放应携带本次原帧的身份。
it.each(['close', 'source', 'disconnect', 'save', 'replace', 'reset', 'cancel', 'seed', 'page', 'escape', 'apply'])(
  'SPEC-15 眼睛快照在 %s 时恰好释放一次', async exit => {
    const w = await workspace(async () => snap(1));
    try {
      expect(w.images.some(i => i.src === 'pinned:1')).toBe(true);
      await act(async () => {
        switch (exit) {
          case 'close': w.stop(); break;
          case 'source': case 'disconnect':
            w.receive({ type: 'device.status', devices: { ...getState().devices,
              video: exit === 'source' ? { ...video, sourceId: '8' } : { status: 'disconnected' } } });
            break;
          case 'save': await saveSeedEdit(); break;
          case 'replace': await beginSeedEdit('edit', config.id); break;
          case 'reset': w.receive({ type: 'sync.reset' }); break;
          case 'cancel': cancelEyeCanvas(); break;
          case 'seed': cancelSeedEdit(); break;
          case 'page': navigate('ocr'); break;
          case 'escape': document.dispatchEvent(Object.assign(new Event('keydown'), { key: 'Escape' })); break;
        }
      });
      if (exit === 'apply') await w.click('apply');
      expect(w.releases).toEqual([{ snapshotId: '1', frameId: '1', sourceId: '7' }]);
      if (exit === 'save') expect(getState().framing).toBeNull();
    } finally {
      await w.close();
    }
    expect(w.releases).toHaveLength(1);
  },
);

it.each(['cancel', 'replace', 'unmount', 'source'] as const)('抓拍回执晚于 %s，只释放自己的帧', async exit => {
  let resolve!: (frame: PreviewFrame) => void;
  const pending = new Promise<PreviewFrame>(done => { resolve = done; });
  const capture = vi.fn<() => Promise<PreviewFrame>>().mockReturnValueOnce(pending).mockResolvedValue(snap(2));
  const w = await workspace(capture);
  try {
    expect(capture).toHaveBeenCalledOnce();
    await act(async () => {
      if (exit === 'unmount') w.root.render(null);
      else if (exit === 'source') w.receive({ type: 'devices', devices: { ...getState().devices, video: { ...video, sourceId: '8' } } });
      else cancelEyeCanvas();
    });
    if (exit === 'replace') {
      await act(async () => openEyeCanvas('template'));
      expect(w.images.some(i => i.src === 'pinned:2')).toBe(true);
    }
    await act(async () => resolve(snap(1)));
    expect(w.releases).toEqual([{ snapshotId: '1', frameId: '1', sourceId: '7' }]);
    if (exit === 'replace') {
      await w.click('apply');
      expect(w.request).toHaveBeenCalledWith('config.captureTemplate', expect.objectContaining({ frameId: '2', sourceId: '7' }));
      expect(getState().seedEdit?.template?.draftId).toBe('test');
      expect(w.releases).toEqual([
        { snapshotId: '1', frameId: '1', sourceId: '7' },
        { snapshotId: '2', frameId: '2', sourceId: '7' },
      ]);
    }
  } finally { await w.close(); }
});

it.each([false, true])('初次失败或重拍失败只允许已定格的原图，已有快照 %s', async previous => {
  const capture = vi.fn<() => Promise<PreviewFrame>>();
  if (previous) capture.mockResolvedValueOnce(snap(1));
  capture.mockRejectedValue(new Error('抓拍失败'));
  const w = await workspace(capture);
  try {
    if (previous) await w.click('retake');
    expect(w.images.some(i => i.src === 'live')).toBe(false);
    expect(capture).toHaveBeenCalledTimes(previous ? 2 : 1);
    expect(w.releases).toEqual([]);
    await w.click('apply');
    if (previous) {
      expect(w.request).toHaveBeenCalledWith('config.captureTemplate', expect.objectContaining({ frameId: '1' }));
      expect(w.releases).toEqual([{ snapshotId: '1', frameId: '1', sourceId: '7' }]);
    } else {
      expect(w.request.mock.calls.some(([cmd]) => cmd === 'config.captureTemplate')).toBe(false);
      expect(getState().framing).not.toBeNull();
    }
  } finally { await w.close(); }
});

it('重拍由后端替换旧槽，保存失败保留新快照和重试入口', async () => {
  let id = 0;
  const w = await workspace(async () => snap(++id), async () => { throw new Error('写盘失败'); });
  try {
    await w.click('retake');
    await expect(saveSeedEdit()).rejects.toThrow('写盘失败');
    expect(getState().framing).not.toBeNull();
    expect(w.releases).toEqual([]);
    await w.click('apply');
    expect(w.request).toHaveBeenCalledWith('config.captureTemplate', expect.objectContaining({ frameId: '2' }));
      expect(w.releases).toEqual([{ snapshotId: '2', frameId: '2', sourceId: '7' }]);
  } finally { await w.close(); }
});

it('SPEC-15：同一静帧取消并重开，旧回执只释放自己的快照且不影响新画布', async () => {
  let resolveFirst!: (frame: PreviewFrame) => void;
  let resolveSecond!: (frame: PreviewFrame) => void;
  const capture = vi.fn<() => Promise<PreviewFrame>>()
    .mockReturnValueOnce(new Promise(done => { resolveFirst = done; }))
    .mockReturnValueOnce(new Promise(done => { resolveSecond = done; }));
  const w = await workspace(capture);
  try {
    await act(async () => cancelEyeCanvas());
    await act(async () => openEyeCanvas('template'));
    await act(async () => resolveFirst({ ...snap(42), snapshotId: '1' }));
    expect(w.releases).toEqual([{ snapshotId: '1', frameId: '42', sourceId: '7' }]);
    await act(async () => resolveSecond({ ...snap(42), snapshotId: '2' }));
    await w.click('apply');
    expect(w.request).toHaveBeenCalledWith('config.captureTemplate', expect.objectContaining({ frameId: '42', sourceId: '7' }));
    expect(w.releases).toEqual([
      { snapshotId: '1', frameId: '42', sourceId: '7' },
      { snapshotId: '2', frameId: '42', sourceId: '7' },
    ]);
  } finally { await w.close(); }
});

it('G5：重拍失败时仍释放先到的旧抓拍回执', async () => {
  let resolveFirst!: (frame: PreviewFrame) => void;
  let rejectSecond!: (error: Error) => void;
  const capture = vi.fn<() => Promise<PreviewFrame>>()
    .mockReturnValueOnce(new Promise(done => { resolveFirst = done; }))
    .mockReturnValueOnce(new Promise((_, reject) => { rejectSecond = reject; }));
  const w = await workspace(capture);
  try {
    await act(async () => cancelEyeCanvas());
    await act(async () => openEyeCanvas('template'));
    await act(async () => rejectSecond(new Error('重拍失败')));
    await act(async () => resolveFirst({ ...snap(42), snapshotId: '1' }));
    expect(w.releases).toEqual([{ snapshotId: '1', frameId: '42', sourceId: '7' }]);
  } finally { await w.close(); }
});

it('H4：迟到的错误快照释放不会清空当前单槽', async () => {
  let id = 0;
  const w = await workspace(async () => snap(++id));
  try {
    await w.click('retake');
    await expect(w.request('config.captureTemplate', {
      rect: { x: 0, y: 0, w: 2, h: 2 }, frameId: '2', sourceId: '7',
    })).resolves.toEqual(expect.objectContaining({ draftId: 'test' }));
    await w.request('devices.releaseSnapshot', { snapshotId: 'stale', frameId: '2', sourceId: '7' });
    await expect(w.request('config.captureTemplate', {
      rect: { x: 0, y: 0, w: 2, h: 2 }, frameId: '2', sourceId: '7',
    })).resolves.toEqual(expect.objectContaining({ draftId: 'test' }));
  } finally {
    await w.close();
  }
});

it('SPEC-15：同代变尺寸不释放有效快照，应用仍按快照原图截取', async () => {
  const w = await workspace(async () => snap(1));
  try {
    for (const sourceWidth of [1280, 1920]) {
      await act(async () => w.receive({ type: 'device.status', devices: { ...getState().devices, video: { ...video, sourceWidth } } }));
    }
    expect(w.releases).toEqual([]);
    await w.click('apply');
    expect(w.request).toHaveBeenCalledWith('config.captureTemplate', expect.objectContaining({
      frameId: '1',
      sourceId: '7',
    }));
    expect(getState().framing).toBeNull();
  } finally { await w.close(); }
});

it('SPEC-15：抓拍回执的来源与画布不符，释放自身并等待重拍', async () => {
  const invalid = { ...snap(1), sourceId: '8' };
  const w = await workspace(async () => invalid);
  try {
    expect(w.releases).toEqual([{ snapshotId: '1', frameId: '1', sourceId: '8' }]);
    expect(w.images).toHaveLength(0);
    await w.click('apply');
    expect(w.request.mock.calls.some(([cmd]) => cmd === 'config.captureTemplate')).toBe(false);
  } finally {
    await w.close();
  }
});

it('SPEC-15：同代尺寸变化早于设备状态通知时接受抓拍并按快照尺寸截取', async () => {
  const captured = { ...snap(1), sourceWidth: 1280, sourceHeight: 720 };
  const w = await workspace(async () => captured);
  try {
    expect(w.images.some(i => i.src === 'pinned:1')).toBe(true);
    await w.click('apply');
    expect(w.request).toHaveBeenCalledWith('config.captureTemplate', expect.objectContaining({
      frameId: '1',
      sourceId: '7',
      rect: expect.any(Object),
    }));
    expect(getState().framing).toBeNull();
  } finally {
    await w.close();
  }
});

it('G5/F2：1280×720 静帧框选按静帧原图尺寸换算坐标', async () => {
  const captured = { ...snap(1), sourceWidth: 1280, sourceHeight: 720 };
  const w = await workspace(async () => captured);
  try {
    const image = w.images.find(i => i.src === 'pinned:1')!;
    await act(async () => { image.onload!(new Event('load')); });
    const fit = w.nodes.find(node => node.getAttribute('title') === '完整画面（双击画面）')!;
    await act(async () => w.dispatch(fit, 'click'));
    const stage = w.nodes.find(node => node.getAttribute('class')?.startsWith('stage '))!;
    await act(async () => w.dispatch(stage, 'pointerdown', { pointerId: 1, button: 0, clientX: 100, clientY: 100 }));
    await act(async () => w.dispatch(stage, 'pointerup', { pointerId: 1, button: 0, clientX: 300, clientY: 180 }));
    await w.click('apply');
    expect(w.request).toHaveBeenCalledWith('config.captureTemplate', expect.objectContaining({
      frameId: '1',
      sourceId: '7',
      rect: expect.any(Object),
    }));
    const rect = w.request.mock.calls.find(([command]) => command === 'config.captureTemplate')?.[1].rect;
    expect(rect).toEqual({ x: 333, y: 333, w: 667, h: 267 });
  } finally { await w.close(); }
});

it('H3：拖动超出静帧边界时夹紧到 1280×720', async () => {
  const captured = { ...snap(1), sourceWidth: 1280, sourceHeight: 720 };
  const w = await workspace(async () => captured);
  try {
    const image = w.images.find(i => i.src === 'pinned:1')!;
    await act(async () => { image.onload!(new Event('load')); });
    const fit = w.nodes.find(node => node.getAttribute('title') === '完整画面（双击画面）')!;
    await act(async () => w.dispatch(fit, 'click'));
    const stage = w.nodes.find(node => node.getAttribute('class')?.startsWith('stage '))!;
    await act(async () => w.dispatch(stage, 'pointerdown', { pointerId: 1, button: 0, clientX: 100, clientY: 100 }));
    await act(async () => w.dispatch(stage, 'pointerup', { pointerId: 1, button: 0, clientX: 500, clientY: 300 }));
    await w.click('apply');
    const rect = w.request.mock.calls.find(([command]) => command === 'config.captureTemplate')?.[1].rect;
    expect(rect.x + rect.w).toBeLessThanOrEqual(1280);
    expect(rect.y + rect.h).toBeLessThanOrEqual(720);
    expect(rect).toEqual({ x: 333, y: 333, w: 947, h: 387 });
  } finally { await w.close(); }
});

it.each([
  { name: '有 snapshotId', snapshotId: '1', expected: { snapshotId: '1', frameId: '1', sourceId: '7' } },
  { name: '无 snapshotId', snapshotId: undefined, expected: { frameId: '1', sourceId: '7' } },
  { name: '空 snapshotId', snapshotId: '', expected: { frameId: '1', sourceId: '7' } },
])('G4：释放快照兼容路径（$name）不伪造 snapshotId', async ({ snapshotId, expected }) => {
  const w = await workspace(async () => ({
    ...snap(1),
    ...(snapshotId === undefined ? { snapshotId: undefined } : { snapshotId }),
  }));
  try {
    await w.click('cancel');
    expect(w.releases).toEqual([expected]);
  } finally {
    await w.close();
  }
});

it('SPEC-03/15：同名旧草稿保存晚到，保留新草稿的框选和快照', async () => {
  let resolve!: (saved: SeedConfig) => void;
  let id = 0;
  const w = await workspace(async () => snap(++id), () => new Promise(done => { resolve = done; }));
  try {
    const pending = saveSeedEdit();
    await act(async () => { await beginSeedEdit('edit', config.id); openEyeCanvas('template'); });
    const current = getState().framing;
    await act(async () => { resolve(config); await pending; });
    expect(getState().framing).toBe(current);
    expect(w.releases).toEqual([{ snapshotId: '1', frameId: '1', sourceId: '7' }]);
    await w.click('cancel');
    expect(w.releases.at(-1)).toEqual({ snapshotId: '2', frameId: '2', sourceId: '7' });
  } finally { await w.close(); }
});
