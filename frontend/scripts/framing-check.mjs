// 两套走查共用画布就绪条件；此函数由 Playwright 传入页面执行，不捕获 Node 上下文。
export function roiFocused(win = window) {
  const stage = win.__framingStage?.current;
  const roi = win.__store.getState().framing?.roi;
  const bounds = win.document.querySelector('[data-testid=framing] canvas')?.getBoundingClientRect();
  const view = stage?.view();
  if (!view || !stage.displayedFrame() || !bounds || !roi) return false;
  // 抓拍回执后还会异步聚焦。选框两侧各留 90% 空间，至少一边刚好充满视口，允许 1 个 CSS 像素取整差。
  const width = roi.w * 2.8 * view.scale;
  const height = roi.h * 2.8 * view.scale;
  return Math.abs(Math.min(bounds.width - width, bounds.height - height)) <= 1;
}

// 眼睛范围正确时，阈值和判定必须同时与样例一致。
export function stableMatch(score, threshold, verdict) {
  return /^(0\.\d{3}|1\.000)$/.test(score) && Number(score) >= 0.84
    && threshold.trim() === '/ 0.80' && verdict.startsWith('匹配稳定');
}
