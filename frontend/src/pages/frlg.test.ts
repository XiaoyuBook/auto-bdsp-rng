import { describe, expect, it } from 'vitest';
import type { FrlgPackageInfo, FrlgPlan, FrlgPlanRequest, FrlgRunOptions, FrlgSettings } from '../contract/types';
import { applicableOptions, localRunSupport, restoredRequest, runBlocker, serialSaver, startOptions, withDirectMode, withGame } from './Frlg';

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

describe('火红叶绿表单与启动（FR-41）', () => {
  const dunsparce = { ...request, location: 'Dark Cave', pokemon: 'Dunsparce', dunsparceThreeSegment: true };

  it('打开指定 Seed 时清掉隐藏的三节形态筛选，帧数从显示的 0 开始而不是 null；关闭时保留已填的值', () => {
    const on = withDirectMode(dunsparce, true);
    expect(on).toMatchObject({ directMode: true, dunsparceThreeSegment: false, directAdvances: 0 });
    expect(withDirectMode({ ...dunsparce, directAdvances: 4321 }, true).directAdvances).toBe(4321);
    const off = withDirectMode({ ...on, directSeed: 'ABCD', directAdvances: 5000 }, false);
    expect(off).toMatchObject({ directMode: false, directSeed: 'ABCD', directAdvances: 5000 });
  });

  it('读回已保存的请求：直连模式下不留隐藏字段，非野生土龙弟弟不带三节形态，旧筛选项回到不限', () => {
    const filters = ['Any', 'Star', 'Square', 'Star/Square'];
    expect(restoredRequest({ ...dunsparce, directMode: true, directAdvances: null }, filters))
      .toMatchObject({ directMode: true, dunsparceThreeSegment: false, directAdvances: 0 });
    expect(restoredRequest({ ...dunsparce, method: 'Static 1' }, filters).dunsparceThreeSegment).toBe(false);
    expect(restoredRequest(dunsparce, filters).dunsparceThreeSegment).toBe(true);
    expect(restoredRequest({ shiny: 'None' }, filters).shiny).toBe('Any');
  });

  it('性质：任何开关序列之后，直连模式下三节形态为假且帧数不是 null', () => {
    let seed = 7;
    const next = () => { seed = (seed * 1103515245 + 12345) % 2 ** 31; return seed; };
    for (let run = 0; run < 200; run += 1) {
      let current: FrlgPlanRequest = { ...dunsparce, directAdvances: next() % 2 ? null : next() % 10000 };
      for (let step = 0; step < 8; step += 1) {
        current = next() % 3 === 0 ? { ...current, dunsparceThreeSegment: !current.directMode } : withDirectMode(current, next() % 2 === 0);
        if (current.directMode) {
          expect(current.dunsparceThreeSegment).toBe(false);
          expect(current.directAdvances).not.toBeNull();
        }
      }
    }
  });

  const plan = { planId: 1, runSupport: { canRun: true, reason: null, captureOptions: true, itemRngMode: true }, route_support: { level: 'full', summary: '', can_start: true } } as unknown as FrlgPlan;
  const pkg: FrlgPackageInfo = { dir: 'pkg', formal: true, timeline: true, libraries: 33, labels: 10, problem: null };
  const ready = { plan, pkg, entry: 'formal' as const, devicesReady: true, running: false };

  it('资格检查还没返回当前组合时不能启动；返回通过后才放行，旧组合的结论不算数', () => {
    expect(runBlocker({ ...ready, eligibilityKey: 'k2', eligibility: null })).toBe('正在检查脚本包能否运行此方案…');
    expect(runBlocker({ ...ready, eligibilityKey: 'k2', eligibility: { key: 'k1', reason: null } })).toBe('正在检查脚本包能否运行此方案…');
    expect(runBlocker({ ...ready, eligibilityKey: 'k2', eligibility: { key: 'k2', reason: null } })).toBe('');
    expect(runBlocker({ ...ready, eligibilityKey: 'k2', eligibility: { key: 'k2', reason: '目标帧低于 100' } })).toBe('所选脚本包不能运行此方案：目标帧低于 100');
    expect(runBlocker({ ...ready, plan: null, eligibilityKey: '', eligibility: null })).toBe('先搜索方案');
  });

  it('启动提交适用的选项，保存的是玩家完整的选择', () => {
    const starter = localRunSupport({ ...request, method: 'Static 1', category: 'Starter', location: '', pokemon: 'Charmander' }, catalog);
    const { run, saved } = startOptions(stale, starter);
    expect(run).toEqual(applicableOptions(stale, starter));
    expect(saved).toEqual(stale);
  });

  it('性质：保存按调用顺序逐个发出，前一次没返回不发下一次，失败不打断后面的保存', async () => {
    for (let trial = 0; trial < 20; trial += 1) {
      const sent: number[] = [];
      const settle: Array<(ok: boolean) => void> = [];
      let inFlight = 0;
      const errors: unknown[] = [];
      const save = serialSaver((patch: FrlgSettings) => {
        inFlight += 1;
        expect(inFlight).toBe(1);
        sent.push(Number(patch.packageDir));
        return new Promise((resolve, reject) => settle.push((ok) => { inFlight -= 1; if (ok) resolve(null); else reject(new Error('x')); }));
      }, (error) => errors.push(error));
      const count = 2 + (trial % 5);
      const done = Array.from({ length: count }, (_, i) => save({ packageDir: String(i) }));
      for (let i = 0; i < count; i += 1) {
        await Promise.resolve(); await Promise.resolve();
        expect(sent).toEqual(Array.from({ length: i + 1 }, (_, j) => j));
        settle[i]((trial + i) % 3 !== 0);
        await done[i];
      }
      expect(errors.length).toBe(Array.from({ length: count }, (_, i) => (trial + i) % 3 === 0).filter(Boolean).length);
    }
  });
});
