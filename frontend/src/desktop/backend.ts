import type { Backend, BackendEvent, Commands } from '../contract/types';
import { TauriBackend, type TauriRuntime } from './tauri';

export interface DesktopBridge extends Backend {
  openPreview(): Promise<void>;
}

declare global {
  interface Window {
    desktop?: DesktopBridge;
    __TAURI_INTERNALS__?: TauriRuntime['invokeApi'];
    __TAURI__?: { event?: TauriRuntime['eventApi'] };
  }
}

export const isTauri = typeof window !== 'undefined' && typeof window.__TAURI_INTERNALS__?.invoke === 'function';
export const isDesktop = typeof window !== 'undefined' && (isTauri || !!window.desktop || /\bElectron\//.test(window.navigator.userAgent));

/** 异常丢失指针捕获时丢弃宿主拖动状态并归中手柄。 */
export function cancelTauriInput() {
  if (isTauri) void window.__TAURI_INTERNALS__?.invoke('host_input', { command: 'cancel', payload: {} }).catch(() => {});
}

/** Tauri 优先。纯浏览器交给现有样例入口；Electron 桥加载失败时保留明确的错误。 */
export function createDesktopBackend(host: Window = window): DesktopBridge | null {
  if (typeof host.__TAURI_INTERNALS__?.invoke === 'function') {
    return new TauriBackend({ invokeApi: host.__TAURI_INTERNALS__, eventApi: host.__TAURI__?.event });
  }
  return host.desktop || /\bElectron\//.test(host.navigator.userAgent) ? new DesktopBackend(host.desktop ?? null) : null;
}

export class DesktopBackend implements Backend {
  constructor(private readonly bridge: DesktopBridge | null | undefined = window.desktop) {}

  async request<K extends keyof Commands>(cmd: K, payload: Commands[K]['req']): Promise<Commands[K]['res']> {
    return this.requireBridge().request(cmd, payload);
  }

  subscribe(listener: (event: BackendEvent) => void): () => void {
    return this.requireBridge().subscribe(listener);
  }

  async openPreview(): Promise<void> {
    await this.requireBridge().openPreview();
  }

  private requireBridge(): DesktopBridge {
    if (!this.bridge) throw new Error('桌面通信桥未加载，请重新启动桌面应用。');
    return this.bridge;
  }
}
