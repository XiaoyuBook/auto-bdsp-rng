import { describe, expect, it } from 'vitest';
import type { FrlgPlanRequest, FrlgRunOptions } from '../contract/types';
import { applicableOptions, localRunSupport, withGame } from './Frlg';

const request: FrlgPlanRequest = {
  game: 'fr_nx', tid: 1, sid: 2, method: 'All Wild Methods', category: 'Grass', location: 'Cerulean Cave 1F', pokemon: 'Golbat',
  maxAdvances: 100000, minAdvances: 3000, ivMin: [0, 0, 0, 0, 0, 0], ivMax: [31, 31, 31, 31, 31, 31],
  shiny: 'Star/Square', nature: 'Any', gender: 'Any', ability: 'Any', hiddenType: 'Any', seedMode: null,
};
const species = ['', 'Bulbasaur', 'Ivysaur', 'Venusaur', 'Charmander'];
species[42] = 'Golbat';
species[150] = 'Mewtwo';
const catalog = { species, captureSpecies: [97, 101, 143, 150, 175, 243, 244, 245, 249, 250, 386] };
const stale: FrlgRunOptions = { paralysis: true, falseSwipe: true, itemRngMode: true, partyEmptySlots: 3, frameParityScheme: 0 };

describe('火红叶绿运行选项', () => {
  it('野生 → 定点 → 野生：隐藏的选项只在提交时清掉，切回后仍保留玩家的选择', () => {
    const wild = localRunSupport(request, catalog);
    expect(wild).toEqual({ canRun: true, reason: null, captureOptions: true, itemRngMode: true });
    expect(applicableOptions(stale, wild)).toEqual(stale);

    const starter = { ...request, method: 'Static 1', category: 'Starter', location: '', pokemon: 'Charmander' };
    const fixed = localRunSupport(starter, catalog);
    expect(fixed).toEqual({ canRun: true, reason: null, captureOptions: false, itemRngMode: false });
    expect(applicableOptions(stale, fixed)).toEqual({ paralysis: false, falseSwipe: false, itemRngMode: false, partyEmptySlots: 1, frameParityScheme: 0 });

    // 需要捕捉准备的定点目标保留麻痹与点到为止，道具乱数仍只限野生。
    const mewtwo = localRunSupport({ ...starter, category: 'Legend', pokemon: 'Mewtwo' }, catalog);
    expect(applicableOptions(stale, mewtwo)).toMatchObject({ paralysis: true, falseSwipe: true, itemRngMode: false, partyEmptySlots: 1 });

    expect(applicableOptions(stale, localRunSupport(request, catalog))).toEqual(stale);
  });

  it('神秘礼物开启时帧奇偶固定为菜单方案', () => {
    expect(applicableOptions({ frameParityScheme: 0, mysteryGiftEnabled: true }, localRunSupport(request, catalog)).frameParityScheme).toBe(1);
  });

  it('英文 → 日文 → 英文：日版只开放搜索，并清掉隐藏的非零 Seed 模式', () => {
    const english = { ...request, seedMode: 5 };
    const jp = withGame(english, 'fr_jpn_nx');
    expect(jp.seedMode).toBeNull();
    expect(withGame({ ...request, seedMode: 0 }, 'lg_jpn_nx2').seedMode).toBe(0);
    const support = localRunSupport(jp, catalog);
    expect(support.canRun).toBe(false);
    expect(support.reason).toContain('日版目前只支持搜索');
    const back = withGame(jp, 'fr_nx');
    expect(back.seedMode).toBeNull();
    expect(localRunSupport(back, catalog).canRun).toBe(true);
  });
});
