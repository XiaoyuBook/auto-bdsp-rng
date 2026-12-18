import { describe, expect, it } from 'vitest';
import { readVideoParams } from './video';

describe('readVideoParams', () => {
  it('只有 mode=record 打开视频模式', () => {
    expect(readVideoParams('?mode=record').record).toBe(true);
    expect(readVideoParams('?scene=waiting&mode=record&motion=0').record).toBe(true);
    for (const search of ['', '?mode=Record', '?mode=', '?record=1']) expect(readVideoParams(search).record).toBe(false);
  });

  it('motion 只接受 0–10 的有限数', () => {
    expect(readVideoParams('?motion=0').motion).toBe(0);
    expect(readVideoParams('?motion=2').motion).toBe(2);
    expect(readVideoParams('?motion=0.5').motion).toBe(0.5);
    for (const search of ['', '?motion=', '?motion=abc', '?motion=-1', '?motion=11', '?motion=Infinity']) expect(readVideoParams(search).motion).toBeUndefined();
  });
});
