// 自动制作宣传与教学视频用的地址参数。只影响界面呈现，不改任何配置、请求或保存的数据。

/** `?mode=record` 隐藏开发用的样例标记及规划中的游戏；`?motion=<倍率>` 缩放动效时长（0 关闭，2 放慢一倍）。 */
export function readVideoParams(search: string): { record: boolean; motion?: number } {
  const params = new URLSearchParams(search);
  const raw = params.get('motion')?.trim();
  const motion = raw ? Number(raw) : NaN;
  return { record: params.get('mode') === 'record', motion: Number.isFinite(motion) && motion >= 0 && motion <= 10 ? motion : undefined };
}
