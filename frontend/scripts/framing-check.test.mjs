import assert from 'node:assert/strict';
import { test } from 'node:test';
import { roiFocused, stableMatch } from './framing-check.mjs';

// 抓拍前已显示适配全图，不能因 scale > 0.1 就在自动聚焦前开始拖动。
test('画布须已绘制静帧并放大到当前眼睛范围', () => {
  for (const width of [320, 420, 600, 700]) for (const height of [240, 480]) {
    const roi = { x: 840, y: 392, w: 250, h: 128 };
    const frame = { sourceWidth: 1920, sourceHeight: 1080 };
    const bounds = { width, height };
    const fit = Math.min(width / 1920, height / 1080);
    const stage = { view: () => ({ scale: fit, ox: width / 2 - 965 * fit, oy: height / 2 - 456 * fit }), displayedFrame: () => frame };
    const win = { __framingStage: { current: stage }, __store: { getState: () => ({ framing: { roi } }) },
      document: { querySelector: () => ({ getBoundingClientRect: () => bounds }) } };
    assert.equal(roiFocused(win), false);
    // SPEC-15：高度与宽度各自受限时，比例正确但偏移半幅的旧视图都不能通过。
    const scale = Math.min(width / 700, bounds.height / (128 * 2.8));
    const ox = width / 2 - 965 * scale;
    // 320×480 恰好需要贴住上边缘，其余尺寸可居中。
    const oy = width === 320 && height === 480 ? 0 : height / 2 - 456 * scale;
    for (const [dx, dy] of [[width / 2, 0], [0, bounds.height / 2], [width / 2, bounds.height / 2], [0, 0]]) {
      stage.view = () => ({ scale, ox: ox + dx, oy: oy + dy });
      assert.equal(roiFocused(win), !dx && !dy);
    }
    stage.displayedFrame = () => null;
    assert.equal(roiFocused(win), false);
  }
});

// 防止分数或低分提示恰好出现 0.80 时被误算为阈值和稳定匹配同时通过。
test('只接受阈值 0.80 且判定为匹配稳定的结果', () => {
  for (const score of ['0.801', '0.980', '1.000']) {
    for (const threshold of ['/ 0.75', '/ 0.80', '/ 0.81']) {
      assert.equal(stableMatch(score, threshold, '低于阈值 0.80。'), false);
      assert.equal(stableMatch(score, threshold, '匹配稳定，比阈值高 0.180。'), threshold === '/ 0.80' && score !== '0.801');
    }
  }
});
