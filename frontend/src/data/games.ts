/**
 * 游戏注册表：侧栏切换器、导航分组和命令面板共用的唯一来源。
 *
 * 目前只有珍钻复刻可用；规划中的游戏只在切换器里展示，不能切换，也不出现在导航和命令面板中。
 * 后端契约不感知游戏，接入新游戏时再为它补页面与后端命令。
 */
import type { Page } from '../store';
import type { I } from '../ui/icons';

export type GameId = 'bdsp' | 'frlg' | 'swsh';

export interface NavItem {
  p: Page;
  l: string;
  ic: keyof typeof I;
  /** 离线可用的页面：设备未连接时不提示 */
  offline?: boolean;
}

export interface NavGroup {
  g: string;
  items: NavItem[];
}

export interface Game {
  id: GameId;
  name: string;
  /** 切换器里的副标题（覆盖的具体版本） */
  sub: string;
  available: boolean;
  nav: NavGroup[];
}

export const GAMES: readonly Game[] = [
  {
    id: 'bdsp',
    name: '珍钻复刻',
    sub: '晶灿钻石　明亮珍珠',
    available: true,
    nav: [
      { g: '自动任务', items: [{ p: 'hunt', l: '定点乱数', ic: 'hunt' }, { p: 'tid', l: 'TID 乱数', ic: 'tid' }] },
      { g: '工具', items: [
        { p: 'static', l: '定点数据', ic: 'table', offline: true },
        { p: 'capture', l: '测种与校正', ic: 'eye' },
        { p: 'iv', l: '个体值计算', ic: 'calc', offline: true },
        { p: 'ocr', l: 'OCR 区域', ic: 'ocr' },
        { p: 'label', l: '搜图标签', ic: 'label' },
      ] },
      { g: '通用', items: [
        { p: 'script', l: '脚本', ic: 'code' },
        { p: 'records', l: '轮次记录', ic: 'history', offline: true },
      ] },
    ],
  },
  { id: 'frlg', name: '火红·叶绿', sub: '宝可梦 火红　叶绿', available: false, nav: [] },
  { id: 'swsh', name: '剑·盾', sub: '宝可梦 剑　盾', available: false, nav: [] },
];

/** 当前游戏。只有一个可用游戏时固定为它，不进 store。 */
export const CURRENT_GAME: Game = GAMES[0];

export function findNavMeta(page: Page, game: Game = CURRENT_GAME): NavItem & { group: string } {
  for (const g of game.nav) {
    for (const it of g.items) {
      if (it.p === page) return { group: g.g, ...it };
    }
  }
  return { group: '工具', p: page, l: '定点数据', ic: 'table', offline: true };
}
