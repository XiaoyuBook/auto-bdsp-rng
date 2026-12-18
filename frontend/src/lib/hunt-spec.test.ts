import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { describe, expect, it } from 'vitest';
import type { HuntSyncMode, TargetFilter } from '../contract/types';
import { HuntConfigView, TransitionConfigSlot } from '../pages/Hunt';
import { DEFAULT_HUNT_DELAY, DEFAULT_HUNT_PROFILE, huntTransitionHint, normalizeHuntConfig } from './hunt';
import { activeFields, emptyGroup, groupConflicts, groupParts, normalizeSizeRange, normalizeTargetFilter } from './target';
import { SPECIES } from '../data/game';
import { fmtInt } from './format';

type HuntConfigInput = Parameters<typeof normalizeHuntConfig>[0];
const base: HuntConfigInput = {
  target: { species: 493, groups: [{ shiny: 'either' }] }, seedConfigId: 'config_bebe.json',
  range: 100_000, maxWait: 500, start: 'capture', loop: { kind: 'once' },
  delay: DEFAULT_HUNT_DELAY, scripts: {}, starterAuto: false, shinyThresholdSec: 4,
  escapeContinue: false, correction: { maxAdv: 900_000, attempts: 2, onFail: 'nextRound', reseedAttempts: 1 },
  transitionReserve: 500_000,
};

function renderConfig(patch: Partial<HuntConfigInput>) {
  const cfg = normalizeHuntConfig({ ...base, ...patch });
  return renderToStaticMarkup(createElement(HuntConfigView, {
    cfg, savedConfig: cfg, setCfg: () => {}, dirty: false, applySaved: () => {},
  }));
}

describe('定点配置行为规格', () => {
  // SPEC-02: 零禁用，任意正数预留都在包含等号的近端进入过场。
  it('预留为 0 时只走普通过帧', () => {
    expect(huntTransitionHint(0)).toBe('过场预留为 0 时禁用过场，按普通过帧处理。');
  });

  it.each([1, 500, 100_000, 500_000])('预留 %i 帧时，先过帧逼近预留，再进过场', (reserve) => {
    const hint = huntTransitionHint(reserve);
    expect(hint).toContain('大于预留');
    expect(hint).toContain('先过帧推进「剩余帧数 − 预留帧数」，正常校正后再比较');
    expect(hint).toContain('小于或等于预留时运行过场脚本');
  });

  // SPEC-03: 未勾选的过场配置仍可编辑和使用，只提示采样差异。
  it.each([false, true, undefined])('只有选中未勾选的过场配置才提示 7 眨（%s）', (onePkNpc) => {
    const config = {
      id: 'transition.json', kind: 'transition' as const, roi: { x: 1, y: 2, w: 16, h: 16 },
      threshold: 0.8, hasTemplate: true, onePkNpc: onePkNpc ?? false, npc: 0, usedBy: [],
      advanced: { timeDelay: 0, advanceDelay: 0, advanceDelay2: 0, timelineNpc: 0, pokemonNpc: 0 },
    };
    const html = renderToStaticMarkup(createElement(TransitionConfigSlot, {
      id: onePkNpc === undefined ? 'missing.json' : config.id, configs: [config], onSelect: () => {},
    }));
    expect(html.includes('当前配置将采集 7 眨。若过场后有宝可梦干扰，请勾选『1 PK NPC 校正』以采集 20 眨。')).toBe(onePkNpc === false);
    expect(html).toMatch(/<button[^>]*>编辑此配置<\/button>/);
    expect(/<button[^>]*disabled/.test(html)).toBe(onePkNpc === undefined);
  });

  // SPEC-03: 配置列表的数量和顺序不能造成隐式选择，失效 ID 也不能偷偷换文件。
  it.each([0, 1, 3].flatMap((count) => [undefined, 'deleted.json'].map((id) => ({ count, id }))))(
    '有 $count 份过场配置且保存 ID 为 $id 时需要显式选择', ({ count, id }) => {
      const config = {
        id: 'config_starter_room.json', kind: 'transition' as const, roi: { x: 1, y: 2, w: 16, h: 16 },
        threshold: 0.8, hasTemplate: true, onePkNpc: false, npc: 0, usedBy: [],
        advanced: { timeDelay: 0, advanceDelay: 0, advanceDelay2: 0, timelineNpc: 0, pokemonNpc: 0 },
      };
      const configs = Array.from({ length: count }, (_, i) => i ? { ...config, id: `other-${i}.json` } : config);
      const html = renderToStaticMarkup(createElement(TransitionConfigSlot, { id, configs, onSelect: () => {} }));
      expect(html).toContain('请选择过场配置');
      expect(html).toContain(id ? 'deleted.json（未找到）' : 'value="" selected=""');
      if (id) expect(html).toMatch(/<option[^>]*value="deleted.json"[^>]*selected/);
      expect(html).toMatch(/<button[^>]*disabled/);
      expect(html).not.toContain('当前配置将采集 7 眨');
    },
  );

  // SPEC-09: 两种起始队首都使用现有脚本槽，历史额外槽不显示为可编辑必需项。
  it.each((['off', 'noSync', 'sync'] as const).flatMap((mode) =>
    [false, true].map((starter): [HuntSyncMode, boolean] => [mode, starter]),
  ))('模式 %s 且御三家托管 %s 时使用六槽并按有效模式显示性格', (syncMode, starterAuto) => {
    const scripts = { sync_switch: 'switch-test.ecs', sync_shiny: 'shiny-test.ecs' };
    const html = renderConfig({ syncMode, starterAuto, target: { ...base.target, species: 393 }, scripts });
    const visible = !starterAuto && syncMode !== 'off';
    expect(html).not.toContain('data-testid="pick-sync_switch"');
    expect(html).not.toContain('data-testid="pick-sync_shiny"');
    expect(html.includes('id="hunt-sync-nature"')).toBe(visible);
    expect(html.includes('重开后以此为准')).toBe(visible);
    expect(html.includes('$精灵切换开关 = 1')).toBe(visible);
    expect(html.includes('_瞬移精灵槽位')).toBe(visible);
    expect(html.includes('旧同步槽')).toBe(!starterAuto);
  });

  // SPEC-20: 历史录像路径（含不合法值）全部忽略，其余插槽以及显式 false 不变。
  it.each(['C:/old/record.ecs', null, 42, { invalid: true }].flatMap((record) =>
    [undefined, true, false].map((enabled) => ({ record, enabled })),
  ))('去掉历史录像槽，保留自动录像设置 $enabled', ({ record, enabled }) => {
    const scripts = { seed: 'seed.ecs', sync_switch: 'switch.ecs', sync_shiny: 'shiny.ecs' };
    const config = { ...base, autoRecordOnShiny: enabled, scripts: { ...scripts, record } };
    const saved = normalizeHuntConfig(config);
    expect(saved).toEqual({ ...config, autoRecordOnShiny: enabled ?? true, scripts, profile: DEFAULT_HUNT_PROFILE });
    expect(config.scripts.record).toEqual(record);
    expect(normalizeHuntConfig(saved)).toEqual(saved);
  });

  it.each([false, true].flatMap((starter) => [false, true].map((enabled) => [starter, enabled])))('模式 %s 共用一个出闪自动录像开关，状态 %s', (starterAuto, enabled) => {
    const html = renderConfig({ autoRecordOnShiny: enabled, starterAuto, target: { ...base.target, species: 393 } });
    const inputs = html.match(/<input[^>]*id="hunt-auto-record-on-shiny"[^>]*>/g) ?? [];
    expect(inputs).toHaveLength(1);
    expect(inputs[0]?.includes('checked=""')).toBe(enabled);
    expect(html).toContain('出闪自动录像');
  });

  // SPEC-21: 搜索上限收在「搜索与校正」折叠区，折叠时摘要直接给出上限值。展开后的标签与说明见 hunt-review.test.ts。
  it.each([0, 1, 100_000, 1_000_000_000])('搜索上限 %i 在折叠摘要中显示', (range) => {
    const html = renderConfig({ range });
    expect(html).toContain('搜索与校正');
    expect(html).toContain(`${fmtInt(range)} 帧`);
    expect(html).not.toContain('id="hunt-search-range"');
  });

  // SPEC-09: 全范围 0–255 的身高/体重不算体型筛选，规范化后应与界面摘要和有效字段保持一致。
  it('规范化目标条件会清除 0–255 全范围的身高/体重并保留真正收窄的区间', () => {
    const SEED = 0x5eed0909;
    let state = SEED;
    const nextInt = (max: number) => {
      state = (Math.imul(state, 1664525) + 1013904223) >>> 0;
      return state % max;
    };
    const genRange = (): [number, number] | undefined => {
      switch (nextInt(6)) {
        case 0: return undefined;
        case 1: return [0, 255];
        case 2: return [0, 254];
        case 3: return [1, 255];
        case 4: {
          const v = nextInt(256);
          return [v, v];
        }
        default: {
          const a = nextInt(256);
          const b = nextInt(256);
          return [Math.min(a, b), Math.max(a, b)];
        }
      }
    };
    const narrows = (r?: [number, number]) => r !== undefined && (r[0] > 0 || r[1] < 255);

    const cases: TargetFilter[][] = [
      // 实机复现反例：残留 [0, 255] 的身高/体重字段。
      [{ shiny: 'either', height: [0, 255] }],
      [{ shiny: 'either', weight: [0, 255] }],
      [{ shiny: 'either', height: [0, 255], weight: [0, 255] }],
      [{ shiny: 'either', height: [0, 255] }, { shiny: 'star', weight: [0, 255] }],
      // 边界区间。
      [{ shiny: 'either', height: [0, 254] }],
      [{ shiny: 'either', height: [1, 255] }],
      [{ shiny: 'either', weight: [0, 0] }],
      [{ shiny: 'either', weight: [255, 255] }],
      [{ shiny: 'either', height: [0, 255], weight: [0, 254] }],
    ];
    for (let i = 0; i < 100; i += 1) {
      const len = 1 + nextInt(4);
      const groups: TargetFilter[] = [];
      for (let j = 0; j < len; j += 1) {
        const g: TargetFilter = { shiny: 'either' };
        const h = genRange();
        const w = genRange();
        if (h) g.height = h;
        if (w) g.weight = w;
        groups.push(g);
      }
      cases.push(groups);
    }

    for (const [idx, groups] of cases.entries()) {
      const original = groups.map((g) => ({
        ...g,
        ...(g.height ? { height: [...g.height] as [number, number] } : {}),
        ...(g.weight ? { weight: [...g.weight] as [number, number] } : {}),
      }));
      const input: HuntConfigInput = { ...base, target: { species: 481, groups } };
      const normalized = normalizeHuntConfig(input);
      expect(input.target.groups, `seed=${SEED} case=${idx} 不应修改原草稿`).toEqual(original);
      expect(normalized.target.groups, `seed=${SEED} case=${idx}`).toHaveLength(groups.length);
      normalized.target.groups.forEach((g, gi) => {
        const src = groups[gi]!;
        expect(g.height, `seed=${SEED} case=${idx} group=${gi} height`).toEqual(narrows(src.height) ? src.height : undefined);
        expect(g.weight, `seed=${SEED} case=${idx} group=${gi} weight`).toEqual(narrows(src.weight) ? src.weight : undefined);
        expect(g.height !== undefined).toBe(activeFields(g).includes('height'));
        expect(g.weight !== undefined).toBe(activeFields(g).includes('weight'));
        expect(g.height !== undefined).toBe(groupParts(g).some((p) => p.k === 'height'));
        expect(g.weight !== undefined).toBe(groupParts(g).some((p) => p.k === 'weight'));
      });
      expect(normalizeHuntConfig(normalized), `seed=${SEED} case=${idx} 幂等`).toEqual(normalized);
    }

    // FilterModal 的 RangePair 边界：null/undefined 或回到 0–255 均应清除为 undefined，避免写回残留区间。
    expect(normalizeSizeRange(null, null)).toBeUndefined();
    expect(normalizeSizeRange(undefined, 255)).toBeUndefined();
    expect(normalizeSizeRange(0, undefined)).toBeUndefined();
    expect(normalizeSizeRange(0, 255)).toBeUndefined();
    expect(normalizeSizeRange(0, 254)).toEqual([0, 254]);
    expect(normalizeSizeRange(1, 255)).toEqual([1, 255]);
    expect(normalizeSizeRange(1, null)).toEqual([1, 255]);
    expect(normalizeSizeRange(null, 254)).toEqual([0, 254]);
    expect(Object.hasOwn(normalizeTargetFilter({ shiny: 'either', height: [0, 255], weight: [0, 255] }), 'height')).toBe(false);
    expect(Object.hasOwn(normalizeTargetFilter({ shiny: 'either', height: [0, 255], weight: [0, 255] }), 'weight')).toBe(false);
  });
});

// SPEC-21/32：原版 5d926c9 的 _STATIC_TEMPLATE_ROWS 独立列出保底数。目标提示必须与生成预设一致。
it('目标卡片只在条件组不可能满足时提示不会命中', () => {
  for (const sp of SPECIES) {
    for (const group of [emptyGroup(sp.id), { shiny: 'star' as const }, { gender: 'genderless' as const }]) {
      const html = renderConfig({ target: { species: sp.id, groups: [group] } });
      expect(html.includes('不会命中'), `#${sp.id} ${JSON.stringify(group)}`).toBe(groupConflicts(sp.id, group).length > 0);
    }
  }
});

it('原版全部定点预设在目标卡片显示正确的保底 V 数', () => {
  const none = [133, 387, 390, 393, 440, 442, 447, 479];
  const three = [138, 140, 142, 144, 145, 146, 150, 151, 243, 244, 245, 249, 250, 345, 347, 377, 378, 379, 380, 381,
    382, 383, 384, 385, 408, 410, 425, 480, 481, 482, 483, 484, 485, 486, 487, 488, 491, 492, 493];
  for (const species of [...none, ...three]) {
    const html = renderConfig({ target: { species, groups: [{}] } });
    expect(html, `#${species}`).toContain(none.includes(species) ? '无保底 V' : '保底 3V');
  }
});
