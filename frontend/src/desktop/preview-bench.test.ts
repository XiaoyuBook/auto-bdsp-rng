import { act, createElement, Profiler } from 'react';
import { createRoot } from 'react-dom/client';
import { expect, it, vi } from 'vitest';
import { App } from '../App';
import { getState, setState } from '../store';
import { Monitor, Rail } from '../ui/Shell';
import { VideoStage } from '../ui/VideoStage';

const counts = vi.hoisted(() => ({ listeners: 0, selectors: 0, commits: 0 }));

// 保留 React 订阅和调度。两种被测窗口的外部订阅都来自 useStore，读一次快照执行一次选择器。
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
    subscribe: () => () => {},
    request: async (command: string) => {
      switch (command) {
        case 'prefs.get': case 'capture.state': return {};
        case 'window.state': return { maximized: false };
        case 'controller.getKeyboard': return { enabled: false, available: false };
        case 'preview.prefs.get': return { alwaysOnTop: false, showOverlay: false };
        case 'app.rendererReady': return;
        default: throw new Error(`意外的宿主请求 ${command}`);
      }
    },
  }),
}));

// Node 环境只模拟 ReactDOM 需要的宿主节点和画布。图片就绪由测试逐帧触发。
function mountSurface(hash: string) {
  const drawImage = vi.fn();
  const context = { setTransform() {}, clearRect() {}, fillRect() {}, drawImage };
  const doc = Object.assign(new EventTarget(), { hidden: false });
  const element = (tag: string) => Object.assign(new EventTarget(), {
    ownerDocument: doc, nodeType: 1, tagName: tag.toUpperCase(), nodeName: tag.toUpperCase(),
    options: [], style: { setProperty() {}, removeProperty() {} },
    setAttribute() {}, setAttributeNS() {}, removeAttribute() {}, appendChild() {}, removeChild() {},
    getContext: () => context,
  });
  Object.assign(doc, {
    body: Object.assign(element('body'), { classList: { remove() {} } }),
    createElement: element,
    createElementNS: (_: string, tag: string) => element(tag),
    createTextNode: (text: string) => ({ nodeType: 3, nodeValue: text }),
  });
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('document', doc);
  vi.stubGlobal('location', { hash });
  vi.stubGlobal('window', Object.assign(new EventTarget(), {
    document: doc, setTimeout, clearTimeout, innerWidth: 1280, innerHeight: 720,
    HTMLIFrameElement: class {},
    matchMedia: () => Object.assign(new EventTarget(), { matches: true }),
  }));
  vi.stubGlobal('ResizeObserver', class {
    constructor(private notify: (entries: { contentRect: { width: number; height: number } }[]) => void) {}
    observe() { this.notify([{ contentRect: { width: 384, height: 216 } }]); }
    disconnect() {}
  });
  const images: HTMLImageElement[] = [];
  vi.stubGlobal('Image', class {
    constructor() { images.push(this as unknown as HTMLImageElement); }
  });
  return { root: createRoot(document.createElement('div')), images, drawImage };
}

it.each(['', '#/preview'])('bench 预览逐帧计数，窗口 "%s"', async (hash) => {
  vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout', 'performance'] });
  const initial = getState();
  const { root, images, drawImage } = mountSurface(hash);
  // forwardRef 的 render 在收到新帧和图片解码完成时均可被 React 调用。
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
        headers: { 'X-Frame-Key': String(seq + 100), 'X-Frame-Seq': String(seq) },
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
    console.log(`preview ${hash || 'main'} n=${samples.length} median=max ${JSON.stringify(samples[0])}`);
  } finally {
    await act(async () => root.unmount());
    setState(() => initial);
    vi.restoreAllMocks();
    vi.unstubAllGlobals();
    vi.useRealTimers();
  }
});
