import { DESKTOP_CHARACTERISTICS } from '../desktop/characteristics';
export interface Species {
  id: number;
  name: string;
  level: number;
  flawless: number; // 固定 31 的 IV 数
  genderRatio: number; // 255 = 无性别，254 = 全母，0 = 全公，其余 0~253
  /** 固定特性槽：1 为特性 2，2 为隐藏特性；缺省时在特性 1、2 中随机。与 Rust 定点模板一致。 */
  ability?: 1 | 2;
  /** locked 为锁闪；fateful 为命运相遇，出闪时一律为方闪。 */
  shinyRule?: 'locked' | 'fateful';
  /** 版本独占：只在晶灿钻石（BD）或明亮珍珠（SP）出现。 */
  only?: 'BD' | 'SP';
  kind: 'legend' | 'starter' | 'fossil' | 'gift' | 'roamer' | 'static';
  group: string;
}

// SPEC-21/32：目标卡片按定点模板显示保底个体值。飘飘球和七种化石也保底 3V，不按分组推断。
export const SPECIES: Species[] = [
  { id: 387, name: '草苗龟', level: 5, flawless: 0, genderRatio: 31, kind: 'starter', group: '御三家' },
  { id: 390, name: '小火焰猴', level: 5, flawless: 0, genderRatio: 31, kind: 'starter', group: '御三家' },
  { id: 393, name: '波加曼', level: 5, flawless: 0, genderRatio: 31, kind: 'starter', group: '御三家' },
  { id: 493, name: '阿尔宙斯', level: 80, flawless: 3, genderRatio: 255, shinyRule: 'fateful', kind: 'legend', group: '神奥传说' },
  { id: 483, name: '帝牙卢卡', level: 47, flawless: 3, genderRatio: 255, only: 'BD', kind: 'legend', group: '神奥传说' },
  { id: 484, name: '帕路奇亚', level: 47, flawless: 3, genderRatio: 255, only: 'SP', kind: 'legend', group: '神奥传说' },
  { id: 487, name: '骑拉帝纳', level: 70, flawless: 3, genderRatio: 255, kind: 'legend', group: '神奥传说' },
  { id: 491, name: '达克莱伊', level: 50, flawless: 3, genderRatio: 255, shinyRule: 'fateful', kind: 'legend', group: '神奥传说' },
  { id: 492, name: '谢米', level: 30, flawless: 3, genderRatio: 255, shinyRule: 'fateful', kind: 'legend', group: '神奥传说' },
  { id: 485, name: '席多蓝恩', level: 70, flawless: 3, genderRatio: 127, kind: 'legend', group: '神奥传说' },
  { id: 486, name: '雷吉奇卡斯', level: 70, flawless: 3, genderRatio: 255, kind: 'legend', group: '神奥传说' },
  { id: 480, name: '由克希', level: 50, flawless: 3, genderRatio: 255, kind: 'legend', group: '湖之三神' },
  { id: 482, name: '亚克诺姆', level: 50, flawless: 3, genderRatio: 255, kind: 'legend', group: '湖之三神' },
  { id: 481, name: '艾姆利多', level: 50, flawless: 3, genderRatio: 255, kind: 'roamer', group: '游走' },
  { id: 488, name: '克雷色利亚', level: 50, flawless: 3, genderRatio: 254, kind: 'roamer', group: '游走' },
  { id: 144, name: '急冻鸟', level: 70, flawless: 3, genderRatio: 255, only: 'SP', ability: 2, kind: 'legend', group: '玫瑰公园' },
  { id: 145, name: '闪电鸟', level: 70, flawless: 3, genderRatio: 255, only: 'SP', ability: 2, kind: 'legend', group: '玫瑰公园' },
  { id: 146, name: '火焰鸟', level: 70, flawless: 3, genderRatio: 255, only: 'SP', ability: 2, kind: 'legend', group: '玫瑰公园' },
  { id: 150, name: '超梦', level: 70, flawless: 3, genderRatio: 255, ability: 2, kind: 'legend', group: '玫瑰公园' },
  { id: 243, name: '雷公', level: 70, flawless: 3, genderRatio: 255, only: 'BD', ability: 2, kind: 'legend', group: '玫瑰公园' },
  { id: 244, name: '炎帝', level: 70, flawless: 3, genderRatio: 255, only: 'BD', ability: 2, kind: 'legend', group: '玫瑰公园' },
  { id: 245, name: '水君', level: 70, flawless: 3, genderRatio: 255, only: 'BD', ability: 2, kind: 'legend', group: '玫瑰公园' },
  { id: 249, name: '洛奇亚', level: 70, flawless: 3, genderRatio: 255, only: 'SP', ability: 2, kind: 'legend', group: '玫瑰公园' },
  { id: 250, name: '凤王', level: 70, flawless: 3, genderRatio: 255, only: 'BD', ability: 2, kind: 'legend', group: '玫瑰公园' },
  { id: 380, name: '拉帝亚斯', level: 70, flawless: 3, genderRatio: 254, kind: 'legend', group: '玫瑰公园' },
  { id: 381, name: '拉帝欧斯', level: 70, flawless: 3, genderRatio: 0, kind: 'legend', group: '玫瑰公园' },
  { id: 382, name: '盖欧卡', level: 70, flawless: 3, genderRatio: 255, kind: 'legend', group: '玫瑰公园' },
  { id: 383, name: '固拉多', level: 70, flawless: 3, genderRatio: 255, kind: 'legend', group: '玫瑰公园' },
  { id: 384, name: '烈空坐', level: 70, flawless: 3, genderRatio: 255, kind: 'legend', group: '玫瑰公园' },
  { id: 377, name: '雷吉洛克', level: 70, flawless: 3, genderRatio: 255, ability: 2, kind: 'legend', group: '玫瑰公园' },
  { id: 378, name: '雷吉艾斯', level: 70, flawless: 3, genderRatio: 255, ability: 2, kind: 'legend', group: '玫瑰公园' },
  { id: 379, name: '雷吉斯奇鲁', level: 70, flawless: 3, genderRatio: 255, ability: 2, kind: 'legend', group: '玫瑰公园' },
  { id: 151, name: '梦幻', level: 1, flawless: 3, genderRatio: 255, ability: 1, shinyRule: 'locked', kind: 'gift', group: '特典' },
  { id: 385, name: '基拉祈', level: 5, flawless: 3, genderRatio: 255, ability: 1, shinyRule: 'locked', kind: 'gift', group: '特典' },
  { id: 479, name: '洛托姆', level: 15, flawless: 0, genderRatio: 255, kind: 'static', group: '定点' },
  { id: 442, name: '花岩怪', level: 25, flawless: 0, genderRatio: 127, kind: 'static', group: '定点' },
  { id: 425, name: '飘飘球', level: 22, flawless: 3, genderRatio: 127, kind: 'static', group: '定点' },
  { id: 133, name: '伊布', level: 5, flawless: 0, genderRatio: 31, kind: 'gift', group: '赠送' },
  { id: 440, name: '小福蛋', level: 1, flawless: 0, genderRatio: 254, kind: 'gift', group: '赠送' },
  { id: 447, name: '利欧路', level: 1, flawless: 0, genderRatio: 31, kind: 'gift', group: '赠送' },
  { id: 138, name: '菊石兽', level: 1, flawless: 3, genderRatio: 31, kind: 'fossil', group: '化石' },
  { id: 140, name: '化石盔', level: 1, flawless: 3, genderRatio: 31, kind: 'fossil', group: '化石' },
  { id: 142, name: '化石翼龙', level: 1, flawless: 3, genderRatio: 31, kind: 'fossil', group: '化石' },
  { id: 345, name: '触手百合', level: 1, flawless: 3, genderRatio: 31, kind: 'fossil', group: '化石' },
  { id: 347, name: '太古羽虫', level: 1, flawless: 3, genderRatio: 31, kind: 'fossil', group: '化石' },
  { id: 408, name: '头盖龙', level: 1, flawless: 3, genderRatio: 31, kind: 'fossil', group: '化石' },
  { id: 410, name: '盾甲龙', level: 1, flawless: 3, genderRatio: 31, kind: 'fossil', group: '化石' },
];

export const speciesById = new Map(SPECIES.map((s) => [s.id, s]));
export const spName = (id: number) => speciesById.get(id)?.name ?? `#${id}`;
export const spriteUrl = (id: number) => `./sprites/${id}.png`;
export const isStarter = (id: number) => speciesById.get(id)?.kind === 'starter';

export const NATURES = [
  '勤奋', '怕寂寞', '勇敢', '固执', '顽皮', '大胆', '坦率', '悠闲', '淘气', '乐天',
  '胆小', '急躁', '认真', '爽朗', '天真', '内敛', '慢吞吞', '冷静', '害羞', '马虎',
  '温和', '温顺', '自大', '慎重', '浮躁',
];

export const STATS = ['HP', '攻击', '防御', '特攻', '特防', '速度'];
export const STATS_SHORT = ['HP', '攻', '防', '特攻', '特防', '速'];

export const CHARACTERISTICS = DESKTOP_CHARACTERISTICS;
const CHARACTERISTIC_SEARCH_ORDER = [0, 1, 2, 5, 3, 4];

export function characteristicOf(ivs: number[], ec: number) {
  let best = -1;
  let idx = 0;
  const start = ec % CHARACTERISTIC_SEARCH_ORDER.length;
  for (let k = 0; k < CHARACTERISTIC_SEARCH_ORDER.length; k++) {
    const i = CHARACTERISTIC_SEARCH_ORDER[(start + k) % CHARACTERISTIC_SEARCH_ORDER.length];
    if (ivs[i] > best) {
      best = ivs[i];
      idx = i;
    }
  }
  return CHARACTERISTICS[idx][best % 5];
}

export const SHINY_LABEL: Record<string, string> = { none: '—', star: '★ 星闪', square: '◆ 方闪' };
export const GENDER_LABEL: Record<string, string> = { male: '♂', female: '♀', genderless: '无' };

/** 样例种族值（HP 攻 防 特攻 特防 速），用于开发预览中的能力值换算 */
export const BASE_STATS: Record<number, number[]> = {
  387: [55, 68, 64, 45, 55, 31], 390: [44, 58, 44, 58, 44, 61], 393: [53, 51, 53, 61, 56, 40],
  493: [120, 120, 120, 120, 120, 120], 483: [100, 120, 120, 150, 100, 90], 484: [90, 120, 100, 150, 120, 100],
  487: [150, 100, 120, 100, 120, 90], 491: [70, 90, 90, 135, 90, 125], 492: [100, 100, 100, 100, 100, 100],
  485: [91, 90, 106, 130, 106, 77], 486: [110, 160, 110, 80, 110, 100], 480: [75, 75, 130, 75, 130, 95],
  481: [80, 105, 105, 105, 105, 80], 482: [75, 125, 70, 125, 70, 115], 488: [120, 70, 120, 75, 130, 85],
  133: [55, 55, 50, 45, 65, 55], 447: [40, 70, 40, 35, 40, 60], 151: [100, 100, 100, 100, 100, 100],
  385: [100, 100, 100, 100, 100, 100], 150: [106, 110, 90, 154, 90, 130],
};

/** 性格表列顺序（攻 防 速 特攻 特防）对应 STATS 下标 */
const NATURE_COL = [1, 2, 5, 3, 4];
/** 性格对六项能力值的修正（1.1 / 0.9 / 1） */
export function natureMods(nature: string) {
  const ni = NATURES.indexOf(nature);
  const m = [1, 1, 1, 1, 1, 1];
  if (ni < 0) return m;
  const up = NATURE_COL[Math.floor(ni / 5)];
  const down = NATURE_COL[ni % 5];
  if (up !== down) {
    m[up] = 1.1;
    m[down] = 0.9;
  }
  return m;
}

/** 实际能力值（努力值缺省 0）。没有种族值数据时返回 null */
export function calcStats(species: number, level: number, ivs: number[], nature: string, evs = [0, 0, 0, 0, 0, 0]) {
  const base = BASE_STATS[species];
  if (!base) return null;
  const mods = natureMods(nature);
  return base.map((b, s) => {
    const core = Math.floor(((2 * b + ivs[s] + Math.floor(evs[s] / 4)) * level) / 100);
    return s === 0 ? core + level + 10 : Math.floor((core + 5) * mods[s]);
  });
}
