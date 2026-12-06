/**
 * 伊机控搜图标签（.IL）的前端规则：方法说明、名称校验与几何检查。
 * 与 crates/ecs_assets/src/label.rs、crates/vision_ops/src/image_label.rs 保持一致；
 * 后端仍会重复校验，这里只用于即时提示。
 */
import type { ImageLabel, Rect } from '../contract/types';

export interface LabelMethod {
  id: number;
  name: string;
  /** 给玩家看的简短说明 */
  hint: string;
  /** 兼容模式（生产环境）下是否可用；不可用的方法始终返回 0 */
  supported: boolean;
  /** 分数方向说明 */
  score: string;
}

export const OCR_METHOD = 107;

export const LABEL_METHODS: LabelMethod[] = [
  { id: 1, name: '平方差（归一化）', hint: '伊机控默认方法，适合大部分固定图标与文字框。', supported: true, score: '越像越接近 100' },
  { id: 5, name: '相关系数（归一化）', hint: '对亮度整体变化更稳，适合画面明暗会变化的场景。', supported: true, score: '越像越接近 100' },
  { id: 3, name: '互相关（归一化）', hint: '对亮色区域敏感，适合高亮图标。', supported: true, score: '越像越接近 100' },
  { id: 0, name: '平方差', hint: '未归一化，分数随模板大小变化，一般不推荐。', supported: true, score: '依模板大小而定' },
  { id: 2, name: '互相关', hint: '未归一化，一般不推荐。', supported: true, score: '依模板大小而定' },
  { id: 4, name: '相关系数', hint: '未归一化，一般不推荐。', supported: true, score: '依模板大小而定' },
  { id: 11, name: '边缘检测 XY', hint: '先提取 Sobel 边缘再匹配，适合轮廓明显、颜色多变的目标。', supported: true, score: '越像越接近 100' },
  { id: 12, name: '边缘检测 Laplacian', hint: '先提取拉普拉斯边缘再匹配。', supported: true, score: '越像越接近 100' },
  { id: OCR_METHOD, name: '文字识别', hint: '识别目标区域内的文字，按与期望文字的相似度乘以识别置信度打分。', supported: true, score: '完全一致且置信度高时接近 100' },
  { id: 6, name: '严格匹配', hint: '扩展模式方法，兼容模式下始终返回 0。', supported: false, score: '—' },
  { id: 7, name: '随机严格匹配', hint: '扩展模式方法，兼容模式下始终返回 0。', supported: false, score: '—' },
  { id: 8, name: '透明度差异', hint: '扩展模式方法，兼容模式下始终返回 0。', supported: false, score: '—' },
  { id: 9, name: '相似匹配', hint: '扩展模式方法，兼容模式下始终返回 0。', supported: false, score: '—' },
  { id: 13, name: '边缘检测 Canny', hint: '扩展模式方法，兼容模式下始终返回 0。', supported: false, score: '—' },
  { id: 14, name: '保留方法 14', hint: '兼容旧标签的编号，始终返回 0。', supported: false, score: '—' },
];

export const methodInfo = (id: number) => LABEL_METHODS.find((m) => m.id === id);

/** 标签名规则与脚本解析器一致：文字（含中文）、数字、下划线。 */
const NAME_RE = /^[\p{L}\p{N}_]+$/u;

export function nameProblem(name: string, others: string[] = []): string | null {
  const value = name.trim();
  if (!value) return '请填写标签名。';
  if (value !== name) return '标签名首尾不能有空格。';
  if (!NAME_RE.test(value)) return '标签名只能包含文字、数字和下划线。';
  if (value.length > 40) return '标签名不能超过 40 个字符。';
  if (others.includes(value)) return `已存在名为「${value}」的标签。`;
  return null;
}

const hasArea = (r: Rect) => r.w > 0 && r.h > 0;
export const contains = (outer: Rect, inner: Rect) =>
  inner.x >= outer.x && inner.y >= outer.y && inner.x + inner.w <= outer.x + outer.w && inner.y + inner.h <= outer.y + outer.h;

/** 返回阻止保存的问题；为空表示可以保存。 */
export function labelProblems(label: ImageLabel, opts: { hasTemplate: boolean; others?: string[] }): string[] {
  const out: string[] = [];
  const name = nameProblem(label.name, opts.others);
  if (name) out.push(name);
  if (!methodInfo(label.method)) out.push('未知的搜索方法。');
  if (!hasArea(label.range)) out.push('请框选搜索范围。');
  if (!hasArea(label.target)) out.push(label.method === OCR_METHOD ? '请框选文字区域。' : '请框选目标区域。');
  else if (hasArea(label.range) && !contains(label.range, label.target)) out.push('目标区域必须位于搜索范围内。');
  if (label.method === OCR_METHOD) {
    if (!label.text?.trim()) out.push('请填写期望识别的文字。');
  } else if (!opts.hasTemplate) out.push('请从当前画面截取模板。');
  return out;
}

/** 按目标四周各扩 pad 源像素生成搜索范围，并裁剪到画面内。 */
export function padRange(target: Rect, pad: number, bounds: { w: number; h: number }): Rect {
  const x = Math.max(0, target.x - pad);
  const y = Math.max(0, target.y - pad);
  const x2 = Math.min(bounds.w, target.x + target.w + pad);
  const y2 = Math.min(bounds.h, target.y + target.h + pad);
  return { x, y, w: Math.max(0, x2 - x), h: Math.max(0, y2 - y) };
}

/** 新建标签时的空白值 */
export const emptyLabel = (name = ''): ImageLabel => ({
  name, method: 1, range: { x: 0, y: 0, w: 0, h: 0 }, target: { x: 0, y: 0, w: 0, h: 0 },
});

/** 判断编辑内容是否与已保存版本不同（忽略只读字段）。 */
export function labelDirty(a: ImageLabel, b: ImageLabel | undefined) {
  if (!b) return true;
  const same = (x: Rect, y: Rect) => x.x === y.x && x.y === y.y && x.w === y.w && x.h === y.h;
  return a.name !== b.name || a.method !== b.method || !same(a.range, b.range) || !same(a.target, b.target)
    || (a.method === OCR_METHOD && (a.text ?? '') !== (b.text ?? ''));
}
