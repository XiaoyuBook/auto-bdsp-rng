import { describe, expect, it } from 'vitest';
import type { HuntConfig, HuntDelay } from '../contract/types';
import { applyHuntDelayUpdates, DEFAULT_HUNT_DELAY, huntDelay, huntDelayUpdates } from './hunt';
import { activeFields, characteristicName, characteristicOptions, filterCharacteristicIds, groupText } from './target';

const profile = (base: number): HuntDelay => ({ ...DEFAULT_HUNT_DELAY, base, nextEstimate: base });
const config = { target: { species: 493, groups: [{ shiny: 'any' }] }, delay: DEFAULT_HUNT_DELAY } as HuntConfig;

describe('定点 Delay 兼容', () => {
  it('普通物种各自回显，首次御三家继承显式保存的 100', () => {
    const saved = applyHuntDelayUpdates(config, [
      { species: 493, starter: false, delay: profile(43) },
      { species: 491, starter: false, delay: profile(57) },
      { species: 393, starter: false, delay: profile(100) },
    ]);
    expect(huntDelay(saved, false, undefined, 493).base).toBe(43);
    expect(huntDelay(saved, false, undefined, 491).base).toBe(57);
    expect(huntDelay(saved, true, undefined, 393).base).toBe(100);
    expect(huntDelay(saved, true, undefined, 390).base).toBe(66);
    const edited = applyHuntDelayUpdates(saved, [{ species: 393, starter: true, delay: profile(72) }]);
    expect(huntDelay(edited, true, undefined, 393).base).toBe(72);
    expect(huntDelay(edited, false, undefined, 393).base).toBe(100);
  });

  it('按模式保存策略参数，忽略服务端派生的估计与推荐值', () => {
    const delay = { ...profile(72), strategy: 'ema' as const, ewmaAlpha: 0.42, multiCandidatePolicy: 'weighted' as const };
    const saved = applyHuntDelayUpdates(config, [{ species: 393, starter: true, delay }]);
    const normalized = applyHuntDelayUpdates(saved, [{ species: 393, starter: true, delay: { ...delay, nextEstimate: 71, recommendedBase: 66 } }]);
    expect(huntDelayUpdates(normalized, saved)).toEqual([]);
    const changed = { ...delay, ewmaAlpha: 0.63, denseIntervalWidth: 10 };
    expect(huntDelayUpdates(applyHuntDelayUpdates(saved, [{ species: 393, starter: true, delay: changed }]), saved))
      .toEqual([{ species: 393, starter: true, delay: changed }]);
  });
});

describe('定点筛选兼容', () => {
  it('使用 PokeFinder 的原始个性编号，兼容旧文本', () => {
    expect(characteristicOptions()).toContainEqual({ id: 26, label: '有一点点爱慕虚荣', stat: 4 });
    expect(characteristicOptions()).toContainEqual({ id: 15, label: '喜欢比谁跑得快', stat: 5 });
    expect(characteristicName(29)).toBe('有一点点固执');
    expect(filterCharacteristicIds({ characteristics: ['有一点点爱慕虚荣', '喜欢跑步'] })).toEqual([26, 15]);
    expect(filterCharacteristicIds({ characteristicIds: [26], characteristics: ['有一点点固执'] })).toEqual([26]);
  });

  it('在组摘要呈现非闪、隐藏特性、无性别与个性名称', () => {
    const filter = { shiny: 'none', ability: 2, gender: 'genderless', characteristicIds: [26] } as const;
    const group = { ...filter, characteristicIds: [...filter.characteristicIds] };
    expect(activeFields(group)).toEqual(['shiny', 'characteristics', 'ability', 'gender']);
    expect(groupText(group)).toBe('非闪 · 个性 有一点点爱慕虚荣 · 特性 隐藏特性 · 性别 无性别');
  });
});
