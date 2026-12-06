import { describe, expect, it } from 'vitest';
import { emptyLabel, labelDirty, labelProblems, nameProblem, padRange } from './labels';

describe('搜图标签规则', () => {
  it('标签名只允许文字、数字和下划线，并检查重名', () => {
    expect(nameProblem('宝可表')).toBeNull();
    expect(nameProblem('艾姆利多在202路_2')).toBeNull();
    expect(nameProblem('')).toMatch('请填写');
    expect(nameProblem('宝 可表')).toMatch('只能包含');
    expect(nameProblem('宝可表!')).toMatch('只能包含');
    expect(nameProblem(' 宝可表')).toMatch('首尾');
    expect(nameProblem('宝可表', ['宝可表'])).toMatch('已存在');
  });

  it('模板方法缺模板、目标超出范围时阻止保存', () => {
    const label = { ...emptyLabel('宝可表'), range: { x: 1850, y: 170, w: 60, h: 150 }, target: { x: 1864, y: 199, w: 31, h: 76 } };
    expect(labelProblems(label, { hasTemplate: true })).toEqual([]);
    expect(labelProblems(label, { hasTemplate: false })).toContain('请从当前画面截取模板。');
    expect(labelProblems({ ...label, target: { x: 1800, y: 199, w: 31, h: 76 } }, { hasTemplate: true })).toContain('目标区域必须位于搜索范围内。');
  });

  it('文字识别不需要模板，但需要期望文字', () => {
    const label = { ...emptyLabel('对话'), method: 107, range: { x: 0, y: 0, w: 100, h: 50 }, target: { x: 10, y: 10, w: 50, h: 20 } };
    expect(labelProblems(label, { hasTemplate: false })).toEqual(['请填写期望识别的文字。']);
    expect(labelProblems({ ...label, text: '出现了' }, { hasTemplate: false })).toEqual([]);
  });

  it('按目标扩展搜索范围时裁剪到画面内', () => {
    expect(padRange({ x: 5, y: 1060, w: 20, h: 15 }, 16, { w: 1920, h: 1080 })).toEqual({ x: 0, y: 1044, w: 41, h: 36 });
  });

  it('只有 107 方法比较期望文字', () => {
    const a = { ...emptyLabel('a'), text: 'x' };
    expect(labelDirty({ ...a, text: 'y' }, a)).toBe(false);
    expect(labelDirty({ ...a, method: 107, text: 'y' }, { ...a, method: 107 })).toBe(true);
  });
});
