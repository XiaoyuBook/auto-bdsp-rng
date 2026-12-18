/** canvas 绘制用的语义色。canvas 读不到 CSS 变量，取值与 styles.css 的 :root 保持一致。 */
export const PALETTE = {
  sig: '#2ec4b0',
  sigSoft: 'rgba(46, 196, 176, 0.55)',
  gold: '#f2c14e',
  warn: '#ff9f0a',
  bad: '#ff6961',
  good: '#32d158',
  linkSoft: 'rgba(94, 164, 255, 0.6)',
} as const;
