import type { PreviewFrame, VideoState } from '../contract/types';

const PREVIEW_ORIGIN = 'http://bdsp-preview.localhost';
const LIVE_PREFIX = `${PREVIEW_ORIGIN}/live/`;

/** Tauri 按需预览地址的代数由后端分配。Electron 的 MJPEG 地址无此路径。 */
export function isTauriLiveUrl(url: string | undefined): url is `${typeof LIVE_PREFIX}${string}` {
  return !!url?.startsWith(LIVE_PREFIX);
}

export function normalizeVideo(video: VideoState): VideoState {
  if (video.previewUrl || video.status !== 'connected' || !video.sourceId || !/^\d+$/.test(video.sourceId)) return video;
  return { ...video, previewUrl: `${LIVE_PREFIX}${video.sourceId}` };
}

export function normalizeFrame(frame: PreviewFrame, kind: 'frame' | 'pinned'): PreviewFrame {
  if (frame.url || !frame.sourceId || !/^\d+$/.test(frame.sourceId)) return frame;
  return { ...frame, url: `${PREVIEW_ORIGIN}/${kind}/${frame.sourceId}/${frame.frameId}` };
}

export function draftUrl(draftId: string): string {
  return `${PREVIEW_ORIGIN}/draft/${encodeURIComponent(draftId)}`;
}
