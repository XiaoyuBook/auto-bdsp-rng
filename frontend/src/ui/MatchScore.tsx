import type { VideoOverlay } from '../contract/types';
import type { StageRect } from './VideoStage';
import { PALETTE } from './palette';

/** 与 styles.css 夜间观测台语义色对齐的眼睛识别框配色。 */
export const EYE_OVERLAY_COLORS = {
  /** 外框（搜索区 ROI）常态蓝色，兼顾暗/亮游戏场景可读性 */
  roi: '#58a6ff',
  /** 正常（非闭眼）状态：眼睛内框与左上角置信度标签均为绿色（--good） */
  normal: PALETTE.good,
  /** 闭眼状态：外框高亮与左上角置信度标签均为红色（--bad） */
  blink: PALETTE.bad,
} as const;

/**
 * 匹配分数的统一显示规则：
 * - 没有有效分数（模板未就绪、ROI 太小、尚未计算）→「待匹配」，不着色；
 * - 有分数（包括 0）→ 按实际值显示三位小数，并与实际阈值比较着色。
 */
export function scoreView(score: number | undefined, threshold: number | undefined, reason?: string) {
  if (score === undefined || score === null || Number.isNaN(score)) {
    return { text: '待匹配', cls: 'dim', tone: 'none' as const, title: reason ?? '还没有有效的匹配分数' };
  }
  const text = score.toFixed(3);
  if (threshold === undefined) return { text, cls: '', tone: 'none' as const, title: '阈值未知' };
  const ok = score >= threshold;
  return { text, cls: ok ? 'good-t' : 'bad-t', tone: ok ? ('good' as const) : ('bad' as const), title: ok ? `不低于阈值 ${threshold.toFixed(2)}` : `低于阈值 ${threshold.toFixed(2)}` };
}

/**
 * 判断覆盖层本帧是否处于 Project_Xs 闭眼态。
 * 优先采用后端同源的 `blinking`（已区分主角 0.01 与小卡比兽 0.40 下界）；
 * 仅在缺少该字段的旧/样例事件中回退到主角区间 `0.01 < score < threshold`。
 */
export function isOverlayBlinking(overlay: Pick<VideoOverlay, 'blinking' | 'matchScore' | 'threshold'>): boolean {
  if (typeof overlay.blinking === 'boolean') return overlay.blinking;
  const { matchScore: score, threshold } = overlay;
  return score !== undefined && threshold !== undefined && Number.isFinite(score) && Number.isFinite(threshold)
    && score > 0.01 && score < threshold;
}

/**
 * 按 Project_Xs 双态规则构建视频画面上的眼睛识别框：
 * - 正常态：蓝色 ROI 外框 + 绿色眼睛内框（matchAt），外框左上角显示绿色三位小数置信度；
 * - 闭眼态：隐藏飘移的眼睛内框，ROI 外框切为红色高亮，左上角显示红色三位小数置信度。
 */
export function buildEyeOverlayRects(
  overlay: Pick<VideoOverlay, 'matchRoi' | 'matchAt' | 'matchScore' | 'threshold' | 'blinking'>,
): StageRect[] {
  if (!overlay.matchRoi && !overlay.matchAt) return [];
  const hasScore = overlay.matchScore !== undefined && overlay.matchScore !== null && Number.isFinite(overlay.matchScore);
  const scoreLabel = hasScore ? overlay.matchScore!.toFixed(3) : undefined;
  const blinking = isOverlayBlinking(overlay);
  const statusColor = blinking ? EYE_OVERLAY_COLORS.blink : EYE_OVERLAY_COLORS.normal;
  const rects: StageRect[] = [];

  if (overlay.matchRoi) {
    rects.push({
      id: 'roi',
      rect: overlay.matchRoi,
      color: blinking ? EYE_OVERLAY_COLORS.blink : EYE_OVERLAY_COLORS.roi,
      dashed: !blinking,
      lineWidth: blinking ? 2 : 1.5,
      label: scoreLabel,
      labelColor: statusColor,
      labelMono: true,
    });
  }

  // SPEC-15 / Project_Xs: 闭眼区间仅高亮外框、隐藏内框，避免低分误匹配框在 ROI 内乱跳误导玩家。
  if (overlay.matchAt && !blinking) {
    rects.push({
      id: 'm',
      rect: overlay.matchAt,
      color: EYE_OVERLAY_COLORS.normal,
      thin: true,
      ...(overlay.matchRoi ? {} : { label: scoreLabel, labelColor: statusColor, labelMono: true }),
    });
  }

  return rects;
}
