import { afterEach, describe, expect, it } from 'vitest';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { CURRENT_GAME, GAMES, findNavMeta } from './games';
import { getState, setState, type Page } from '../store';
import { CommandPalette, Rail } from '../ui/Shell';

const ALL_PAGES: Page[] = ['hunt', 'tid', 'static', 'capture', 'iv', 'script', 'ocr', 'label', 'records'];
const initial = getState();
afterEach(() => setState(() => initial));

describe('游戏注册表', () => {
  it('当前游戏是唯一可用的珍钻复刻，导航恰好覆盖每个页面一次', () => {
    expect(GAMES.filter((game) => game.available).map((game) => game.id)).toEqual(['bdsp']);
    expect(CURRENT_GAME.id).toBe('bdsp');
    const pages = CURRENT_GAME.nav.flatMap((group) => group.items.map((item) => item.p));
    expect([...pages].sort()).toEqual([...ALL_PAGES].sort());
    expect(CURRENT_GAME.nav.map((group) => group.g)).toEqual(['自动任务', '工具', '通用']);
  });

  it('规划中的游戏没有导航项', () => {
    for (const game of GAMES.filter((item) => !item.available)) expect(game.nav).toEqual([]);
  });

  it.each(ALL_PAGES)('页面 %s 的元数据来自导航，离线标记保持不变', (page) => {
    const meta = findNavMeta(page);
    const item = CURRENT_GAME.nav.flatMap((group) => group.items.map((it) => ({ ...it, group: group.g }))).find((it) => it.p === page)!;
    expect(meta).toEqual(item);
    expect(!!meta.offline).toBe(page === 'static' || page === 'iv' || page === 'records');
  });

  it('侧栏导航与命令面板使用同一份导航，切换器里规划中的游戏按钮原生禁用', () => {
    setState((s) => ({ ui: { ...s.ui, modal: 'command', popover: 'game' } }));
    const rail = renderToStaticMarkup(createElement(Rail, { onPreview: () => {} }));
    const palette = renderToStaticMarkup(createElement(CommandPalette));
    const navOrder = [...rail.matchAll(/data-nav="([a-z]+)"/g)].map((m) => m[1]);
    expect(navOrder).toEqual(CURRENT_GAME.nav.flatMap((group) => group.items.map((item) => item.p)));
    for (const group of CURRENT_GAME.nav) {
      for (const item of group.items) expect(palette).toContain(`${item.l}<small>${group.g}</small>`);
    }
    for (const game of GAMES) {
      const button = rail.match(new RegExp(`<button[^>]*data-game="${game.id}"[^>]*>`))?.[0] ?? '';
      expect(button, game.id).not.toBe('');
      expect(/\sdisabled=""/.test(button), game.id).toBe(!game.available);
    }
  });

  it('制作视频模式下游戏切换器隐藏规划中的游戏，正常模式全部展示', () => {
    setState((s) => ({ ui: { ...s.ui, popover: 'game', record: true } }));
    const recordRail = renderToStaticMarkup(createElement(Rail, { onPreview: () => {} }));
    for (const game of GAMES) {
      expect(recordRail.includes(`data-game="${game.id}"`), game.id).toBe(game.available);
    }
    expect(recordRail).not.toContain('规划中');

    setState((s) => ({ ui: { ...s.ui, popover: 'game', record: false } }));
    const normalRail = renderToStaticMarkup(createElement(Rail, { onPreview: () => {} }));
    for (const game of GAMES) {
      expect(normalRail.includes(`data-game="${game.id}"`), game.id).toBe(true);
    }
  });
});
