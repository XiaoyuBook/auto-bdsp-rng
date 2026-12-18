// 录制宣传与教学视频用的显示开关。只影响界面呈现，不改任何配置、请求或保存的数据。

/** 地址参数：`?mode=record` 打开干净模式；`?motion=<倍率>` 缩放动效时长（0 关闭，2 放慢一倍）。 */
export function readVideoParams(search: string): { record: boolean; motion?: number } {
  const params = new URLSearchParams(search);
  const raw = params.get('motion')?.trim();
  const motion = raw ? Number(raw) : NaN;
  return { record: params.get('mode') === 'record', motion: Number.isFinite(motion) && motion >= 0 && motion <= 10 ? motion : undefined };
}

// 绝对路径的目录部分：盘符、UNC（含 \\?\ 与 \\.\ 扩展前缀）或常见的用户目录根，后接一个或多个以分隔符结尾的段。
// 段内允许空格（Program Files），不跨越冒号、引号和换行，避免吞掉后面的另一条路径或正文；
// 连续分隔符（转义后的 \\）按一个处理。
const ABS_DIR = /(?:(?<![\w\\])\\\\[?.]\\(?:UNC\\|[A-Za-z]:\\+)?|(?<![\w])[A-Za-z]:[\\/]+|(?<![\w\\])\\\\|(?<![\w.:/])\/(?:home|Users|root|mnt|tmp|var|opt)\/)(?:[^\\/\n"'<>|:*?]+[\\/]+)*/g;

/**
 * 干净模式的显示层脱敏：绝对路径只留文件名，目录（可能含用户名）换成省略号。
 * 只用于显示文本和 title，复制、打开目录、日志查询仍用原值。相对路径（脚本库内路径）保持原样。
 */
export function maskPaths(text: string): string {
  return text.replace(ABS_DIR, (dir) => (dir.includes('\\') ? '…\\' : '…/'));
}
