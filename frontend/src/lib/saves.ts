/**
 * BDSP 玩家存档：模块内共享的列表与当前存档。
 * 校验规则与 Rust `ConfigStore::save_trainer_saves` 一致，样例后端和编辑框共用。
 */
import type { TrainerProfile, TrainerSave, TrainerSaves } from '../contract/types';
import { VERSIONS } from '../data/versions';
import { speciesById } from '../data/game';
import { MAX_HUNT_TRAINER_ID } from './hunt';

export const SAVE_LIMIT = 20;
export const SAVE_NAME_MAX = 20;
const SAVE_ID_MAX = 40;
export const VERSION_LABELS: Record<TrainerProfile['version'], string> = { BD: VERSIONS.BD.name, SP: VERSIONS.SP.name };

export const DEFAULT_SAVES: Readonly<TrainerSaves> = {
  active: '1',
  saves: [{ id: '1', name: '存档 1', version: 'BD', tid: 12345, sid: 54321 }],
};

const validId = (value: unknown) => Number.isInteger(value) && (value as number) >= 0 && (value as number) <= MAX_HUNT_TRAINER_ID;

/** 单个存档的问题，没有问题返回 null。名称按去除首尾空白后计。 */
export function saveError(save: TrainerSave): string | null {
  const name = save.name.trim();
  if (!name) return '请填写存档名称。';
  if ([...name].length > SAVE_NAME_MAX) return `存档名称最多 ${SAVE_NAME_MAX} 个字。`;
  if (save.version !== 'BD' && save.version !== 'SP') return '请选择晶灿钻石或明亮珍珠。';
  if (!validId(save.tid) || !validId(save.sid)) return '表 ID 和里 ID 须为 0–65535 的整数。';
  return null;
}

/** 整个列表的问题，没有问题返回 null。 */
export function savesError(value: TrainerSaves): string | null {
  if (!value.saves.length || value.saves.length > SAVE_LIMIT) return `存档须为 1–${SAVE_LIMIT} 个。`;
  const ids = value.saves.map((save) => save.id.trim());
  if (ids.some((id) => !id || [...id].length > SAVE_ID_MAX)) return '存档编号无效。';
  if (new Set(ids).size !== ids.length) return '存档编号重复。';
  for (const save of value.saves) {
    const error = saveError(save);
    if (error) return `${save.name.trim() || '未命名存档'}：${error}`;
  }
  if (!ids.includes(value.active.trim())) return '当前存档不在列表里。';
  return null;
}

/** 去除名称和编号的首尾空白，保存前调用。 */
export function normalizeSaves(value: TrainerSaves): TrainerSaves {
  return {
    active: value.active.trim(),
    saves: value.saves.map(({ id, name, version, tid, sid }) => ({ id: id.trim(), name: name.trim(), version, tid, sid })),
  };
}

export function activeSave(value: TrainerSaves | null | undefined): TrainerSave | undefined {
  return value?.saves.find((save) => save.id === value.active);
}

export const profileOf = ({ version, tid, sid }: TrainerProfile): TrainerProfile => ({ version, tid, sid });

export function sameProfile(a: TrainerProfile | undefined, b: TrainerProfile | undefined) {
  return !!a && !!b && a.version === b.version && a.tid === b.tid && a.sid === b.sid;
}

/** 新存档：沿用当前存档的版本与 ID，编号取最小未用正整数，名称按编号起。 */
export function newSave(value: TrainerSaves): TrainerSave {
  const used = new Set(value.saves.map((save) => save.id));
  let n = 1;
  while (used.has(String(n))) n++;
  const names = new Set(value.saves.map((save) => save.name));
  let k = value.saves.length + 1;
  while (names.has(`存档 ${k}`)) k++;
  const base = activeSave(value) ?? DEFAULT_SAVES.saves[0];
  return { id: String(n), name: `存档 ${k}`, version: base.version, tid: base.tid, sid: base.sid };
}

/** 版本独占的物种在另一版本里不会出现，返回提示；两版都有时返回 null。 */
export function versionConflict(species: number, version: TrainerProfile['version']): string | null {
  const only = speciesById.get(species)?.only;
  if (!only || only === version) return null;
  return `只在${VERSION_LABELS[only]}出现，当前存档是${VERSION_LABELS[version]}。`;
}
