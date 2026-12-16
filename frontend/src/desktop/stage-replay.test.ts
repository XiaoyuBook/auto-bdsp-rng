import { act, createElement, createRef, useCallback, useEffect, useRef, useState } from 'react';
import { expect, it, vi } from 'vitest';
import type { PreviewFrame } from '../contract/types';
import { VideoStage, type StageFocus, type StageHandle, type StageRect } from '../ui/VideoStage';
import { mountSurface } from './tests/surface';

const rects: StageRect[] = [{ id: 'eye', rect: { x: 300, y: 200, w: 200, h: 100 }, color: 'red', editable: true }];

function frame(seq: number, sourceId = '1'): PreviewFrame {
  return { frameId: String(seq), sourceId, sourceWidth: 1920, sourceHeight: 1080, url: `blob:${sourceId}/${seq}`, ts: seq };
}

// 保留原 imgReady 的解码、清理和提交路径。固定视图、无拖拽，记录 draw 选择的帧。
function ImgReadyReference({ frame, paint }: { frame: PreviewFrame | null; paint: (shown: PreviewFrame | null) => void }) {
  const decoded = useRef<{ frame: PreviewFrame; image: HTMLImageElement } | null>(null);
  const [imgReady, setImgReady] = useState(0);
  useEffect(() => {
    if (!frame) {
      decoded.current = null;
      return;
    }
    if (decoded.current?.frame.url === frame.url) {
      decoded.current = { ...decoded.current, frame };
      return;
    }
    const image = new Image();
    image.onload = () => {
      decoded.current = { frame, image };
      setImgReady((n) => n + 1);
    };
    image.src = frame.url;
    return () => { image.onload = null; };
  }, [frame]);

  const hasFrame = frame !== null;
  const frameSource = frame?.sourceId;
  const sw = frame?.sourceWidth ?? 1920;
  const sh = frame?.sourceHeight ?? 1080;
  const draw = useCallback(() => {
    const candidate = decoded.current;
    const shown = hasFrame && candidate
      && candidate.frame.sourceId === frameSource
      && candidate.frame.sourceWidth === sw && candidate.frame.sourceHeight === sh ? candidate : null;
    paint(shown?.frame ?? null);
  }, [hasFrame, frameSource, sw, sh, paint]);
  useEffect(draw, [draw, imgReady]);
  return null;
}

function setup() {
  const surface = mountSurface();
  const ref = createRef<StageHandle>();
  const start = vi.fn(), change = vi.fn(), cancel = vi.fn();
  const render = (frame: PreviewFrame | null, focus?: StageFocus) => act(async () => {
    surface.root.render(createElement(VideoStage, {
      ref, frame, focus, rects, drawable: true, onRectStart: start, onRectChange: change, onRectCancel: cancel,
    }));
  });
  const pointer = (type: string, p: number) => act(async () => {
    const target = surface.nodes.find(node => node.getAttribute('class')?.startsWith('stage'))!;
    surface.dispatch(target, type, { pointerId: 1, button: 0, clientX: p, clientY: p });
  });
  const displayed = () => ref.current!.displayedFrame();
  const load = (image: HTMLImageElement) => act(async () => { image.onload?.(new Event('load')); });
  return { ...surface, ref, render, pointer, displayed, load, start, change, cancel };
}

it('穷举三张图片的六种解码顺序，只有当前帧可绘制，换源、清空和卸载均撤销旧回调', async () => {
  const { root, render, displayed, images, drawImage } = setup();
  try {
    for (const a of [0, 1, 2]) for (const b of [0, 1, 2]) {
      if (a === b) continue;
      const order = [a, b, 3 - a - b];
      const frames = [frame(1), frame(2), frame(3)];
      images.length = 0;
      const callbacks: Array<(event: Event) => void> = [];
      for (const f of frames) {
        await render(f);
        const image = images.at(-1)!;
        // 模拟已经进入队列的回调。即使后续清理了 onload，仍直接调用当时捕获的函数。
        callbacks.push(image.onload!.bind(image));
      }
      expect(images[0].onload).toBeNull();
      expect(images[1].onload).toBeNull();
      drawImage.mockClear();
      let expected = null;
      for (const index of order) {
        await act(async () => { callbacks[index](new Event('load')); });
        if (index === 2) expected = frames[2];
        expect(displayed(), `解码顺序 ${order}，步骤 ${index}`).toBe(expected);
      }
      expect(drawImage).toHaveBeenCalledOnce();
      expect(drawImage.mock.calls[0][0]).toBe(images[2]);
      await render(frame(4));
      await render(frame(1, '2'));
      expect(displayed()).toBeNull();
      expect(images[3].onload).toBeNull();
      await render(null);
      expect(images[4].onload).toBeNull();
      expect(displayed()).toBeNull();
    }
    await render(frame(5));
  } finally {
    await act(async () => root.unmount());
    vi.unstubAllGlobals();
  }
  expect(images.at(-1)?.onload).toBeNull();
});

it('按实际绑定的 onload 分发，逐步对照 imgReady 的画面、清帧和换源结果', async () => {
  const { root, render, load, images, displayed, drawImage } = setup();
  const frames = [frame(1), frame(2), frame(3), frame(1, '2'), { ...frame(2, '2'), sourceWidth: 1280 }];
  const replay = async (reference: boolean, schedule: number[]) => {
    images.length = 0;
    drawImage.mockClear();
    let shown: PreviewFrame | null = null;
    const painted: PreviewFrame[] = [];
    const paint = (next: PreviewFrame | null) => {
      shown = next;
      if (next) painted.push(next);
    };
    const trace = [];
    for (const step of schedule) {
      // 正数提交帧，负数尝试分发对应图片的 load，零清帧。原路径按清理后的监听状态派发。
      if (step < 0) {
        await load(images[-step - 1]);
      } else {
        const next = frames[step - 1] ?? null;
        if (reference) {
          await act(async () => root.render(createElement(ImgReadyReference, { frame: next, paint })));
        } else {
          await render(next);
        }
      }
      trace.push(reference ? shown : displayed());
    }
    await act(async () => root.render(null));
    return { trace, urls: reference ? painted.map(f => f.url) : drawImage.mock.calls.map(([image]) => image.src) };
  };
  try {
    for (const a of [1, 2, 3]) for (const b of [1, 2, 3]) {
      if (a === b) continue;
      const order = [a, b, 6 - a - b];
      for (const firstReady of [false, true]) {
        const schedule = [1, ...(firstReady ? [-1] : []), 2, 3,
          ...order.filter(id => !firstReady || id !== 1).map(id => -id), 4, -4, 5, 0, -5];
        const expected = await replay(true, schedule);
        expect(await replay(false, schedule), `回放 ${schedule}`).toEqual(expected);
      }
    }
  } finally {
    await act(async () => root.unmount());
    vi.unstubAllGlobals();
  }
});

it('SPEC-15/27：解码等待期间改变焦点和 DPR，按最新视图绘图并保持画布坐标', async () => {
  const { root, render, load, images, ref, context, drawImage, nodes } = setup();
  try {
    const first = frame(1);
    await render(first);
    await render(first, { rect: rects[0].rect, pad: 0.5 });
    const view = ref.current!.view()!;
    window.devicePixelRatio = 2;
    await load(images[0]);
    expect(images).toHaveLength(1);
    expect(context.setTransform).toHaveBeenLastCalledWith(2, 0, 0, 2, 0, 0);
    expect(drawImage).toHaveBeenLastCalledWith(images[0], view.ox, view.oy, 1920 * view.scale, 1080 * view.scale);
    const canvas = nodes.find(n => n.tagName === 'CANVAS') as HTMLCanvasElement;
    expect([canvas.width, canvas.height]).toEqual([768, 432]);
  } finally {
    await act(async () => root.unmount());
    vi.unstubAllGlobals();
  }
});

it.each(['same', 'source', 'size', 'clear'] as const)('SPEC-15/27：拖拽时新图解码，按原定格提交或取消 %s', async mode => {
  const { root, render, pointer, displayed, load, images, start, change, cancel, drawImage } = setup();
  try {
    const first = frame(1);
    const next = mode === 'clear' ? null : { ...frame(2, mode === 'source' ? '2' : '1'), sourceWidth: mode === 'size' ? 1280 : 1920 };
    await render(first);
    await load(images[0]);
    await pointer('pointerdown', 10);
    expect(start).toHaveBeenCalledWith(first);
    await render(next);
    if (next) await load(images[1]);
    // 保留原 draw 对拖拽定格、来源和尺寸的判定。
    const shown = next && first.sourceId === next.sourceId && first.sourceWidth === next.sourceWidth
      && first.sourceHeight === next.sourceHeight ? first : null;
    expect(displayed()).toBe(shown);
    if (shown) expect(drawImage.mock.lastCall?.[0]).toBe(images[0]);
    await pointer('pointerup', 32);
    expect(displayed()).toBe(next);
    if (shown) {
      expect(change).toHaveBeenCalledWith('eye', { x: 50, y: 50, w: 110, h: 110 }, true, first);
      expect(cancel).not.toHaveBeenCalled();
    } else {
      expect(change).not.toHaveBeenCalled();
      expect(cancel).toHaveBeenCalledWith(true);
    }
  } finally {
    await act(async () => root.unmount());
    vi.unstubAllGlobals();
  }
});

it('SPEC-27：拖动中已解码候选被替换，松手和缩放只能重绘已显示帧', async () => {
  const { root, render, pointer, displayed, load, images, drawImage, change, ref } = setup();
  try {
    const first = frame(1);
    const last = frame(3);
    await render(first);
    await load(images[0]);
    await pointer('pointerdown', 10);
    await render(frame(2));
    const late = images[1].onload!.bind(images[1]);
    await load(images[1]);
    await render(last);
    drawImage.mockClear();
    await act(async () => { late(new Event('load')); });
    await pointer('pointerup', 32);
    await act(async () => ref.current!.fit());
    expect(change).toHaveBeenLastCalledWith('eye', { x: 50, y: 50, w: 110, h: 110 }, true, first);
    expect(displayed()).toBe(first);
    expect(drawImage.mock.calls.some(([image]) => image === images[1])).toBe(false);
    await load(images[2]);
    expect(displayed()).toBe(last);
  } finally {
    await act(async () => root.unmount());
    vi.unstubAllGlobals();
  }
});

it('SPEC-27：drawImage 失败时不能把没有画出的候选交给业务按钮', async () => {
  const { root, render, displayed, images, drawImage } = setup();
  try {
    await render(frame(1));
    drawImage.mockImplementationOnce(() => { throw new Error('绘制失败'); });
    expect(() => images[0].onload!(new Event('load'))).toThrow('绘制失败');
    expect(displayed()).toBeNull();
  } finally {
    await act(async () => root.unmount());
    vi.unstubAllGlobals();
  }
});
