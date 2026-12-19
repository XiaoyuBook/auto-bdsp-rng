import { afterEach, describe, expect, it } from 'vitest';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import type { ActivityBlocker, LogEntry } from '../contract/types';
import { controllerOccupied, frlgPreparing, gameSwitchLocked, getState, setState, type AppState } from '../store';
import { LogLine, Monitor, Rail } from './Shell';
import { LogModal } from './FullLogModal';

const initial = getState();
afterEach(() => setState(() => initial));

const rail = () => renderToStaticMarkup(createElement(Rail, { onPreview: () => {} }));
const gameButton = (html: string, id: string) => html.match(new RegExp(`<button[^>]*data-game="${id}"[^>]*>`))?.[0] ?? '';
const frlgBlocker: ActivityBlocker = { id: 'interactive', kind: 'script', label: '火红叶绿准备中', stage: 'preparing', cancellable: true };
const scriptBlocker: ActivityBlocker = { ...frlgBlocker, label: '脚本运行', stage: 'running' };

/** 让切换器锁住的各种状态（FR-34）：任务、脚本的每个非空闲阶段、控制器被占、火红叶绿准备期与本窗口刚发出的启动。 */
const LOCKS: Array<[string, (s: AppState) => Partial<AppState>]> = [
  ['任务准备中', () => ({ task: { status: 'preparing' } as AppState['task'] })],
  ['脚本运行', (s) => ({ script: { ...s.script, status: 'running' } })],
  ['脚本暂停', (s) => ({ script: { ...s.script, status: 'paused' } })],
  ['脚本暂停中', (s) => ({ script: { ...s.script, status: 'pausing' } })],
  ['脚本停止中', (s) => ({ script: { ...s.script, status: 'stopping' } })],
  ['控制器被编辑器占用', (s) => ({ devices: { ...s.devices, easycon: { ...s.devices.easycon, busyBy: 'editor' } } })],
  ['火红叶绿准备期', (s) => ({ activity: { ...s.activity, busy: true, blockers: [frlgBlocker] } })],
  ['火红叶绿启动请求在途', () => ({ frlgStarting: true })],
];

describe('火红叶绿的侧栏与监视器（FR-34）', () => {
  it.each(LOCKS)('%s 时切换器禁用其他游戏并显示原因', (_, patch) => {
    setState((s) => ({ ...patch(s), ui: { ...s.ui, game: 'frlg', popover: 'game' } }));
    expect(gameSwitchLocked(getState())).toBe(true);
    const html = rail();
    expect(gameButton(html, 'bdsp')).toMatch(/\sdisabled=""/);
    expect(gameButton(html, 'frlg')).not.toMatch(/\sdisabled=""/);
    expect(html).toContain('data-testid="game-locked"');
  });

  it('空闲时可以切换，不显示锁定提示；普通脚本运行项不算火红叶绿准备期', () => {
    setState((s) => ({ ui: { ...s.ui, game: 'frlg', popover: 'game' } }));
    const html = rail();
    expect(gameButton(html, 'bdsp')).not.toMatch(/\sdisabled=""/);
    expect(html).not.toContain('game-locked');
    expect(frlgPreparing({ ...getState(), activity: { busy: true, mode: 'normal', blockers: [scriptBlocker] } })).toBe(false);
  });

  it('性质：锁定 = 控制器被占用 或 火红叶绿准备期，任意组合都成立', () => {
    for (let mask = 0; mask < 1 << LOCKS.length; mask += 1) {
      let state = { ...initial };
      LOCKS.forEach(([, patch], i) => { if (mask & (1 << i)) state = { ...state, ...patch(state) }; });
      expect(gameSwitchLocked(state), String(mask)).toBe(controllerOccupied(state) || frlgPreparing(state));
      expect(gameSwitchLocked(state), String(mask)).toBe(mask !== 0);
    }
  });

  it('存档坞与眼睛识别开关只在珍钻复刻显示', () => {
    for (const game of ['bdsp', 'frlg'] as const) {
      setState((s) => ({
        devices: { ...s.devices, video: { status: 'connected', sourceWidth: 1920, sourceHeight: 1080 } },
        ui: { ...s.ui, game, eyeInfo: true },
      }));
      expect(rail().includes('data-testid="saves-dock"'), game).toBe(game === 'bdsp');
      const monitor = renderToStaticMarkup(createElement(Monitor, { onPreview: () => {} }));
      expect(monitor.includes('data-testid="mon-eye-info"'), game).toBe(game === 'bdsp');
      expect(monitor.includes('data-testid="mon-score"'), game).toBe(game === 'bdsp');
    }
  });

  it('火叶日志来源在实时日志与完整日志筛选里都显示中文', () => {
    const entry: LogEntry = { id: 1, ts: 0, level: 'info', source: 'frlg', text: '阶段输出' };
    expect(renderToStaticMarkup(createElement(LogLine, { l: entry }))).toContain('火叶');
    expect(renderToStaticMarkup(createElement(LogModal))).toContain('<option value="frlg">火叶</option>');
  });
});

describe('脚本页的搜图标签入口（P3）', () => {
  it('只在导航里有搜图标签页的游戏显示', async () => {
    const { ScriptPage } = await import('../pages/Tools');
    for (const game of ['bdsp', 'frlg'] as const) {
      setState((s) => ({ ui: { ...s.ui, game } }));
      const html = renderToStaticMarkup(createElement(ScriptPage));
      expect(html.includes('data-testid="script-labels"'), game).toBe(game === 'bdsp');
    }
  });
});
