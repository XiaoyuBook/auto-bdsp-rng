// 说明文字的显示方式：简洁模式只在标签旁放说明图标，详细模式把说明直接写在行内。只是本机界面偏好。
export type HintMode = 'concise' | 'detailed';

const KEY = 'ui.hints';

export function readHintMode(storage: Pick<Storage, 'getItem'> | undefined = globalThis.localStorage): HintMode {
  try {
    return storage?.getItem(KEY) === 'detailed' ? 'detailed' : 'concise';
  } catch {
    // 无法读取本机存储时按默认的简洁模式显示，不影响任何配置。
    return 'concise';
  }
}

export function saveHintMode(mode: HintMode, storage: Pick<Storage, 'setItem'> | undefined = globalThis.localStorage) {
  try {
    storage?.setItem(KEY, mode);
  } catch {
    // 写入失败只影响下次启动的显示方式，本次切换仍然生效。
  }
}

/** 根元素的 data-hints 决定说明的显示方式，见 styles.css「说明文字」。 */
export function applyHintMode(mode: HintMode, root: HTMLElement | undefined = globalThis.document?.documentElement) {
  if (root) root.dataset.hints = mode;
}
