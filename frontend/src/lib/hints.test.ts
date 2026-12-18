import { describe, expect, it } from 'vitest';
import { applyHintMode, readHintMode, saveHintMode } from './hints';

describe('说明文字显示方式', () => {
  it('只有保存过「详细」才显示详细说明，其余一律按默认的简洁模式', () => {
    for (const saved of [null, '', 'concise', 'Detailed', 'detailed ', 'true', '1']) {
      expect(readHintMode({ getItem: () => saved })).toBe('concise');
    }
    expect(readHintMode({ getItem: () => 'detailed' })).toBe('detailed');
    expect(readHintMode(undefined)).toBe('concise');
  });

  it('本机存储不可用时读写都不打断界面', () => {
    const broken = { getItem: () => { throw new Error('denied'); }, setItem: () => { throw new Error('quota'); } };
    expect(readHintMode(broken)).toBe('concise');
    expect(() => saveHintMode('detailed', broken)).not.toThrow();
  });

  it('保存后再读取得到同一模式，并写到根元素上', () => {
    const data = new Map<string, string>();
    const storage = { getItem: (k: string) => data.get(k) ?? null, setItem: (k: string, v: string) => { data.set(k, v); } };
    for (const mode of ['detailed', 'concise', 'detailed'] as const) {
      saveHintMode(mode, storage);
      expect(readHintMode(storage)).toBe(mode);
      const root = { dataset: {} as Record<string, string> } as HTMLElement;
      applyHintMode(mode, root);
      expect(root.dataset.hints).toBe(mode);
    }
  });
});
