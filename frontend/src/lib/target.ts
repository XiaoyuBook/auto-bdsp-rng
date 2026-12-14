/**
 * 自动定点目标：单一物种 + 多组条件。
 * 规则（前端展示与样例后端判定共用同一份描述）：
 *   组内所有已填写字段同时满足（AND），任一组满足即可（OR）。
 */
import type { HuntTarget, TargetFilter } from '../contract/types';
import { spName, STATS_SHORT } from '../data/game';
import { DESKTOP_CHARACTERISTICS } from '../desktop/characteristics';

export const IV_RANGE = { min: 0, max: 31 } as const;
export const STAT_RANGE = { min: 1, max: 999 } as const;
export const SIZE_RANGE = { min: 0, max: 255 } as const;

export const RULE_TEXT = '同组条件全部满足，任一组满足即可';

export const SHINY_TEXT: Record<NonNullable<TargetFilter['shiny']>, string> = {
  any: '异色不限',
  either: '星闪或方闪',
  star: '星闪',
  square: '方闪',
  none: '非闪',
};

export const ABILITY_TEXT = { any: '不限', 0: '特性 1', 1: '特性 2', 2: '隐藏特性' } as const;
export const GENDER_TEXT = { any: '不限', male: '雄性', female: '雌性', genderless: '无性别' } as const;

// The stat display puts Speed last. PokeFinder assigns its five IDs before SpA/SpD.
const RAW_CHARACTERISTIC_START = [0, 5, 10, 20, 25, 15];
export function characteristicOptions(rows = DESKTOP_CHARACTERISTICS) {
  return rows.flatMap((row, stat) => row.map((label, position) => ({ id: RAW_CHARACTERISTIC_START[stat] + position, label, stat })));
}
const namesById = new Map(characteristicOptions().map(({ id, label }) => [id, label]));
const idsByName = new Map(characteristicOptions().map(({ id, label }) => [label, id]));
const characteristicAliases = new Map([
  ['喜欢跑步', 15], ['冒失', 17], ['有点轻浮', 18], ['非常讲究', 24],
  ['意志坚强', 25], ['讨厌输', 27], ['有一点点爱逞强', 28], ['很爱面子', 29],
]);

export function characteristicName(id: number) {
  return namesById.get(id);
}

export function filterCharacteristicIds(filter: TargetFilter) {
  if (filter.characteristicIds?.length) return filter.characteristicIds;
  return (filter.characteristics ?? []).flatMap((name) => {
    // SPEC-21：旧译名与标准名称都按去除首尾空白的文本匹配，保留草稿原文。
    const text = name.trim();
    const id = idsByName.get(text) ?? characteristicAliases.get(text);
    return id === undefined ? [] : [id];
  });
}

export const isShinyFilter = (shiny: TargetFilter['shiny']) => shiny === 'star' || shiny === 'square' || shiny === 'either';

export function emptyGroup(): TargetFilter {
  return { shiny: 'either' };
}

/** SPEC-09: 身高/体重覆盖 0–255 全范围时视为不限，返回 undefined，避免与后端体型双表筛选口径不一致。 */
export function normalizeSizeRange(lo: number | null | undefined, hi: number | null | undefined): [number, number] | undefined {
  const a = lo ?? SIZE_RANGE.min;
  const b = hi ?? SIZE_RANGE.max;
  return a <= SIZE_RANGE.min && b >= SIZE_RANGE.max ? undefined : [a, b];
}

/** SPEC-09: 规范化目标条件组，清除覆盖 0–255 全范围的身高/体重字段，不修改传入对象。 */
export function normalizeTargetFilter(filter: TargetFilter): TargetFilter {
  const next: TargetFilter = { ...filter };
  const height = filter.height ? normalizeSizeRange(filter.height[0], filter.height[1]) : undefined;
  if (height) next.height = height;
  else delete next.height;
  const weight = filter.weight ? normalizeSizeRange(filter.weight[0], filter.weight[1]) : undefined;
  if (weight) next.weight = weight;
  else delete next.weight;
  return next;
}

/** 统计组内实际生效的条件数（异色不限、全范围等视为未填写） */
export function activeFields(f: TargetFilter) {
  const n: string[] = [];
  if (f.shiny && f.shiny !== 'any') n.push('shiny');
  if (f.natures?.length) n.push('natures');
  if (f.characteristicIds?.length || f.characteristics?.length) n.push('characteristics');
  if (f.ability !== undefined && f.ability !== 'any') n.push('ability');
  if (f.gender && f.gender !== 'any') n.push('gender');
  if (ivActive(f)) n.push('iv');
  if (statActive(f)) n.push('stat');
  if (f.height && (f.height[0] > SIZE_RANGE.min || f.height[1] < SIZE_RANGE.max)) n.push('height');
  if (f.weight && (f.weight[0] > SIZE_RANGE.min || f.weight[1] < SIZE_RANGE.max)) n.push('weight');
  return n;
}

export function ivActive(f: TargetFilter) {
  return !!(f.ivMin?.some((v) => v > IV_RANGE.min) || f.ivMax?.some((v) => v < IV_RANGE.max));
}
export function statActive(f: TargetFilter) {
  return !!(f.statMin?.some((v) => v != null) || f.statMax?.some((v) => v != null));
}

function rangeText(lo: number | null | undefined, hi: number | null | undefined, min: number, max: number) {
  const a = lo ?? min;
  const b = hi ?? max;
  if (a <= min && b >= max) return null;
  if (a === b) return `${a}`;
  if (a <= min) return `≤${b}`;
  if (b >= max) return `≥${a}`;
  return `${a}–${b}`;
}

/** 条件组的分项文字，用于卡片与启动提示 */
export function groupParts(f: TargetFilter): Array<{ k: string; label: string; text: string }> {
  const out: Array<{ k: string; label: string; text: string }> = [];
  out.push({ k: 'shiny', label: '异色', text: SHINY_TEXT[f.shiny ?? 'any'] });
  if (f.natures?.length) out.push({ k: 'natures', label: '性格', text: f.natures.join(' / ') });
  const labels = f.characteristicIds?.length ? f.characteristicIds.map((id) => characteristicName(id) ?? `#${id}`) : f.characteristics;
  if (labels?.length) out.push({ k: 'characteristics', label: '个性', text: labels.join(' / ') });
  if (f.ability !== undefined && f.ability !== 'any') out.push({ k: 'ability', label: '特性', text: ABILITY_TEXT[f.ability] });
  if (f.gender && f.gender !== 'any') out.push({ k: 'gender', label: '性别', text: GENDER_TEXT[f.gender] });
  if (ivActive(f)) {
    const t = STATS_SHORT.map((s, i) => {
      const r = rangeText(f.ivMin?.[i], f.ivMax?.[i], IV_RANGE.min, IV_RANGE.max);
      return r ? `${s} ${r}` : null;
    }).filter(Boolean);
    out.push({ k: 'iv', label: '个体值 IV', text: t.join('，') });
  }
  if (statActive(f)) {
    const t = STATS_SHORT.map((s, i) => {
      const r = rangeText(f.statMin?.[i], f.statMax?.[i], STAT_RANGE.min, STAT_RANGE.max);
      return r ? `${s} ${r}` : null;
    }).filter(Boolean);
    out.push({ k: 'stat', label: '能力值', text: t.join('，') });
  }
  const h = f.height && rangeText(f.height[0], f.height[1], SIZE_RANGE.min, SIZE_RANGE.max);
  if (h) out.push({ k: 'height', label: '身高', text: h });
  const w = f.weight && rangeText(f.weight[0], f.weight[1], SIZE_RANGE.min, SIZE_RANGE.max);
  if (w) out.push({ k: 'weight', label: '体重', text: w });
  return out;
}

/** 一行文字：星闪 · 胆小 · IV 速 31 */
export function groupText(f: TargetFilter) {
  const parts = groupParts(f);
  const shown = parts.filter((p, i) => i === 0 || p.k !== 'shiny');
  return shown.map((p) => (p.k === 'shiny' || p.k === 'natures' ? p.text : `${p.label} ${p.text}`)).join(' · ');
}

/** 「阿尔宙斯 · 2 组条件」 */
export function targetSummary(t: HuntTarget | null | undefined) {
  if (!t) return '未选择目标';
  return `${spName(t.species)} · ${t.groups.length} 组条件`;
}

/** 多行描述：第 1 组：星闪 · 胆小；第 2 组：方闪 · 内敛 */
export function targetDetail(t: HuntTarget) {
  return t.groups.map((g, i) => `第 ${i + 1} 组：${groupText(g)}`).join('；');
}

/** 兼容旧版 targets: [{ species, filter }]，取第一个物种，各自的 filter 作为条件组 */
export function migrateTarget(cfg: any): HuntTarget {
  if (cfg?.target?.species) return { species: cfg.target.species, groups: cfg.target.groups?.length ? cfg.target.groups : [emptyGroup()] };
  const list: Array<{ species: number; filter: TargetFilter }> = cfg?.targets ?? [];
  if (!list.length) return { species: 493, groups: [emptyGroup()] };
  const sp = list[0].species;
  return { species: sp, groups: list.filter((x) => x.species === sp).map((x) => x.filter) };
}
