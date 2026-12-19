import { describe, expect, it } from 'vitest';
import type { FrlgPlan, FrlgPlanRequest } from '../contract/types';
import { runRequest } from './Frlg';

const request: FrlgPlanRequest = {
  game: 'fr_nx', tid: 1, sid: 2, method: 'All Wild Methods', category: 'Grass', location: 'Cerulean Cave 1F', pokemon: 'Golbat',
  maxAdvances: 100000, minAdvances: 3000, ivMin: [0, 0, 0, 0, 0, 0], ivMax: [31, 31, 31, 31, 31, 31],
  shiny: 'Star/Square', nature: 'Any', gender: 'Any', ability: 'Any', hiddenType: 'Any', seedMode: null,
};

describe('火红叶绿运行请求', () => {
  it('沿用方案选中的 Seed、帧数和模式，后端直接生成工程', () => {
    const plan = { initial_seed: { seed: '7422', advances: 25296 }, seedMode: 3 } as FrlgPlan;
    expect(runRequest(request, plan)).toEqual({
      ...request, directMode: true, directSeed: '7422', directAdvances: 25296, seedMode: 3,
    });
  });
});
