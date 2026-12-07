import type { Backend } from '../contract/types';
import { TauriBackend, type TauriRuntime } from './tauri';

export interface DesktopBridge extends Backend {
  openPreview(): Promise<void>;
}

declare global {
  interface Window {
    __TAURI_INTERNALS__?: TauriRuntime['invokeApi'];
    __TAURI__?: { event?: TauriRuntime['eventApi'] };
  }
}

export const isTauri = typeof window !== 'undefined' && typeof window.__TAURI_INTERNALS__?.invoke === 'function';
/** 异常丢失指针捕获时丢弃宿主拖动状态并归中手柄。 */
export function cancelTauriInput() {
  if (isTauri) void window.__TAURI_INTERNALS__?.invoke('host_input', { command: 'cancel', payload: {} }).catch(() => {});
}

/** 浏览器样例没有 Tauri IPC，由调用方创建本地样例后端。 */
export function createDesktopBackend(host: Window = window): DesktopBridge | null {
  if (typeof host.__TAURI_INTERNALS__?.invoke !== 'function') return null;
  return new TauriBackend({ invokeApi: host.__TAURI_INTERNALS__, eventApi: host.__TAURI__?.event });
}
