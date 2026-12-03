import type { HuntConfig, HuntDelay } from '../contract/types';

export const STARTER_DELAY_LIMIT = 78;
const DEFAULT_STARTER_DELAY: HuntDelay = { strategy: 'fixed', base: 66, nextEstimate: 66, window: 5 };

export function huntDelay(config: HuntConfig, starter: boolean, effective?: HuntDelay): HuntDelay {
  if (effective) return effective;
  const delay = config.delay;
  if (!starter) return delay;
  if (config.starterDelay) return config.starterDelay;
  return delay.strategy === 'fixed' && delay.base === 100 && delay.window === 5 ? DEFAULT_STARTER_DELAY : delay;
}

export function huntShinyThreshold(config: HuntConfig, starter: boolean): number {
  return starter ? config.starterShinyThresholdSec ?? 5 : config.shinyThresholdSec ?? 4;
}

export function shinyThresholdText(seconds: number): string {
  return seconds === 0 ? '自动 OCR 判闪已关闭' : `${seconds.toFixed(2)} 秒`;
}
