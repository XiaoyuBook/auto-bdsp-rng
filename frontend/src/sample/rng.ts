/**
 * 开发样例用的确定性伪 RNG。
 * 只为前端提供可复现的样例结果，数值不代表 PokeFinder / Project_Xs 的真实输出，
 * 真实计算由后端负责。
 */
import { NATURES, calcStats, characteristicOf, speciesById } from '../data/game';
import type { StaticRow, TargetFilter, TidRow } from '../contract/types';
import { normSeed } from '../lib/format';
import { characteristicOptions, filterCharacteristicIds } from '../lib/target';

const characteristicIds = new Map(characteristicOptions().map(({ label, id }) => [label, id]));

export class Xorshift128 {
  s = new Uint32Array(4);
  constructor(seed0: string, seed1: string) {
    const a = normSeed(seed0);
    const b = normSeed(seed1);
    this.s[0] = parseInt(a.slice(0, 8), 16) >>> 0;
    this.s[1] = parseInt(a.slice(8), 16) >>> 0;
    this.s[2] = parseInt(b.slice(0, 8), 16) >>> 0;
    this.s[3] = parseInt(b.slice(8), 16) >>> 0;
    if (!this.s[0] && !this.s[1] && !this.s[2] && !this.s[3]) this.s[3] = 1;
  }
  next() {
    const s = this.s;
    let t = s[0];
    const u = s[3];
    t ^= t << 11;
    t ^= t >>> 8;
    t ^= u ^ (u >>> 19);
    s[0] = s[1];
    s[1] = s[2];
    s[2] = s[3];
    s[3] = t >>> 0;
    return s[3];
  }
  advance(n: number) {
    for (let i = 0; i < n; i++) this.next();
  }
}

function sub32(seed: number) {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return (t ^ (t >>> 14)) >>> 0;
  };
}

const hex8 = (n: number) => (n >>> 0).toString(16).toUpperCase().padStart(8, '0');

export interface StaticCtx {
  species: number;
  lead: 'none' | 'synchronize' | 'cuteCharm';
  syncNature?: string;
}

export function makeRow(sub: number, adv: number, ctx: StaticCtx): StaticRow {
  const sp = speciesById.get(ctx.species);
  const r = sub32(sub);
  const ec = r();
  const sidtid = r();
  const pid = r();
  const x = (pid >>> 16) ^ (pid & 0xffff) ^ (sidtid >>> 16) ^ (sidtid & 0xffff);
  const shiny = x < 16 ? (x === 0 ? 'square' : 'star') : 'none';
  const ivs = [-1, -1, -1, -1, -1, -1];
  const fl = sp?.flawless ?? 0;
  for (let i = 0; i < fl; ) {
    const k = r() % 6;
    if (ivs[k] === -1) {
      ivs[k] = 31;
      i++;
    }
  }
  for (let k = 0; k < 6; k++) if (ivs[k] === -1) ivs[k] = r() & 31;
  const ability = (r() & 1) as 0 | 1;
  const gr = sp?.genderRatio ?? 255;
  let gender: StaticRow['gender'] = 'genderless';
  if (gr === 254) gender = 'female';
  else if (gr === 0) gender = 'male';
  else if (gr !== 255) gender = (r() % 253) + 1 < gr ? 'female' : 'male';
  let nature: string;
  if (ctx.lead === 'synchronize' && ctx.syncNature) nature = ctx.syncNature;
  else nature = NATURES[r() % 25];
  const height = (r() % 0x81) + (r() % 0x80);
  const weight = (r() % 0x81) + (r() % 0x80);
  const characteristic = characteristicOf(ivs, ec);
  return {
    adv,
    species: ctx.species,
    shiny,
    nature,
    characteristic,
    characteristicId: characteristicIds.get(characteristic),
    ivs,
    ability,
    gender,
    ec: hex8(ec),
    pid: hex8(pid),
    height,
    weight,
  };
}

export function matchFilter(row: StaticRow, f: TargetFilter) {
  if (f.shiny && f.shiny !== 'any') {
    if (f.shiny === 'either' && row.shiny === 'none') return false;
    if (f.shiny === 'none' && row.shiny !== 'none') return false;
    if (f.shiny === 'star' && row.shiny !== 'star') return false;
    if (f.shiny === 'square' && row.shiny !== 'square') return false;
  }
  if (f.natures && f.natures.length && !f.natures.includes(row.nature)) return false;
  const ids = filterCharacteristicIds(f);
  if (ids.length && (row.characteristicId === undefined || !ids.includes(row.characteristicId))) return false;
  if (!ids.length && f.characteristics?.length && !f.characteristics.includes(row.characteristic ?? '')) return false;
  if (f.ivMin) for (let i = 0; i < 6; i++) if (row.ivs[i] < f.ivMin[i]) return false;
  if (f.ivMax) for (let i = 0; i < 6; i++) if (row.ivs[i] > f.ivMax[i]) return false;
  if (f.statMin?.some((v) => v != null) || f.statMax?.some((v) => v != null)) {
    const sp = speciesById.get(row.species);
    const st = calcStats(row.species, sp?.level ?? 50, row.ivs, row.nature);
    if (!st) return false;
    for (let i = 0; i < 6; i++) {
      const lo = f.statMin?.[i];
      const hi = f.statMax?.[i];
      if (lo != null && st[i] < lo) return false;
      if (hi != null && st[i] > hi) return false;
    }
  }
  if (f.height && (row.height < f.height[0] || row.height > f.height[1])) return false;
  if (f.weight && (row.weight < f.weight[0] || row.weight > f.weight[1])) return false;
  if (f.ability !== undefined && f.ability !== 'any' && row.ability !== f.ability) return false;
  if (f.gender && f.gender !== 'any' && row.gender !== f.gender) return false;
  return true;
}

/** 条件组：组内 AND，组间 OR。返回满足的组序号；空数组表示不命中 */
export function matchGroups(row: StaticRow, groups: TargetFilter[]) {
  const hit: number[] = [];
  groups.forEach((g, i) => matchFilter(row, g) && hit.push(i));
  return hit;
}

/** 紧凑存储：只保留命中帧的 offset 与子种子，行内容按需重建 */
export class CompactResults {
  adv = new Float64Array(1024);
  sub = new Uint32Array(1024);
  n = 0;
  push(adv: number, sub: number) {
    if (this.n === this.adv.length) {
      const a = new Float64Array(this.n * 2);
      a.set(this.adv);
      this.adv = a;
      const b = new Uint32Array(this.n * 2);
      b.set(this.sub);
      this.sub = b;
    }
    this.adv[this.n] = adv;
    this.sub[this.n] = sub;
    this.n++;
  }
}

/** TID 样例：Display TID = (SID<<16 | TID) % 1 000 000 */
export function tidRowFrom(v: number, adv: number, elapsedMs: number): TidRow {
  const tid = v & 0xffff;
  const sid = v >>> 16;
  const g = (((sid << 16) >>> 0) | tid) >>> 0;
  return { adv, tid, sid, tsv: (tid ^ sid) >>> 4, display: g % 1000000, elapsedMs };
}

/** 小卡比兽眨眼间隔样例：3~12 秒 */
export function munchlaxIntervalMs(adv: number) {
  const r = sub32(adv * 2654435761)();
  return 3000 + (r % 9000);
}
