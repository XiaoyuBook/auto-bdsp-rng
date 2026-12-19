import { describe, expect, it } from 'vitest';
import { EYE_INFO_KEY, readFlag, saveFlag } from './ui-prefs';

describe('本机界面开关', () => {
  it('只认保存过的 1 / 0，其余按默认值', () => {
    for (const fallback of [true, false]) {
      for (const saved of [null, '', 'true', 'false', ' 1', 'yes']) {
        expect(readFlag(EYE_INFO_KEY, fallback, { getItem: () => saved })).toBe(fallback);
      }
      expect(readFlag(EYE_INFO_KEY, fallback, { getItem: () => '1' })).toBe(true);
      expect(readFlag(EYE_INFO_KEY, fallback, { getItem: () => '0' })).toBe(false);
      expect(readFlag(EYE_INFO_KEY, fallback, null)).toBe(fallback);
    }
  });

  it('写入后读回得到同一值', () => {
    const store = new Map<string, string>();
    const storage = { getItem: (k: string) => store.get(k) ?? null, setItem: (k: string, v: string) => { store.set(k, v); } };
    for (const value of [true, false, true]) {
      saveFlag(EYE_INFO_KEY, value, storage);
      expect(readFlag(EYE_INFO_KEY, !value, storage)).toBe(value);
    }
  });

  it('本机存储不可用时读写都不打断界面', () => {
    const broken = { getItem: () => { throw new Error('denied'); }, setItem: () => { throw new Error('quota'); } };
    expect(readFlag(EYE_INFO_KEY, false, broken)).toBe(false);
    expect(() => saveFlag(EYE_INFO_KEY, true, broken)).not.toThrow();
  });
});
