import { describe, expect, it } from 'vitest';
import { isWindowDragTarget } from './window-chrome';

/** 在无 `@types/node` 的前端类型配置下，按需读取同仓 `styles.css` 源码。 */
async function readStylesCss(): Promise<string> {
  const mod = await import(/* @vite-ignore */ ['node', 'fs'].join(':')) as {
    readFileSync(path: URL, encoding: 'utf8'): string;
  };
  return mod.readFileSync(new URL('../styles.css', import.meta.url), 'utf8');
}

/** 剥离注释后提取包含 `-webkit-app-region` 的规则选择器列表。 */
function extractAppRegionRules(css: string): Array<{ selectors: string[]; body: string }> {
  const clean = css.replace(/\/\*[\s\S]*?\*\//g, '');
  const rules: Array<{ selectors: string[]; body: string }> = [];
  const re = /([^{}]+)\{([^{}]+)\}/g;
  for (const match of clean.matchAll(re)) {
    const body = match[2];
    if (!body.includes('-webkit-app-region')) continue;
    const selectors = match[1].split(',').map((s) => s.trim()).filter(Boolean);
    rules.push({ selectors, body });
  }
  return rules;
}

describe('window-chrome', () => {
  it('styles.css 中的 -webkit-app-region 仅作用于非 Tauri 的 Electron 主窗', async () => {
    const css = await readStylesCss();
    const rules = extractAppRegionRules(css);
    expect(rules.length).toBeGreaterThanOrEqual(2);

    const dragSelectors: string[] = [];
    const noDragSelectors: string[] = [];
    for (const rule of rules) {
      for (const sel of rule.selectors) {
        // Tauri 主窗同时带有 desktop-shell 与 tauri-shell，必须通过 :not(.tauri-shell) 排除
        expect(sel).toMatch(/^\.desktop-shell:not\(\.tauri-shell\)\s+/);
      }
      if (/-webkit-app-region\s*:\s*drag\b/.test(rule.body)) dragSelectors.push(...rule.selectors);
      if (/-webkit-app-region\s*:\s*no-drag\b/.test(rule.body)) noDragSelectors.push(...rule.selectors);
    }

    expect(dragSelectors).toEqual(expect.arrayContaining([
      '.desktop-shell:not(.tauri-shell) .rail-brand',
      '.desktop-shell:not(.tauri-shell) .top',
    ]));
    expect(noDragSelectors).toEqual(expect.arrayContaining([
      '.desktop-shell:not(.tauri-shell) .sample-badge',
      '.desktop-shell:not(.tauri-shell) .top button',
      '.desktop-shell:not(.tauri-shell) .top .pop',
    ]));
  });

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
