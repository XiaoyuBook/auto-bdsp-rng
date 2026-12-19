/**
 * 游戏注册表：侧栏切换器、导航分组和命令面板共用的唯一来源。
 *
 * 珍钻复刻与火红·叶绿可用；规划中的游戏只在切换器里展示，不能切换，也不出现在导航和命令面板中。
 * 当前游戏保存在界面状态 `ui.game`，侧栏和命令面板只显示该游戏的导航。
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
  {
    id: 'frlg',
    name: '火红·叶绿',
    sub: '宝可梦 火红　叶绿',
    available: true,
    nav: [
      { g: '自动任务', items: [{ p: 'frlg', l: '一键乱数', ic: 'hunt' }] },
      { g: '通用', items: [{ p: 'script', l: '脚本', ic: 'code' }] },
    ],
  },
  { id: 'swsh', name: '剑·盾', sub: '宝可梦 剑　盾', available: false, nav: [] },
];

/** 默认游戏（珍钻复刻）。实际的当前游戏见界面状态 `ui.game`。 */
export const CURRENT_GAME: Game = GAMES[0];

/** 按编号取游戏；未知或不可用的编号回到默认游戏。 */
export function gameById(id: GameId | undefined): Game {
  return GAMES.find((game) => game.id === id && game.available) ?? CURRENT_GAME;
}

/** 页面的导航元数据。先查给定游戏，再查其他可用游戏，便于共用页面（如脚本）沿用同一份标记。 */
export function findNavMeta(page: Page, game: Game = CURRENT_GAME): NavItem & { group: string } {
  for (const candidate of [game, ...GAMES.filter((other) => other !== game && other.available)]) {
    for (const g of candidate.nav) {
      for (const it of g.items) {
        if (it.p === page) return { group: g.g, ...it };
      }
    }
  }
  return { group: '工具', p: page, l: '定点数据', ic: 'table', offline: true };
}
