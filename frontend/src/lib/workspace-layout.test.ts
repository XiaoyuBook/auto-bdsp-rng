import { describe, expect, it, vi } from 'vitest';
import {
  clampMonitorWidth,
  createZoomCoalescer,
  monitorWidthBounds,
  railWidthForViewport,
  stepZoomFactor,
} from './workspace-layout';

describe('workspace-layout', () => {
  it('按 CSS 断点返回导航栏宽度并计算监看栏边界', () => {
    expect(railWidthForViewport(900)).toBe(56);
    expect(railWidthForViewport(960)).toBe(56);
    expect(railWidthForViewport(1100)).toBe(168);
    expect(railWidthForViewport(1180)).toBe(186);

    // 1180px 宽屏：1180 - 186 - 560 = 434，默认 27% = 318.6 -> 至少 320
    expect(monitorWidthBounds(1180)).toEqual({ min: 300, max: 434, def: 320 });
    // 1600px 宽屏：1600 - 186 - 560 = 854 -> 上限 720，默认 27% = 432
    expect(monitorWidthBounds(1600)).toEqual({ min: 300, max: 720, def: 432 });
    // 2400px 宽屏：默认上限 520
    expect(monitorWidthBounds(2400)).toEqual({ min: 300, max: 720, def: 520 });
    // 超窄视口保持最小 300
    expect(monitorWidthBounds(800)).toEqual({ min: 300, max: 300, def: 300 });

    // 主区大画布占用（OCR / 搜图标签）：1440px 默认窗宽下默认宽度与普通页同为 389px（0px 跳变），上限按主区 680px 保底收至 574px
    expect(monitorWidthBounds(1440)).toEqual({ min: 300, max: 694, def: 389 });
    expect(monitorWidthBounds(1440, { canvasBusy: true })).toEqual({ min: 300, max: 574, def: 389 });
    expect(monitorWidthBounds(1180, { canvasBusy: true })).toEqual({ min: 300, max: 314, def: 314 });
  });

  it('按当前视口范围裁剪监看栏目标宽度', () => {
    expect(clampMonitorWidth(null, 1600)).toBe(432);
    expect(clampMonitorWidth(undefined, 1600)).toBe(432);
    expect(clampMonitorWidth(220, 1600)).toBe(300);
    expect(clampMonitorWidth(900, 1600)).toBe(720);
    expect(clampMonitorWidth(500, 1180)).toBe(434);
    expect(clampMonitorWidth(420, 1440, { canvasBusy: true })).toBe(420);
    expect(clampMonitorWidth(640, 1440, { canvasBusy: true })).toBe(574);
  });

  it('按 5% 步进并裁剪界面缩放倍率', () => {
    expect(stepZoomFactor(null, '+')).toBe(1.05);
    expect(stepZoomFactor(1.05, '=')).toBe(1.1);
    expect(stepZoomFactor(1.25, '+')).toBe(1.25);
    expect(stepZoomFactor(0.5, '-')).toBe(0.5);
    expect(stepZoomFactor(0.85, '0')).toBe(1);
  });

  it('连续缩放快捷键在上一笔提交未返回时乐观递增并合并中间值', async () => {
    let saved: number | null = 1;
    const resolvers: Array<(ok: boolean) => void> = [];
    const committed: number[] = [];
    const coalescer = createZoomCoalescer({
      getCurrent: () => saved,
      commit: (zoomFactor) => {
        committed.push(zoomFactor);
        return new Promise<boolean>((resolve) => {
          resolvers.push((ok) => {
            if (ok) saved = zoomFactor;
            resolve(ok);
          });
        });
      },
    });

    // 连续按 3 次 Ctrl++：第一笔发出 1.05，后两次乐观递增到 1.15 并合并中间的 1.10
    expect(coalescer.step('+')).toBe(1.05);
    expect(coalescer.step('+')).toBe(1.1);
    expect(coalescer.step('+')).toBe(1.15);
    expect(committed).toEqual([1.05]);

    resolvers.shift()!(true);
    await Promise.resolve();
    await Promise.resolve();
    expect(committed).toEqual([1.05, 1.15]);

    resolvers.shift()!(true);
    await Promise.resolve();
    await Promise.resolve();
    expect(saved).toBe(1.15);
  });

  it('边界无变化时跳过重复提交，自动模式下 Ctrl+0 仍显式提交 100%', async () => {
    let saved: number | null = null;
    const commit = vi.fn(async (zoomFactor: number) => {
      saved = zoomFactor;
      return true;
    });
    const coalescer = createZoomCoalescer({ getCurrent: () => saved, commit });

    // null(自动) -> Ctrl+0 应显式提交 1
    expect(coalescer.step('0')).toBe(1);
    await Promise.resolve();
    expect(commit).toHaveBeenCalledTimes(1);
    expect(commit).toHaveBeenLastCalledWith(1);

    // 已经是 1 时再按 Ctrl+0 不发多余请求
    expect(coalescer.step('0')).toBe(1);
    expect(commit).toHaveBeenCalledTimes(1);

    // 到上限 1.25 后继续放大不再发起请求
    saved = 1.25;
    expect(coalescer.step('+')).toBe(1.25);
    expect(commit).toHaveBeenCalledTimes(1);
  });

  it('提交失败时放弃排队目标并回退到已保存基准', async () => {
    let saved: number | null = 1;
    let finishFirst!: (ok: boolean) => void;
    const commit = vi.fn(() => new Promise<boolean>((resolve) => { finishFirst = resolve; }));
    const coalescer = createZoomCoalescer({ getCurrent: () => saved, commit });

    expect(coalescer.step('+')).toBe(1.05);
    expect(coalescer.step('+')).toBe(1.1);
    finishFirst(false);
    await Promise.resolve();
    await Promise.resolve();

    // 失败后不会继续发送 1.10，且下一次按键重新从已保存值 1.0 起算
    expect(commit).toHaveBeenCalledTimes(1);
    expect(coalescer.step('-')).toBe(0.95);
    expect(commit).toHaveBeenCalledTimes(2);
    expect(commit).toHaveBeenLastCalledWith(0.95);
    finishFirst(true);
  });
});
