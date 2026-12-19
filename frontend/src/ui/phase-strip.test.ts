import { describe, expect, it } from 'vitest';
import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import type { Phase } from '../contract/types';
import { HUNT_PHASES, PhaseStrip, STARTER_PHASES, TID_PHASES, phaseProgress } from './run';
import { alphaBounds, fitPixelArt } from '../lib/pixel-sprite';

function rng(seed: number) {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

/** 解析渲染结果里每个阶段节点的 class 与是否带进度环。 */
function nodes(html: string) {
  return [...html.matchAll(/<div class="ph([^"]*)" role="listitem"( aria-current="step")?>(.*?)<span class="ph-l">([^<]*)<\/span><\/div>/g)]
    .map((m) => ({ cls: m[1].trim().split(/\s+/).filter(Boolean), current: !!m[2], ring: m[3].includes('ph-ring-v'), label: m[4] }));
}

describe('流程阶段条', () => {
  it('属性：当前阶段之前为完成、之后为未到，连线到当前为止为实线；跳过的起点画虚线', () => {
    const sets = [HUNT_PHASES, STARTER_PHASES, TID_PHASES];
    for (let seed = 1; seed <= 300; seed++) {
      const r = rng(seed);
      const phases = sets[Math.floor(r() * sets.length)];
      const cur = Math.floor(r() * phases.length);
      const phase = phases[cur].k[Math.floor(r() * phases[cur].k.length)] as Phase;
      const startSkip = r() < 0.5 ? Math.floor(r() * (cur + 1)) : undefined;
      const stopped = r() < 0.2 ? phase : undefined;
      const progress = r() < 0.5 ? r() : undefined;
      const list = nodes(renderToStaticMarkup(createElement(PhaseStrip, { phases, phase, startSkip, stopped, progress })));
      const ctx = `seed ${seed}`;
      expect(list.map((n) => n.label), ctx).toEqual(phases.map((p) => p.l));
      list.forEach((n, i) => {
        const skipped = startSkip !== undefined && i < startSkip && i !== cur;
        const expected = i === cur ? (stopped ? 'stop' : 'cur') : skipped ? 'skip' : i < cur ? 'done' : '';
        if (expected) expect(n.cls, `${ctx} #${i}`).toContain(expected);
        else expect(n.cls.filter((c) => ['done', 'cur', 'stop', 'skip'].includes(c)), `${ctx} #${i}`).toEqual([]);
        expect(n.current, `${ctx} #${i}`).toBe(i === cur);
        // 进度环只出现在进行中的当前阶段，且进度为 0 时不画弧。
        expect(n.ring, `${ctx} #${i}`).toBe(i === cur && !stopped && progress !== undefined && progress > 0);
        const lead = n.cls.find((c) => c.startsWith('lead-'));
        if (i === 0) expect(lead, ctx).toBeUndefined();
        else if (skipped || (startSkip !== undefined && i === startSkip && i <= cur)) expect(lead, `${ctx} #${i}`).toBe('lead-skip');
        else if (i <= cur) expect(lead, `${ctx} #${i}`).toBe('lead-done');
        else expect(lead, `${ctx} #${i}`).toBeUndefined();
      });
    }
  });

  it('眨眼阶段按已计眨眼、等待触发按已推进帧给出进度，其余阶段没有进度', () => {
    expect(phaseProgress({ phase: 'capture', capture: { done: 17, total: 40 } } as any)).toBeCloseTo(17 / 40);
    expect(phaseProgress({ phase: 'correction', capture: { done: 0, total: 7 } } as any)).toBe(0);
    expect(phaseProgress({ phase: 'waitTrigger', progress: { waitStartAdv: 100, currentAdv: 150, triggerAdv: 200 } } as any)).toBe(0.5);
    expect(phaseProgress({ phase: 'waitTrigger', progress: { waitStartAdv: 200, currentAdv: 200, triggerAdv: 200 } } as any)).toBe(1);
    expect(phaseProgress({ phase: 'search' } as any)).toBeUndefined();
    expect(phaseProgress({ phase: 'capture' } as any)).toBeUndefined();
  });
});

describe('精灵图标裁边与整数倍放大', () => {
  it('不透明区域的外接矩形；全透明时为空', () => {
    const w = 5, h = 4;
    const data = new Uint8ClampedArray(w * h * 4);
    expect(alphaBounds(data, w, h)).toBeNull();
    data[(1 * w + 2) * 4 + 3] = 255;
    data[(3 * w + 4) * 4 + 3] = 1;
    expect(alphaBounds(data, w, h)).toEqual({ x: 2, y: 1, w: 3, h: 3 });
  });

  it('属性：放得下时整数倍放大且不越出留白，居中误差不超过 1 像素；放不下时等比缩小进框', () => {
    for (let seed = 1; seed <= 500; seed++) {
      const r = rng(seed);
      const art = { w: 1 + Math.floor(r() * 68), h: 1 + Math.floor(r() * 56) };
      const boxW = 1 + Math.floor(r() * 200), boxH = 1 + Math.floor(r() * 200);
      const fill = 0.5 + r() * 0.5;
      const fit = fitPixelArt(art, boxW, boxH, fill);
      const ctx = `seed ${seed} ${JSON.stringify({ art, boxW, boxH, fill })}`;
      const maxW = Math.max(1, Math.floor(boxW * fill)), maxH = Math.max(1, Math.floor(boxH * fill));
      if (art.w <= maxW && art.h <= maxH) {
        expect(Number.isInteger(fit.scale) && fit.scale >= 1, ctx).toBe(true);
        expect(fit.dw, ctx).toBe(art.w * fit.scale);
        expect(fit.dh, ctx).toBe(art.h * fit.scale);
        expect(fit.dw <= maxW && fit.dh <= maxH, ctx).toBe(true);
        // 再大一倍就放不下：取的是最大整数倍。
        expect(art.w * (fit.scale + 1) > maxW || art.h * (fit.scale + 1) > maxH, ctx).toBe(true);
      } else {
        expect(fit.scale, ctx).toBeLessThan(1);
        expect(fit.dw <= maxW + 1 && fit.dh <= maxH + 1, ctx).toBe(true);
      }
      expect(Math.abs(fit.dx - (boxW - fit.dw - fit.dx)), ctx).toBeLessThanOrEqual(1);
      expect(Math.abs(fit.dy - (boxH - fit.dh - fit.dy)), ctx).toBeLessThanOrEqual(1);
    }
  });

  it('64px 格子里的典型精灵（29×22）在 1 倍和 1.5 倍屏都放大为整数倍并居中', () => {
    expect(fitPixelArt({ w: 29, h: 22 }, 64, 64, 0.92)).toEqual({ scale: 2, dw: 58, dh: 44, dx: 3, dy: 10 });
    expect(fitPixelArt({ w: 29, h: 22 }, 96, 96, 0.92)).toEqual({ scale: 3, dw: 87, dh: 66, dx: 4, dy: 15 });
  });
});
