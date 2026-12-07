import { describe, expect, it } from 'vitest';
import { isWindowDragTarget } from './window-chrome';

describe('window-chrome', () => {
  it('isWindowDragTarget 仅允许左键命中标题栏非交互区域', () => {
    class FakeElement {
      constructor(
        private readonly interactiveMatch: FakeElement | null,
        private readonly children: FakeElement[] = [],
      ) {}
      closest() {
        return this.interactiveMatch;
      }
      contains(node: FakeElement) {
        return node === this || this.children.includes(node);
      }
    }
    const prevElement = (globalThis as { Element?: unknown }).Element;
    (globalThis as { Element?: unknown }).Element = FakeElement;
    try {
      const btn = new FakeElement(null);
      const pop = new FakeElement(null);
      const outside = new FakeElement(null);
      const blank = new FakeElement(null);
      const insideBtn = new FakeElement(btn);
      const insidePop = new FakeElement(pop);
      const outerHit = new FakeElement(outside);
      const topBar = new FakeElement(null, [btn, pop, blank, insideBtn, insidePop, outerHit]);

      expect(isWindowDragTarget(blank as unknown as EventTarget, topBar as unknown as Element, 0)).toBe(true);
      expect(isWindowDragTarget(outerHit as unknown as EventTarget, topBar as unknown as Element, 0)).toBe(true);
      expect(isWindowDragTarget(blank as unknown as EventTarget, topBar as unknown as Element, 2)).toBe(false);
      expect(isWindowDragTarget(insideBtn as unknown as EventTarget, topBar as unknown as Element, 0)).toBe(false);
      expect(isWindowDragTarget(insidePop as unknown as EventTarget, topBar as unknown as Element, 0)).toBe(false);
      expect(isWindowDragTarget(null, topBar as unknown as Element, 0)).toBe(false);
    } finally {
      (globalThis as { Element?: unknown }).Element = prevElement;
    }
  });
});
