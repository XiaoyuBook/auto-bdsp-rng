import type { PreviewFrame } from '../contract/types';

export function frameIdentity(frame: PreviewFrame) {
  return { frameId: frame.frameId, sourceId: frame.sourceId };
}

export function errorText(error: unknown) {
  return error instanceof Error ? error.message : String(error);
}

export function frameError(error: unknown, retry: string) {
  const message = errorText(error);
  return /FRAME_EXPIRED|(?:帧|原始画面).{0,10}(过期|失效)|frame.{0,20}(expired|stale)/i.test(message) ? `原始帧已过期。${retry}` : message;
}
