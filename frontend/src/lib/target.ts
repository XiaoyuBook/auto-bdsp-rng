/**
 * 自动定点目标：单一物种 + 多组条件。
 * 规则（前端展示与样例后端判定共用同一份描述）：
 *   组内所有已填写字段同时满足（AND），任一组满足即可（OR）。
 */
import type { HuntTarget, TargetFilter } from '../contract/types';
import { spName, STATS_SHORT } from '../data/game';

export const IV_RANGE = { min: 0, max: 31 } as const;
export const STAT_RANGE = { min: 1, max: 999 } as const;
export const SIZE_RANGE = { min: 0, max: 255 } as const;

export const RULE_TEXT = '同组条件全部满足，任一组满足即可';

export const SHINY_TEXT: Record<NonNullable<TargetFilter['shiny']>, string> = {
  any: '异色不限',
  either: '星闪或方闪',
  star: '星闪',
  square: '方闪',
};

export function emptyGroup(): TargetFilter {
  return { shiny: 'either' };
}

/** 统计组内实际生效的条件数（异色不限、全范围等视为未填写） */
export function activeFields(f: TargetFilter) {
  const n: string[] = [];
  if (f.shiny && f.shiny !== 'any') n.push('shiny');
  if (f.natures?.length) n.push('natures');
  if (f.characteristics?.length) n.push('characteristics');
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
  if (f.characteristics?.length) out.push({ k: 'characteristics', label: '个性', text: f.characteristics.join(' / ') });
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
