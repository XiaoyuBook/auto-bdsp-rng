// 本机界面开关偏好（只影响显示，不进配置文件）。访问 localStorage 本身可能抛错，读写都放在 try 里。

/** 监看画面上 Adv 与眼睛匹配分数标签；默认隐藏，需要时点画面右上角的眼睛按钮打开。 */
export const EYE_INFO_KEY = 'ui.monitor.eyeInfo';

export function readFlag(key: string, fallback: boolean, storage?: Pick<Storage, 'getItem'> | null): boolean {
  try {
    const value = (storage === undefined ? globalThis.localStorage : storage)?.getItem(key);
    return value === '1' ? true : value === '0' ? false : fallback;
  } catch {
    // 读不到本机存储时按默认显示。
    return fallback;
  }
}

export function saveFlag(key: string, value: boolean, storage?: Pick<Storage, 'setItem'> | null) {
  try {
    (storage === undefined ? globalThis.localStorage : storage)?.setItem(key, value ? '1' : '0');
  } catch {
    // 写入失败只影响下次启动，本次切换仍然生效。
  }
}
