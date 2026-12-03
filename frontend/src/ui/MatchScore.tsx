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
