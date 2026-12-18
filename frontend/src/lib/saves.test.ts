import { Children, isValidElement, type ReactElement, type ReactNode } from 'react';
import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { TrainerSave, TrainerSaves } from '../contract/types';
import { SPECIES } from '../data/game';
import { SampleBackend } from '../sample/backend';
import { connectBackend, getState, refreshSaves, saveSaves, setState } from '../store';
import { NumInput, Seg } from '../ui/common';
import { SaveForm } from '../ui/Saves';
import { DEFAULT_SAVES, newSave, normalizeSaves, SAVE_LIMIT, SAVE_NAME_MAX, saveError, savesError, versionConflict } from './saves';

const initial = getState();
// 样例后端加载眼睛模板图片；Node 环境没有 Image，换成空实现。
beforeEach(() => { vi.stubGlobal('Image', class {}); });
afterEach(() => {
  setState(() => initial);
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

/** 固定种子的线性同余数列，失败时按 seed 重放。取高位，低位周期太短。 */
function rng(seed: number) {
  let x = seed >>> 0;
  return (n: number) => Math.floor(((x = (Math.imul(x, 1664525) + 1013904223) >>> 0) / 2 ** 32) * n);
}

function validList(next: (n: number) => number): TrainerSaves {
  const count = 1 + next(SAVE_LIMIT);
  const saves: TrainerSave[] = Array.from({ length: count }, (_, i) => ({
    id: `s${i}`, name: ` 存档${'甲乙丙'.repeat(next(5)).slice(0, SAVE_NAME_MAX - 4)}${i} `,
    version: next(2) ? 'BD' : 'SP', tid: next(65536), sid: next(65536),
  }));
  return { active: saves[next(count)].id, saves };
}

// 违反任一条规则的改写：越界与非整数 ID 是旧版档案输入框的原始反例（SPEC-32）。
const BREAKS: Array<[string, (list: TrainerSaves, next: (n: number) => number) => TrainerSaves]> = [
  ...(['tid', 'sid'] as const).flatMap((key) => [-1, 65536, 0.5, NaN, Infinity].map((id): [string, (list: TrainerSaves, next: (n: number) => number) => TrainerSaves] =>
    [`${key}=${id}`, (list, next) => { const i = next(list.saves.length); return { ...list, saves: list.saves.map((s, j) => (j === i ? { ...s, [key]: id } : s)) }; }])),
  ['空名称', (list, next) => { const i = next(list.saves.length); return { ...list, saves: list.saves.map((s, j) => (j === i ? { ...s, name: '   ' } : s)) }; }],
  ['名称过长', (list) => ({ ...list, saves: list.saves.map((s, j) => (j === 0 ? { ...s, name: '名'.repeat(SAVE_NAME_MAX + 1) } : s)) })],
  ['双版本', (list) => ({ ...list, saves: list.saves.map((s, j) => (j === 0 ? { ...s, version: 'BDSP' as never } : s)) })],
  ['编号重复', (list) => ({ ...list, saves: [...list.saves, { ...list.saves[0], name: '另一个' }] })],
  ['当前存档不存在', (list) => ({ ...list, active: 'missing' })],
  ['空列表', () => ({ active: 'x', saves: [] })],
  ['超过上限', (list) => ({ ...list, saves: Array.from({ length: SAVE_LIMIT + 1 }, (_, i) => ({ ...list.saves[0], id: `x${i}` })), active: 'x0' })],
];

it.each([1, 42, 20261218])('合法存档列表往返不变，任一违规都被拒绝且原存档不变（种子 %i）', async (seed) => {
  const next = rng(seed);
  for (let n = 0; n < 60; n++) {
    const backend = new SampleBackend();
    const list = validList(next);
    expect(savesError(list), JSON.stringify(list)).toBeNull();
    const saved = await backend.request('saves.save', { saves: list });
    expect(saved).toEqual(normalizeSaves(list));
    expect(await backend.request('saves.get', {})).toEqual(saved);
    const [name, broken] = BREAKS[n % BREAKS.length];
    const bad = broken(saved, next);
    expect(savesError(bad), `${name} ${JSON.stringify(bad)}`).not.toBeNull();
    await expect(backend.request('saves.save', { saves: bad }), name).rejects.toThrow('原存档未修改');
    expect(await backend.request('saves.get', {})).toEqual(saved);
  }
});

it('新增存档总能通过校验，编号与名称不重复，直到上限', () => {
  let list: TrainerSaves = structuredClone(DEFAULT_SAVES) as TrainerSaves;
  while (list.saves.length < SAVE_LIMIT) {
    const save = newSave(list);
    list = { active: save.id, saves: [...list.saves, save] };
    expect(savesError(list)).toBeNull();
    expect(new Set(list.saves.map((s) => s.name)).size).toBe(list.saves.length);
  }
});

it('版本冲突只出现在独占精灵与另一版本的组合', () => {
  for (const sp of SPECIES) {
    for (const version of ['BD', 'SP'] as const) {
      expect(versionConflict(sp.id, version) !== null, `#${sp.id} ${version}`).toBe(!!sp.only && sp.only !== version);
    }
  }
});

type El = ReactElement<Record<string, any>>;
const flat = (tree: ReactNode): El[] => Children.toArray(tree).flatMap((n) => (isValidElement<Record<string, any>>(n) ? [n, ...flat(n.props.children)] : []));

// 原反例：表 ID 输入 123.5 被静默截成 123 后保存；提交还没返回时仍能继续改，成功后这些改动丢失。
it.each([3, 20261219])('存档表单原样保留输入的 ID，校验不过不能提交，提交期间整张表单只读（种子 %i）', (seed) => {
  const next = rng(seed);
  const odd = [123.5, 0.5, -1, 65536, NaN, Infinity, 0, 65535];
  const pick = () => (next(3) ? next(65536) : odd[next(odd.length)]);
  for (let n = 0; n < 300; n++) {
    const draft: TrainerSave = { id: '1', name: next(5) ? '存档 1' : '  ', version: next(2) ? 'BD' : 'SP', tid: pick(), sid: pick() };
    const busy = next(2) === 1;
    const onChange = vi.fn();
    const all = flat(SaveForm({ draft, onChange, onDone: vi.fn(), onCancel: vi.fn(), busy, isNew: !!next(2) }));
    const [tid, sid] = all.filter((e) => e.type === NumInput);
    for (const [field, key] of [[tid, 'tid'], [sid, 'sid']] as const) {
      const typed = pick();
      field.props.onChange(typed);
      expect(onChange).toHaveBeenLastCalledWith({ ...draft, [key]: typed });
    }
    const label = JSON.stringify({ ...draft, busy });
    expect(all.find((e) => e.props['data-testid'] === 'save-done')!.props.disabled, label).toBe(busy || saveError(draft) !== null);
    for (const field of [all.find((e) => e.type === 'input')!, all.find((e) => e.type === Seg)!, tid, sid]) expect(!!field.props.disabled, label).toBe(busy);
  }
});

// 原反例：换宿主或切换样例前发出的存档读取、保存迟到返回，把旧后端的存档写进新后端的页面。
it.each((['get', 'save'] as const).flatMap((kind) => [true, false].map((switched) => ({ kind, switched }))))(
  '存档$kind 迟到返回时只写入发出请求的后端（换后端 $switched）', async ({ kind, switched }) => {
    vi.useFakeTimers();
    vi.stubGlobal('window', { setTimeout, setInterval, clearTimeout, clearInterval });
    const [a, b] = [new SampleBackend(), new SampleBackend()];
    const late: TrainerSaves = { active: 'a', saves: [{ id: 'a', name: '旧后端', version: 'SP', tid: 1, sid: 2 }] };
    let release!: (value: unknown) => void;
    vi.spyOn(a, 'request').mockImplementation(() => new Promise((resolve) => { release = resolve as (value: unknown) => void; }) as never);
    const offA = connectBackend(a);
    const pending = kind === 'get' ? refreshSaves() : saveSaves(late);
    let offB: (() => void) | undefined;
    if (switched) { offA(); offB = connectBackend(b); }
    release(late);
    await pending;
    expect(getState().saves).toEqual(switched ? null : late);
    if (switched) {
      expect(await refreshSaves()).toEqual(DEFAULT_SAVES);
      expect(getState().saves).toEqual(DEFAULT_SAVES);
    }
    (offB ?? offA)();
  });
