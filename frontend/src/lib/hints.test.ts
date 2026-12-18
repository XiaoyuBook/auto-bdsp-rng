import { describe, expect, it } from 'vitest';
import { applyHintMode, readHintMode, saveHintMode } from './hints';

describe('说明文字显示方式', () => {
  it('只有保存过「详细」才显示详细说明，其余一律按默认的简洁模式', () => {
    for (const saved of [null, '', 'concise', 'Detailed', 'detailed ', 'true', '1']) {
      expect(readHintMode({ getItem: () => saved })).toBe('concise');
    }
    expect(readHintMode({ getItem: () => 'detailed' })).toBe('detailed');
    expect(readHintMode(null)).toBe('concise');
  });

  it('本机存储不可用时读写都不打断界面', () => {
    const broken = { getItem: () => { throw new Error('denied'); }, setItem: () => { throw new Error('quota'); } };
    expect(readHintMode(broken)).toBe('concise');
    expect(() => saveHintMode('detailed', broken)).not.toThrow();
  });

  // 审查反例：浏览器禁止访问 localStorage 时，取缺省存储这一步就抛错，启动随之中断。
  it.each(['SecurityError', 'TypeError'])('读取 localStorage 本身抛出 %s 时启动仍按简洁模式', (name) => {
    const before = Object.getOwnPropertyDescriptor(globalThis, 'localStorage');
    Object.defineProperty(globalThis, 'localStorage', { configurable: true, get() { throw Object.assign(new Error('denied'), { name }); } });
    try {
      expect(readHintMode()).toBe('concise');
      expect(() => saveHintMode('detailed')).not.toThrow();
    } finally {
      if (before) Object.defineProperty(globalThis, 'localStorage', before);
      else delete (globalThis as { localStorage?: Storage }).localStorage;
    }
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
