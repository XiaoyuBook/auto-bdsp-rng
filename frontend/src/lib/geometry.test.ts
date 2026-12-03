import { describe, expect, it } from 'vitest';
import { clampPan, fitContain, rectFromPoints, rectToScreen, resizeRect, toScreen, toSource, zoomAt, hitHandle } from './geometry';

describe('viewport geometry', () => {
  const SW = 1920;
  const SH = 1080;

  it('fits 16:9 source into a tall viewport with letterbox', () => {
    const v = fitContain(SW, SH, 400, 600);
    expect(v.scale).toBeCloseTo(400 / 1920);
    expect(v.ox).toBeCloseTo(0);
    expect(v.oy).toBeCloseTo((600 - 1080 * v.scale) / 2);
  });

  it('round-trips screen ↔ source at any size', () => {
    for (const [vw, vh] of [
      [854, 480],
      [1150, 900],
      [333, 211],
      [2560, 1440],
    ]) {
      const v = fitContain(SW, SH, vw, vh, 8);
      const s = { x: 884.25, y: 430.75 };
      const back = toSource(v, toScreen(v, s));
      expect(back.x).toBeCloseTo(s.x, 9);
      expect(back.y).toBeCloseTo(s.y, 9);
    }
  });

  it('drag rect includes both end pixels and is integer', () => {
    const r = rectFromPoints({ x: 10.2, y: 20.9 }, { x: 4.6, y: 30.1 }, SW, SH);
    expect(r).toEqual({ x: 4, y: 20, w: 7, h: 11 });
  });

  it('drag rect is clamped to the frame', () => {
    const r = rectFromPoints({ x: -30, y: -5 }, { x: 5000, y: 2000 }, SW, SH);
    expect(r).toEqual({ x: 0, y: 0, w: SW, h: SH });
  });

  it('same physical drag yields same source rect at different window sizes', () => {
    const target = { x: 882, y: 426, w: 51, h: 63 };
    const sizes = [
      [520, 300],
      [1100, 700],
    ];
    const out = sizes.map(([vw, vh]) => {
      const v = fitContain(SW, SH, vw, vh);
      const s = rectToScreen(v, target);
      // 用户在屏幕上从左上角拖到右下角（落在像素内部）
      const a = toSource(v, { x: s.x + 0.1 * v.scale, y: s.y + 0.1 * v.scale });
      const b = toSource(v, { x: s.x + s.w - 0.1 * v.scale, y: s.y + s.h - 0.1 * v.scale });
      return rectFromPoints(a, b, SW, SH);
    });
    expect(out[0]).toEqual(target);
    expect(out[1]).toEqual(target);
  });

  it('zoom keeps the anchor point fixed', () => {
    const v = fitContain(SW, SH, 800, 450);
    const anchor = { x: 377, y: 201 };
    const before = toSource(v, anchor);
    const z = zoomAt(v, 3.7, anchor, 0.1, 40);
    const after = toSource(z, anchor);
    expect(after.x).toBeCloseTo(before.x, 9);
    expect(after.y).toBeCloseTo(before.y, 9);
  });

  it('pan clamp never shows empty space when zoomed', () => {
    const v = { scale: 2, ox: 500, oy: -99999 };
    const c = clampPan(v, SW, SH, 800, 450);
    expect(c.ox).toBe(0);
    expect(c.oy).toBe(450 - SH * 2);
  });

  it('resize keeps the opposite edge fixed', () => {
    const r = { x: 100, y: 100, w: 50, h: 40 };
    const n = resizeRect(r, 'nw', { x: 90.4, y: 95.6 }, SW, SH);
    expect(n.x + n.w).toBe(150);
    expect(n.y + n.h).toBe(140);
    expect(n).toEqual({ x: 90, y: 96, w: 60, h: 44 });
  });

  it('handle hit-testing works in screen space', () => {
    const v = fitContain(SW, SH, 960, 540);
    const r = { x: 400, y: 200, w: 200, h: 100 };
    const s = rectToScreen(v, r);
    expect(hitHandle(v, r, { x: s.x, y: s.y })).toBe('nw');
    expect(hitHandle(v, r, { x: s.x + s.w / 2, y: s.y + s.h / 2 })).toBe('move');
    expect(hitHandle(v, r, { x: s.x + s.w + 30, y: s.y })).toBe(null);
  });
});
