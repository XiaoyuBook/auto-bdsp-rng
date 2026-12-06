/**
 * 主窗自绘标题栏的窗口操作。
 *
 * Tauri 主窗使用无边框窗口（`decorations: false`），原生标题栏不再出现在深色界面上方。
 * 拖动、最小化、最大化和关闭都通过宿主命令 `window.*` 完成，宿主只允许主窗调用。
 * 浏览器样例和 Electron 不显示这些控件，这里的函数在非 Tauri 环境下不发请求。
 */
import type { MouseEvent as ReactMouseEvent } from 'react';
import { isTauri } from './backend';
import { api } from '../store';

/** 可交互元素不触发拖动，与 Tauri `data-tauri-drag-region` 的判定一致。 */
const INTERACTIVE = 'button, a, input, select, textarea, label, summary, [role="button"], [role="tab"], [role="menuitem"], [contenteditable=""], [contenteditable="true"], [tabindex]:not([tabindex="-1"]), .pop, [data-no-drag]';

/**
 * 判断一次按下是否应拖动窗口：只认左键，目标及其祖先（到 `root` 为止）都不是可交互元素。
 * `root` 是挂载监听的标题栏容器，其外层元素不参与判定。
 */
export function isWindowDragTarget(target: EventTarget | null, root: Element, button: number): boolean {
  if (button !== 0 || !(target instanceof Element)) return false;
  const hit = target.closest(INTERACTIVE);
  return !hit || !root.contains(hit);
}

/**
 * 标题栏空白处的 `onMouseDown`。单击开始拖动窗口，双击切换最大化。
 * 失败只忽略：拖动由系统接管，没有可向玩家展示的中间状态。
 */
export function windowDragStart(event: ReactMouseEvent<HTMLElement>) {
  if (!isTauri || !isWindowDragTarget(event.target, event.currentTarget, event.button)) return;
  event.preventDefault();
  const command = event.detail >= 2 ? 'window.toggleMaximize' : 'window.startDragging';
  void api().request(command, {}).catch(() => {});
}
