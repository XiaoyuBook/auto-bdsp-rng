import { act, createElement, Profiler } from 'react';
import { mountSurface } from './tests/surface';
import { expect, it, vi } from 'vitest';
import { App } from '../App';
import type { BackendEvent, Devices, PreviewFrame } from '../contract/types';
import { getState, setState, usePreviewFrame, useStore } from '../store';
import { Monitor, Rail } from '../ui/Shell';
import { VideoStage } from '../ui/VideoStage';

const counts = vi.hoisted(() => ({ listeners: 0, selectors: 0, commits: 0 }));
const backend = vi.hoisted(() => ({ receive: undefined as ((event: BackendEvent) => void) | undefined }));

// 保留 React 订阅和调度。两种被测窗口都按实际监听次数和快照读取次数计数。
vi.mock('react', async (load) => {
  const react = await load<typeof import('react')>();
  type Subscribe = (listener: () => void) => () => void;
  return {
    ...react,
    useSyncExternalStore(subscribe: Subscribe, read: () => unknown) {
      const listen = react.useCallback((listener: () => void) => subscribe(() => {
        counts.listeners++;
        listener();
      }), [subscribe]);
      const snapshot = react.useCallback(() => {
        counts.selectors++;
        return read();
      }, [read]);
      return react.useSyncExternalStore(listen, snapshot);
    },
  };
});

vi.mock('../ui/Shell', async (load) => {
  const shell = await load<typeof import('../ui/Shell')>();
  return { ...shell, Rail: vi.fn(shell.Rail), Monitor: vi.fn(shell.Monitor) };
});

vi.mock('./backend', () => ({
  isTauri: true,
  createDesktopBackend: () => ({
    subscribe: (receive: (event: BackendEvent) => void) => {
      backend.receive = receive;
      return () => { backend.receive = undefined; };
    },
    request: async (command: string) => {
      switch (command) {
        case 'prefs.get': case 'capture.state': return {};
        case 'window.state': return { maximized: false };
        case 'controller.getKeyboard': return { enabled: false, available: false };
        case 'preview.prefs.get': return { alwaysOnTop: false, showOverlay: false };
        case 'ocr.regions': case 'labels.list': return [];
        case 'devices.beginFrameEdit': return { sessionId: '1' };
        case 'devices.endFrameEdit': case 'devices.releaseSnapshot': return;
        case 'devices.captureSnapshot': return getState().frame;
        case 'config.previewRoi': return;
        case 'app.rendererReady': return;
        default: throw new Error(`意外的宿主请求 ${command}`);
      }
    },
  }),
}));

it.each(['', '#/preview'])('bench 预览逐帧计数，窗口 "%s"', async (hash) => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'performance'] });
  const initial = getState();
  const { root, images, drawImage } = mountSurface(hash);
  // 分开记录 React 提交与浏览器解码回调，检查每张新图都仅绘制一次。
  const stage = vi.spyOn(VideoStage as unknown as { render: () => unknown }, 'render');
  let deliver: (response: Response) => void;
  vi.stubGlobal('fetch', () => new Promise<Response>(resolve => { deliver = resolve; }));
  setState(s => ({
    connected: true, version: '1',
    devices: { ...s.devices, video: {
      status: 'connected', sourceId: '7', sourceWidth: 1920, sourceHeight: 1080,
      previewUrl: 'http://bdsp-preview.localhost/live/7',
    } },
  }));
  try {
    await act(async () => {
      root.render(createElement(Profiler, { id: 'app', onRender: () => { counts.commits++; } }, createElement(App)));
    });
    // 挂载时页面图标（精灵等）各解码一次，不属于逐帧预览。逐帧计数从空列表开始。
    images.length = 0;
    const stringify = vi.spyOn(JSON, 'stringify');
    const readCounts = () => ({
      ...counts, stringify: stringify.mock.calls.length,
      rail: vi.mocked(Rail).mock.calls.length, monitor: vi.mocked(Monitor).mock.calls.length,
      stage: stage.mock.calls.length, decoded: images.length, painted: drawImage.mock.calls.length,
    });
    const samples = [];
    // 第一帧建立画布及订阅。之后每个 30 Hz 周期单独交付一张新图，读完计数才做断言。
    for (let seq = 1; seq <= 31; seq++) {
      const response = new Response(new Uint8Array([1]), {
        headers: { 'X-Frame-Key': String(seq + 100), 'X-Frame-Seq': String(seq),
          'X-Stream-Gen': '7', 'X-Source-Width': '1920', 'X-Source-Height': '1080' },
      });
      counts.listeners = counts.selectors = counts.commits = 0;
      vi.clearAllMocks();
      await act(async () => deliver(response));
      const image = images[0];
      await act(async () => { image.onload!(new Event('load')); });
      const sample = readCounts();
      expect(drawImage.mock.calls.at(-1)?.[0]).toBe(image);
      expect(sample.decoded).toBe(1);
      images.length = 0;
      if (seq > 1) samples.push(sample);
      await act(async () => { await vi.advanceTimersByTimeAsync(Math.ceil(1000 / 30)); });
    }
    // 同帧 204 是空白对照。计数若受无关后台任务或测试框架干扰，会在这里暴露。
    const unchanged = new Response(null, { status: 204 });
    counts.listeners = counts.selectors = counts.commits = 0;
    vi.clearAllMocks();
    await act(async () => deliver(unchanged));
    expect(Object.values(readCounts()).every(n => n === 0)).toBe(true);
    // 相同窗口和更新序列的每帧计数一致，中位数和最大值均为该值。
    for (const sample of samples) expect(sample).toEqual(samples[0]);
    expect(samples[0].listeners).toBe(1);
    expect(samples[0].stringify).toBe(0);
    expect(samples[0]).toMatchObject({ commits: 1, stage: 1, painted: 1 });
    console.log(`preview ${hash || 'main'} n=${samples.length} median=max ${JSON.stringify(samples[0])}`);
  } finally {
    await act(async () => root.unmount());
    setState(() => initial);
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
    vi.useRealTimers();
  }
});

function devices(sourceId: string): Devices {
  return { ...getState().devices, video: { status: 'connected', sourceId, sourceWidth: 1920, sourceHeight: 1080 } };
}

function frame(sourceId: string, seq: number): PreviewFrame {
  const frameId = String(9007199254740992n + BigInt(seq));
  return { sourceId, frameId, sourceWidth: 1920, sourceHeight: 1080, url: `blob:${sourceId}/${frameId}`, ts: seq };
}

it('穷举纯帧、普通和混合更新序列，同步读取和 React 订阅始终对应同一快照', async () => {
  const initial = getState();
  const { root } = mountSurface();
  const updates = [{ frame: frame('1', 1) }, { frame: null }, { version: '2' }, { frame: frame('2', 3), version: '3' }];
  let observed: unknown;
  function ReadBoth() {
    observed = [usePreviewFrame(), useStore(s => s.version)];
    return null;
  }
  try {
    await act(async () => root.render(createElement(ReadBoth)));
    for (const a of updates) for (const b of updates) for (const c of updates) {
      let reference = initial;
      for (const patch of [initial, a, b, c]) {
        // 保留原 store 的整份快照合并方式，连续重复同一对象也要和原读数一致。
        reference = { ...reference, ...patch };
        await act(async () => {
          setState(() => patch);
          expect(getState().frame).toBe(reference.frame);
          expect(getState().version).toBe(reference.version);
        });
        expect(observed).toEqual([reference.frame, reference.version]);
      }
    }
  } finally {
    await act(async () => root.unmount());
    setState(() => initial);
    vi.unstubAllGlobals();
  }
});

it.each(['monitor', 'preview', 'label', 'ocr', 'framing'] as const)('帧消费者 %s 在换源和同步重置时取同一份快照', async page => {
  const initial = getState();
  const { root, images } = mountSurface(page === 'preview' ? '#/preview' : '');
  const unrelated = vi.fn(() => 0);
  function Other() { useStore(unrelated); return null; }
  const send = async (event: BackendEvent) => act(async () => { backend.receive!(event); });
  const stage = vi.spyOn(VideoStage as unknown as { render: (props: { frame: PreviewFrame | null }) => unknown }, 'render');
  const displayed = () => stage.mock.lastCall?.[0].frame;
  try {
    await act(async () => root.render(createElement('div', {}, createElement(App), createElement(Other))));
    if (page === 'label' || page === 'ocr') {
      await act(async () => setState(() => ({ nav: { page, seq: 1 } })));
    }
    if (page === 'framing') {
      // SPEC-15：打开时设备尚无图，首张到达后抓拍。后续推帧和换代均保留已定格的编辑帧。
      await act(async () => setState(() => ({ framing: {
        kind: 'eye', mode: 'roi', configId: 'test', previewId: 'test', seq: 1, scope: 'hunt.seed',
        roi: { x: 1, y: 2, w: 120, h: 80 }, threshold: 0.8, tplRect: null, template: null,
        prevTemplate: null, touched: { roi: false, template: false, threshold: false }, from: 'hunt', locked: false,
      } })));
    }
    await send({ type: 'devices', devices: devices('7') });
    const first = frame('7', 1);
    unrelated.mockClear();
    await send({ type: 'frame', frame: first });
    expect(getState().frame).toBe(first);
    expect(displayed()).toBe(first);
    expect(images.at(-1)?.src).toBe(first.url);
    const second = frame('7', 2);
    await send({ type: 'frame', frame: second });
    expect(getState().frame).toBe(second);
    expect(displayed()).toBe(page === 'framing' ? first : second);
    expect(unrelated).not.toHaveBeenCalled();
    await send({ type: 'frame.clear' });
    expect(unrelated).toHaveBeenCalled();
    expect(getState().frame).toBeNull();
    expect(displayed()).toBe(page === 'framing' ? first : null);
    await send({ type: 'frame', frame: second });
    await send({ type: 'device.status', devices: devices('8') });
    expect(getState().frame).toBeNull();
    expect(displayed()).toBe(page === 'framing' ? first : null);
    await send({ type: 'frame', frame: second });
    expect(getState().frame).toBeNull();
    const third = frame('8', 3);
    await send({ type: 'frame', frame: third });
    expect(displayed()).toBe(page === 'framing' ? first : third);
    await send({ type: 'sync.reset' });
    expect(getState().frame).toBeNull();
    expect(getState().framing).toBeNull();
    expect(images.every(image => image.onload === null)).toBe(true);
  } finally {
    await act(async () => root.unmount());
    setState(() => initial);
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
  }
});
