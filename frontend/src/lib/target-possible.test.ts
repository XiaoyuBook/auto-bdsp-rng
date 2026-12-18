import { expect, it } from 'vitest';
import type { TargetFilter } from '../contract/types';
import { SPECIES } from '../data/game';
import rust from '../../../crates/bdsp_rng/src/species_data.rs?raw';
import filterNames from '../../../crates/filter_names.rs?raw';
import { FILTER_KEYS, activeFields, clearFilterField, emptyGroup, fixedReason, groupConflicts, possibleValues, seedFilterField } from './target';

// 条件编辑只列出定点模板能生成的取值。取值来源以 Rust 生成器为准：
// species_data.rs 的模板字段，以及 generator.rs / iv_calc.rs 的抽取规则（下面按原样移植）。
const encounters = [...rust.matchAll(/Encounter\s*\{([^}]*)\}/g)].map(([, body]) => {
  const field = (name: string) => new RegExp(`\\b${name}:\\s*([^,\\n]+),`).exec(body)?.[1].trim();
  return {
    key: field('key'), species: Number(field('species')), level: Number(field('level')), ability: Number(field('ability')),
    shiny: Number(field('shiny')), ivCount: Number(field('iv_count')), fateful: field('fateful') === 'true', roamer: field('roamer') === 'true',
    version: field('version'),
  };
});

/** 固定种子的线性同余数列，失败时按 seed 重放。取高位，低位周期太短。 */
function rng(seed: number) {
  let x = seed >>> 0;
  return (n: number) => Math.floor(((x = (Math.imul(x, 1664525) + 1013904223) >>> 0) / 2 ** 32) * n);
}

// iv_calc.rs::characteristic：从 EC % 6 起按 HP、攻、防、速、特攻、特防找第一个最高项。
const CHARACTERISTIC_ORDER = [0, 1, 2, 5, 3, 4];
function characteristic(ec: number, ivs: number[]) {
  const maximum = Math.max(...ivs);
  for (let offset = 0; offset < 6; offset++) {
    const i = (ec % 6 + offset) % 6;
    if (ivs[CHARACTERISTIC_ORDER[i]] === maximum) return i * 5 + maximum % 5;
  }
  throw new Error('unreachable');
}

it('前端物种表的等级、保底 V、固定特性、闪光规则和版本独占与 Rust 定点模板一致', () => {
  expect(encounters).toHaveLength(SPECIES.length);
  for (const sp of SPECIES) {
    const e = encounters.find((item) => item.species === sp.id);
    expect(e, `#${sp.id}`).toBeDefined();
    expect({ id: sp.id, level: sp.level, flawless: sp.flawless, ability: sp.ability ?? 255, shinyRule: sp.shinyRule, only: sp.only })
      .toEqual({ id: sp.id, level: e!.level, flawless: e!.ivCount, ability: e!.ability,
        shinyRule: e!.shiny === 1 ? 'locked' : e!.fateful ? 'fateful' : undefined,
        only: e!.version === 'GameVersion::Bd' ? 'BD' : e!.version === 'GameVersion::Sp' ? 'SP' : undefined });
  }
});

it.each([7, 20261218, 99])('按 Rust 公式抽取的个性都在可选列表里，可选列表也都能抽到（种子 %i）', (seed) => {
  const next = rng(seed);
  for (const sp of SPECIES) {
    const allowed = possibleValues(sp.id).characteristicIds;
    const seen = new Set<number>();
    const outside: string[] = [];
    for (let n = 0; n < 3000; n++) {
      // generator.rs::ivs：先随机挑出保底槽位设为 31，其余 0–31 随机。
      const ivs = Array.from({ length: 6 }, () => next(32));
      const slots = new Set<number>();
      while (slots.size < sp.flawless) slots.add(next(6));
      for (const slot of slots) ivs[slot] = 31;
      const id = characteristic(next(2 ** 31), ivs);
      if (!allowed.includes(id)) outside.push(`ivs=${ivs} id=${id}`);
      seen.add(id);
    }
    expect(outside, `#${sp.id}`).toEqual([]);
    expect([...seen].sort((a, b) => a - b), `#${sp.id}`).toEqual([...allowed].sort((a, b) => a - b));
  }
});

it('异色、特性、性别冲突与 Rust 的最终闪光、特性槽和性别规则一致', () => {
  const codes = ['none', 'star', 'square'] as const;
  const filterCodes = { any: codes, none: ['none'], star: ['star'], square: ['square'], either: ['star', 'square'] } as const;
  for (const sp of SPECIES) {
    const e = encounters.find((item) => item.species === sp.id)!;
    // generator.rs：锁闪一律非闪，命运相遇出闪一律方闪（漫游不受这两条影响，本表漫游都不带）。
    const finals = new Set(codes.map((raw) => (e.shiny === 1 ? 'none' : e.fateful && raw !== 'none' ? 'square' : raw)));
    for (const shiny of Object.keys(filterCodes) as Array<keyof typeof filterCodes>) {
      const reachable = filterCodes[shiny].some((code) => finals.has(code));
      expect(groupConflicts(sp.id, { shiny }).includes('shiny'), `#${sp.id} ${shiny}`).toBe(!reachable);
    }
    // 特性槽：0/1 固定，2 为隐藏，255 在两个普通槽里抽；漫游也只抽两个普通槽。
    const slots = e.roamer || e.ability === 255 ? [0, 1] : [e.ability];
    for (const ability of [0, 1, 2] as const) {
      expect(groupConflicts(sp.id, { ability }).includes('ability'), `#${sp.id} 特性 ${ability}`).toBe(!slots.includes(ability));
    }
    const genders = sp.genderRatio === 255 ? ['genderless'] : sp.genderRatio === 254 ? ['female'] : sp.genderRatio === 0 ? ['male'] : ['male', 'female'];
    for (const gender of ['male', 'female', 'genderless'] as const) {
      expect(groupConflicts(sp.id, { gender }).includes('gender'), `#${sp.id} ${gender}`).toBe(!genders.includes(gender));
    }
  }
});

it('保底 V 数决定最多几项个体值可以低于 31', () => {
  for (const sp of SPECIES) {
    for (let capped = 0; capped <= 6; capped++) {
      const ivMax = Array.from({ length: 6 }, (_, i) => (i < capped ? 30 : 31));
      expect(groupConflicts(sp.id, { ivMax }).includes('iv'), `#${sp.id} ${capped} 项`).toBe(capped > 6 - sp.flawless);
    }
  }
});

it('每只精灵的默认条件组都能命中，锁闪的精灵默认不筛异色', () => {
  for (const sp of SPECIES) {
    expect(groupConflicts(sp.id, emptyGroup(sp.id)), `#${sp.id}`).toEqual([]);
  }
  expect(emptyGroup(151)).toEqual({});
  expect(emptyGroup(493)).toEqual({ shiny: 'either' });
});

// 随机条件组上逐项开关：打开后不引入冲突，关闭后该项回到不限，其余字段不变。
it.each([3, 41, 20261218])('条件项开关只影响自己那一项（种子 %i）', (seed) => {
  const next = rng(seed);
  const pick = <T,>(list: readonly T[]) => list[next(list.length)];
  for (let n = 0; n < 400; n++) {
    const sp = pick(SPECIES);
    const f: TargetFilter = {};
    if (next(2)) f.shiny = pick(['any', 'none', 'star', 'square', 'either'] as const);
    if (next(2)) f.ability = pick(['any', 0, 1, 2] as const);
    if (next(2)) f.gender = pick(['any', 'male', 'female', 'genderless'] as const);
    if (next(2)) f.natures = ['胆小'];
    if (next(2)) f.characteristicIds = [next(30)];
    if (next(2)) f.ivMax = [31, 31, 31, 31, 31, next(32)];
    if (next(2)) f.height = [next(100), 200];
    const { k } = pick(FILTER_KEYS);
    const before = groupConflicts(sp.id, f);
    const cleared = clearFilterField(f, k);
    expect(activeFields(cleared), `#${sp.id} ${k}`).not.toContain(k);
    expect(groupConflicts(sp.id, cleared)).toEqual(before.filter((item) => item !== k));
    const seeded = seedFilterField(cleared, k, sp.id);
    if (!fixedReason(sp.id, k)) expect(groupConflicts(sp.id, seeded), `#${sp.id} ${k}`).not.toContain(k);
    for (const other of FILTER_KEYS.filter((item) => item.k !== k)) {
      expect(activeFields(seeded).includes(other.k)).toBe(activeFields(f).includes(other.k));
    }
  }
});

it('前端物种表的性别比例与 Rust 物种资料 personal_bdsp.bin 一致', async () => {
  // 资料按 0x44 字节一条，性别比例在 0x12（species.rs::personal）。模块名拼接后按任意类型导入，测试不依赖 Node 类型声明。
  const fs = await import(['node', 'fs'].join(':'));
  const data: Uint8Array = fs.readFileSync(new URL('../../../crates/bdsp_rng/src/personal_bdsp.bin', import.meta.url));
  for (const sp of SPECIES) expect(sp.genderRatio, `#${sp.id}`).toBe(data[sp.id * 0x44 + 0x12]);
});

// filter_names.rs：桌面端只认这里的性格、个性名称和个性旧译名，认不出的读档和保存都会拒绝。
const rustNames = (name: string) => [...new RegExp(`pub const ${name}[^=]*=\\s*\\[([^\\]]*)\\]`).exec(filterNames)![1].matchAll(/"([^"]+)"/g)].map(([, v]) => v);
const RUST_NATURES = rustNames('NATURES');
const RUST_CHARACTERISTIC_IDS = new Map<string, number>([
  ...rustNames('CHARACTERISTICS').map((name, id) => [name, id] as const),
  ...[...filterNames.matchAll(/"([^"]+)" => (\d+),/g)].map(([, name, id]) => [name, Number(id)] as const),
]);

// 原反例：个性或性格写成认不出的名称时，条件组按不限显示，没有任何提示。
it.each([5, 20261218, 77])('认不出的性格或个性名称标为不会命中，桌面端认得的名称按同一编号判定（种子 %i）', (seed) => {
  expect(RUST_NATURES).toHaveLength(25);
  expect(RUST_CHARACTERISTIC_IDS.size).toBe(38);
  expect(groupConflicts(493, { characteristics: ['不存在的个性'] })).toEqual(['characteristics']);
  expect(groupConflicts(493, { natures: ['不存在的性格'] })).toEqual(['natures']);
  const next = rng(seed);
  const pick = <T,>(list: readonly T[]) => list[next(list.length)];
  const chars = [...RUST_CHARACTERISTIC_IDS.keys()];
  for (let n = 0; n < 600; n++) {
    const sp = pick(SPECIES);
    const can = possibleValues(sp.id);
    const strange = () => pick(['', '未知', '胆小 ', '喜欢跑步!']) + next(100);
    const natureBad = next(3) === 0;
    const charBad = next(3) === 0;
    const natures = [...Array.from({ length: next(3) }, () => pick(RUST_NATURES) + pick(['', ' '])), ...(natureBad ? [strange()] : [])];
    const characteristics = [...Array.from({ length: next(3) }, () => pick(['', ' ']) + pick(chars)), ...(charBad ? [strange()] : [])];
    const f: TargetFilter = { natures, characteristics };
    const known = characteristics.flatMap((name) => RUST_CHARACTERISTIC_IDS.get(name.trim()) ?? []);
    const conflicts = groupConflicts(sp.id, f);
    const label = `#${sp.id} ${natures.join('/')} | ${characteristics.join('/')}`;
    expect(conflicts.includes('natures'), label).toBe(natureBad);
    expect(conflicts.includes('characteristics'), label).toBe(charBad || (known.length > 0 && !known.some((id) => can.characteristicIds.includes(id))));
    // 有个性编号时桌面端以编号为准，残留的旧文字不再参与判定。
    const withIds = { ...f, characteristicIds: [pick(can.characteristicIds)] };
    expect(groupConflicts(sp.id, withIds).includes('characteristics'), label).toBe(false);
  }
});
