/** SPEC-03/15: 配置的白屏等待以秒为单位，只有非负有限值能保存到校正时钟。 */
export function validSeedTimeDelay(seconds: number): boolean {
  return Number.isFinite(seconds) && seconds >= 0;
}
