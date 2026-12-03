import type { DelayStrategy, HuntConfig, HuntDelay, HuntDelayUpdate, StarterDelaysBySpecies } from '../contract/types';

export const STARTER_DELAY_LIMIT = 78;
export const MAX_HUNT_DELAY = 2_147_483_647;
export const MAX_HUNT_SEARCH_RANGE = 1_000_000_000;
export const MAX_HUNT_REVERSE_WINDOW = 10_000;
export const DEFAULT_HUNT_DELAY: HuntDelay = { strategy: 'fixed', base: 100, nextEstimate: 100, window: 5 };
export const DEFAULT_STARTER_DELAY: HuntDelay = { ...DEFAULT_HUNT_DELAY, base: 66, nextEstimate: 66 };

export const STRATEGY: Record<DelayStrategy, string> = { fixed: '固定 delay', last: '上次实际', mode: '众数', median: '中位数', rolling: '滚动平均', ema: '指数平滑', trimmed: '截尾平均', dense: '密集区间' };

export function huntDelay(config: HuntConfig, starter: boolean, effective?: HuntDelay, species = config.target.species): HuntDelay {
  if (effective) return effective;
  const initialProfile = config.delay;
  const legacyWasEdited = initialProfile.strategy !== 'fixed' || initialProfile.base !== DEFAULT_HUNT_DELAY.base || initialProfile.window !== DEFAULT_HUNT_DELAY.window
    || (initialProfile.multiCandidatePolicy ?? 'ignore') !== 'ignore' || (initialProfile.ewmaAlpha ?? 0.5) !== 0.5 || (initialProfile.denseIntervalWidth ?? 2) !== 2;
  const legacy = config.delaySpecies === species || (config.delaySpecies == null && config.target.species === species && legacyWasEdited)
    ? initialProfile : undefined;
  const ordinary = config.delaysBySpecies?.[species] ?? legacy;
  if (!starter) return ordinary ?? DEFAULT_HUNT_DELAY;
  return config.starterDelaysBySpecies?.[species] ?? (config.target.species === species ? config.starterDelay : undefined) ?? ordinary ?? DEFAULT_STARTER_DELAY;
}

function profileChanges(draft: StarterDelaysBySpecies = {}, saved: StarterDelaysBySpecies = {}): StarterDelaysBySpecies {
  const changes: StarterDelaysBySpecies = {};
  for (const [key, delay] of Object.entries(draft)) {
    if (!delay) continue;
    const species = Number(key);
    const previous = saved[species];
    if (!previous || previous.strategy !== delay.strategy || previous.base !== delay.base || previous.window !== delay.window
      || (previous.multiCandidatePolicy ?? 'ignore') !== (delay.multiCandidatePolicy ?? 'ignore')
      || (previous.ewmaAlpha ?? 0.5) !== (delay.ewmaAlpha ?? 0.5)
      || (previous.denseIntervalWidth ?? 2) !== (delay.denseIntervalWidth ?? 2)) changes[species] = delay;
  }
  return changes;
}

export function huntDelayUpdates(draft: HuntConfig, saved: HuntConfig): HuntDelayUpdate[] {
  return ([false, true] as const).flatMap((starter) => {
    const key = starter ? 'starterDelaysBySpecies' : 'delaysBySpecies';
    return Object.entries(profileChanges(draft[key], saved[key])).flatMap(([species, delay]) =>
      delay ? [{ species: Number(species), starter, delay }] : []);
  });
}

export function applyHuntDelayUpdates(config: HuntConfig, updates: HuntDelayUpdate[]): HuntConfig {
  return updates.reduce((result, { species, starter, delay }) => {
    const key = starter ? 'starterDelaysBySpecies' : 'delaysBySpecies';
    return { ...result, [key]: { ...result[key], [species]: delay } };
  }, config);
}

export function huntShinyThreshold(config: HuntConfig, starter: boolean): number {
  const legacyStarter = config.starterAuto && config.starterShinyThresholdSec == null;
  if (starter) return config.starterShinyThresholdSec ?? (legacyStarter ? config.shinyThresholdSec : undefined) ?? 5;
  return legacyStarter ? 4 : config.shinyThresholdSec ?? 4;
}

export function shinyThresholdText(seconds: number): string {
  return seconds === 0 ? '自动 OCR 判闪已关闭' : `${seconds.toFixed(2)} 秒`;
}
