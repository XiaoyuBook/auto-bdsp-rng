import { useEffect } from 'react';
import { getState, setState, useStore } from '../store';
import { isTauri } from './backend';
import { isTauriLiveUrl } from './preview';

/** `/live` 每次返回一张 JPEG。保持单请求飞行，换源或卸载时取消旧代请求。 */
export function useTauriPreview(enabled: boolean) {
  const video = useStore(s => s.devices.video);
  const { status, sourceId, sourceWidth, sourceHeight, previewUrl } = video;
  useEffect(() => {
    if (!isTauri || !enabled || status !== 'connected' || !isTauriLiveUrl(previewUrl) || !sourceId || !sourceWidth || !sourceHeight) return;
    const abort = new AbortController();
    let timer: number | undefined;
    let shownUrl: string | undefined;
    const clear = () => {
      if (!shownUrl) return;
      const staleUrl = shownUrl;
      shownUrl = undefined;
      if (getState().frame?.url === staleUrl) setState(() => ({ frame: null }));
      URL.revokeObjectURL(staleUrl);
    };
    const refresh = async () => {
      if (abort.signal.aborted) return;
      let delay = 100;
      try {
        if (document.hidden) return;
        const response = await fetch(previewUrl, { signal: abort.signal });
        if (abort.signal.aborted) return;
        if (response.status === 409) {
          clear();
          delay = 0; // 旧代已封存，等下一次设备状态更新。
          return;
        }
        if (!response.ok) return;
        const seq = response.headers.get('X-Frame-Seq');
        const frameId = seq === null ? NaN : Number(seq);
        const current = getState().frame;
        if (!Number.isSafeInteger(frameId) || frameId < 0 || (current?.sourceId === sourceId && current.frameId >= frameId)) return;
        const blob = await response.blob();
        const state = getState();
        if (abort.signal.aborted || state.devices.video.sourceId !== sourceId || state.devices.video.previewUrl !== previewUrl
          || (state.frame?.sourceId === sourceId && state.frame.frameId >= frameId)) return;
        const oldUrl = shownUrl;
        shownUrl = URL.createObjectURL(blob);
        const frame = { frameId, sourceId, sourceWidth, sourceHeight, ts: Date.now(), url: shownUrl };
        setState(() => ({ frame }));
        if (oldUrl) URL.revokeObjectURL(oldUrl);
      } catch {
        // 首帧超时或未就绪可重试。卸载时由 AbortController 停止循环。
      } finally {
        if (!abort.signal.aborted && delay) timer = window.setTimeout(() => void refresh(), delay);
      }
    };
    void refresh();
    return () => {
      abort.abort();
      window.clearTimeout(timer);
      clear();
    };
  }, [enabled, status, sourceId, sourceWidth, sourceHeight, previewUrl]);
}
