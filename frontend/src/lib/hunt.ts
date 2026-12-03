import type { HuntConfig, HuntDelay, StarterDelaysBySpecies } from '../contract/types';

export const STARTER_DELAY_LIMIT = 78;
export const DEFAULT_STARTER_DELAY: HuntDelay = { strategy: 'fixed', base: 66, nextEstimate: 66, window: 5 };

export function huntDelay(config: HuntConfig, starter: boolean, effective?: HuntDelay, species = config.target.species): HuntDelay {
  if (effective) return effective;
  if (!starter) return config.delay;
  const configured = config.starterDelaysBySpecies?.[species];
  if (configured) return configured;
  const normal = config.delay;
  const hasNormalOverride = normal.strategy !== 'fixed' || normal.base !== 100 || normal.window !== 5;
  return config.delaySpecies === species && hasNormalOverride ? normal : DEFAULT_STARTER_DELAY;
}

export function starterDelayChanges(draft: StarterDelaysBySpecies = {}, saved: StarterDelaysBySpecies = {}): StarterDelaysBySpecies {
  const changes: StarterDelaysBySpecies = {};
  for (const [key, delay] of Object.entries(draft)) {
    if (!delay) continue;
    const species = Number(key);
    const previous = saved[species];
    if (previous?.strategy !== delay.strategy || previous.base !== delay.base || previous.window !== delay.window) {
      changes[species] = delay;
    }
  }
  return changes;
}

export function huntShinyThreshold(config: HuntConfig, starter: boolean): number {
  const legacyStarter = config.starterAuto && config.starterShinyThresholdSec == null;
  if (starter) return config.starterShinyThresholdSec ?? (legacyStarter ? config.shinyThresholdSec : undefined) ?? 5;
  return legacyStarter ? 4 : config.shinyThresholdSec ?? 4;
}

export function shinyThresholdText(seconds: number): string {
  return seconds === 0 ? '自动 OCR 判闪已关闭' : `${seconds.toFixed(2)} 秒`;
}
