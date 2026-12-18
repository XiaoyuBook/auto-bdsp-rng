import { expect, it } from 'vitest';
import { placePopover, POP_GAP, POP_W, type Place } from './ScriptPicker';

type Rect = { left: number; right: number; top: number; bottom: number };

/** 按浮层摆放结果算出它实际占的矩形，高度取上限（列表很长时）。 */
function popRect(r: Rect, place: Place): Rect {
  const width = Math.max(r.right - r.left, POP_W);
  const left = place.end ? r.right - width : r.left;
  const top = place.up ? r.top - POP_GAP - place.maxH : r.bottom + POP_GAP;
  return { left, right: left + width, top, bottom: top + place.maxH };
}

function rng(seed: number) {
  let x = seed >>> 0;
  return (n: number) => Math.floor(((x = (Math.imul(x, 1664525) + 1013904223) >>> 0) / 2 ** 32) * n);
}

function check(r: Rect, box: Rect) {
  const place = placePopover(r, box);
  const pop = popRect(r, place);
  const width = Math.max(r.right - r.left, POP_W);
  const label = JSON.stringify({ r, box, place });
  // 左对齐或右对齐至少一种放得下时，浮层不越出可见区域左右边。
  if (r.left + width <= box.right || r.right - width >= box.left) {
    expect(pop.left, label).toBeGreaterThanOrEqual(box.left);
    expect(pop.right, label).toBeLessThanOrEqual(box.right);
  }
  // 上下至少一侧有 160 像素时，浮层不越出可见区域上下边，也不盖住按钮。
  if (Math.max(box.bottom - r.bottom, r.top - box.top) - POP_GAP >= 160) {
    expect(pop.top, label).toBeGreaterThanOrEqual(box.top);
    expect(pop.bottom, label).toBeLessThanOrEqual(box.bottom);
    expect(pop.bottom <= r.top || pop.top >= r.bottom, label).toBe(true);
  }
}

// 原反例（实机截图）：右列「测种脚本」靠近页面右缘和底部操作栏，浮层向右越出页面被裁掉、向下压住操作栏。
it('脚本选择浮层在页面右下角时向左、向上展开，不被裁掉', () => {
  const r = { left: 631, right: 809, top: 400, bottom: 433 };
  const box = { left: 0, right: 820, top: 40, bottom: 620 };
  expect(placePopover(r, box)).toMatchObject({ end: true, up: true });
  check(r, box);
});

it.each([1, 7, 20261219])('脚本选择浮层总在可见区域内（种子 %i）', (seed) => {
  const next = rng(seed);
  for (let n = 0; n < 3000; n++) {
    const box = { left: next(400), top: next(200), right: 0, bottom: 0 };
    box.right = box.left + 200 + next(1400);
    box.bottom = box.top + 160 + next(900);
    const width = 100 + next(Math.min(400, box.right - box.left - 100));
    const height = 24 + next(24);
    const left = box.left + next(box.right - box.left - width + 1);
    const top = box.top + next(Math.max(1, box.bottom - box.top - height));
    check({ left, right: left + width, top, bottom: top + height }, box);
  }
});
