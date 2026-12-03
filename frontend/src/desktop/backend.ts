import type { Backend, BackendEvent, Commands } from '../contract/types';

export interface DesktopBridge extends Backend {
  openPreview(): Promise<void>;
}

declare global {
  interface Window {
    desktop?: DesktopBridge;
  }
}

export const isDesktop = !!window.desktop || /\bElectron\//.test(navigator.userAgent);

export class DesktopBackend implements Backend {
  constructor(private readonly bridge = window.desktop) {}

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
