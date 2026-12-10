import { describe, expect, it } from 'vitest';
import type { Rect, VideoOverlay } from '../contract/types';
import { buildEyeOverlayRects, EYE_OVERLAY_COLORS, isOverlayBlinking } from './MatchScore';

const ROI: Rect = { x: 420, y: 180, w: 120, h: 90 };
const MATCH: Rect = { x: 462, y: 212, w: 32, h: 24 };

// SPEC-15 / Project_Xs: 眼睛识别框双态不变量属性测试
describe('眼睛识别框覆盖层（Project_Xs 双态）', () => {
  it('空覆盖层不产生任何框', () => {
    expect(buildEyeOverlayRects({})).toEqual([]);
    expect(buildEyeOverlayRects({ matchScore: 0.95, threshold: 0.85, blinking: false })).toEqual([]);
  });

  it('覆盖正常态与闭眼态的参数网格并保持视觉与隐藏内框不变量', () => {
    const scores = [0, 0.005, 0.01, 0.011, 0.25, 0.4, 0.401, 0.568, 0.849, 0.85, 0.942, 1];
    const thresholds = [0, 0.01, 0.35, 0.4, 0.85, 0.9, 1];
    for (const blinking of [false, true]) {
      for (const score of scores) {
        for (const threshold of thresholds) {
          const rects = buildEyeOverlayRects({
            matchRoi: ROI,
            matchAt: MATCH,
            matchScore: score,
            threshold,
            blinking,
          });
          const roiRect = rects.find((r) => r.id === 'roi');
          const eyeRect = rects.find((r) => r.id === 'm');
          expect(roiRect).toBeDefined();
          expect(roiRect!.rect).toEqual(ROI);
          expect(roiRect!.label).toBe(score.toFixed(3));
          expect(roiRect!.labelMono).toBe(true);

          if (blinking) {
            // 闭眼态：红色实线外框 + 红色左上角置信度，隐藏眼睛内框。
            expect(rects).toHaveLength(1);
            expect(eyeRect).toBeUndefined();
            expect(roiRect!.color).toBe(EYE_OVERLAY_COLORS.blink);
            expect(roiRect!.dashed).toBe(false);
            expect(roiRect!.lineWidth).toBe(2);
            expect(roiRect!.labelColor).toBe(EYE_OVERLAY_COLORS.blink);
          } else {
            // 正常态：蓝色虚线外框 + 绿色眼睛内框 + 绿色左上角置信度。
            expect(rects).toHaveLength(2);
            expect(roiRect!.color).toBe(EYE_OVERLAY_COLORS.roi);
            expect(roiRect!.dashed).toBe(true);
            expect(roiRect!.lineWidth).toBe(1.5);
            expect(roiRect!.labelColor).toBe(EYE_OVERLAY_COLORS.normal);
            expect(eyeRect).toEqual({
              id: 'm',
              rect: MATCH,
              color: EYE_OVERLAY_COLORS.normal,
              thin: true,
            });
          }
        }
      }
    }
  });

  it('后端显式 blinking 优先于回退公式（如小卡比兽低分 0.25 不误判为闭眼）', () => {
    const munchlaxLow: VideoOverlay = {
      matchRoi: ROI,
      matchAt: MATCH,
      matchScore: 0.25,
      threshold: 0.85,
      blinking: false,
    };
    expect(isOverlayBlinking(munchlaxLow)).toBe(false);
    const rects = buildEyeOverlayRects(munchlaxLow);
    expect(rects).toHaveLength(2);
    expect(rects[0].color).toBe(EYE_OVERLAY_COLORS.roi);
    expect(rects[0].labelColor).toBe(EYE_OVERLAY_COLORS.normal);
  });

  it('缺少 blinking 字段时回退到主角严格开区间 0.01 < score < threshold', () => {
    const thresholds = [0, 0.01, 0.35, 0.85, 1];
    const scores = [-0.1, 0, 0.01, 0.0101, 0.3499, 0.35, 0.8499, 0.85, 0.99, 1, Number.NaN];
    for (const threshold of thresholds) {
      for (const score of scores) {
        const expected = Number.isFinite(score) && score > 0.01 && score < threshold;
        expect(isOverlayBlinking({ matchScore: score, threshold })).toBe(expected);
      }
    }
    expect(isOverlayBlinking({ matchScore: undefined, threshold: 0.85 })).toBe(false);
    expect(isOverlayBlinking({ matchScore: 0.5, threshold: undefined })).toBe(false);
  });

  it('无有效分数时仍绘制蓝绿框但省略左上角数值标签', () => {
    for (const matchScore of [undefined, Number.NaN]) {
      const rects = buildEyeOverlayRects({ matchRoi: ROI, matchAt: MATCH, matchScore, threshold: 0.85 });
      expect(rects).toHaveLength(2);
      expect(rects[0].color).toBe(EYE_OVERLAY_COLORS.roi);
      expect(rects[0].label).toBeUndefined();
      expect(rects[1].color).toBe(EYE_OVERLAY_COLORS.normal);
    }
  });
});
