/** 工作区布局与界面缩放的纯计算与合并调度工具。 */

export const MONITOR_MIN_WIDTH = 300;
export const MONITOR_MAX_WIDTH = 720;
export const MAIN_MIN_WIDTH = 560;
/** OCR 区域 / 搜图标签页内含「大画布 + 右侧属性卡」双栏布局，主区至少保留 680px 以免挤压画布。 */
export const CANVAS_BUSY_MAIN_MIN_WIDTH = 680;

export const ZOOM_MIN = 0.5;
export const ZOOM_MAX = 1.25;
export const ZOOM_STEP = 0.05;

export type ZoomShortcutKey = '=' | '+' | '-' | '0';

/**
 * 与 `styles.css` 中 `@media` 断点保持一致的左侧导航栏宽度（CSS 像素）。
 * 避免在窗口缩放或拖动分栏时读取 `getComputedStyle` 触发同步样式重算。
 */
export function railWidthForViewport(viewportWidth: number): number {
  if (viewportWidth <= 960) return 56;
  if (viewportWidth <= 1100) return 168;
  return 186;
}

export interface MonitorLayoutOptions {
  /** 主区大画布双栏页面激活时提高主区保底宽度，与 `.body.with-mon.canvas-busy` 的 `--main-min` 一致。 */
  canvasBusy?: boolean;
}

/**
 * 计算当前视口宽度下右侧监看栏的最小、最大和默认宽度（CSS 像素）。
 * 公式与 `.body.with-mon` 中的 CSS `min()/max()/clamp()` 保持一致：普通页主区至少保留 560px，
 * 大画布双栏页至少保留 680px，监看栏上限 720px，常规宽屏下切页保持同一默认/目标宽度不跳变。
 */
export function monitorWidthBounds(viewportWidth: number, options?: MonitorLayoutOptions) {
  const mainMin = options?.canvasBusy ? CANVAS_BUSY_MAIN_MIN_WIDTH : MAIN_MIN_WIDTH;
  const min = MONITOR_MIN_WIDTH;
  const max = Math.max(min, Math.min(MONITOR_MAX_WIDTH, viewportWidth - railWidthForViewport(viewportWidth) - mainMin));
  const def = Math.round(Math.min(max, Math.max(320, Math.min(520, viewportWidth * 0.27))));
  return { min, max, def };
}

/** 将目标宽度（`null`/`undefined` 表示使用默认宽度）裁剪到当前视口允许区间内。 */
export function clampMonitorWidth(width: number | null | undefined, viewportWidth: number, options?: MonitorLayoutOptions): number {
  const bounds = monitorWidthBounds(viewportWidth, options);
  return Math.round(Math.min(bounds.max, Math.max(bounds.min, width ?? bounds.def)));
}

/** 根据 `Ctrl + +/-/0` 按键计算下一个界面缩放倍率（范围 `[0.5, 1.25]`，步进 5%）。 */
export function stepZoomFactor(current: number | null | undefined, key: ZoomShortcutKey): number {
  if (key === '0') return 1;
  const base = current ?? 1;
  const delta = key === '-' ? -ZOOM_STEP : ZOOM_STEP;
  return Math.max(ZOOM_MIN, Math.min(ZOOM_MAX, Math.round((base + delta) * 100) / 100));
}

export interface ZoomCoalescerOptions {
  /** 读取当前已确认的缩放倍率；`null`/`undefined` 表示自动模式。 */
  getCurrent: () => number | null | undefined;
  /** 提交目标倍率到宿主；返回 `true` 表示保存成功，`false` 表示失败需放弃后续待合并目标。 */
  commit: (zoomFactor: number) => Promise<boolean>;
}

export interface ZoomCoalescer {
  /** 响应一次缩放快捷键，乐观推进目标并在请求进行中合并中间按键。 */
  step: (key: ZoomShortcutKey) => number;
  /** 组件卸载时停止继续发起未执行的合并请求。 */
  dispose: () => void;
}

/**
 * 合并连续 `Ctrl +/-/0` 缩放按键：
 * 在上一笔 `prefs.save` 未返回时按本地目标继续累加，避免读取旧状态吞按键或堆叠多余磁盘写入。
 */
export function createZoomCoalescer({ getCurrent, commit }: ZoomCoalescerOptions): ZoomCoalescer {
  let target: number | null = null;
  let queued: number | null = null;
  let inFlight = false;
  let disposed = false;

  const flush = async (initial: number) => {
    inFlight = true;
    let current = initial;
    try {
      while (!disposed) {
        const ok = await commit(current);
        if (!ok || disposed) break;
        if (queued === null || queued === current) break;
        current = queued;
        queued = null;
      }
    } finally {
      inFlight = false;
      queued = null;
      target = null;
    }
  };

  return {
    step(key) {
      const saved = getCurrent();
      const base = target ?? saved ?? 1;
      const next = stepZoomFactor(base, key);
      if (disposed) return next;
      // 空闲且目标与已确认偏好严格一致（区分 null=自动 与 1=100%）时跳过无效请求。
      if (!inFlight && saved === next) return next;
      target = next;
      if (inFlight) {
        queued = next;
        return next;
      }
      void flush(next);
      return next;
    },
    dispose() {
      disposed = true;
      queued = null;
      target = null;
    },
  };
}
