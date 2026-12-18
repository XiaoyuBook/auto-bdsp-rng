import { describe, expect, it } from 'vitest';
import { maskPaths, readVideoParams } from './video';

// 固定种子的线性同余生成器：失败时按 seed 和 case 序号即可重放。
function rng(seed: number) {
  let x = seed >>> 0;
  return () => (x = (Math.imul(x, 1664525) + 1013904223) >>> 0) / 2 ** 32;
}
const SEEDS = [1, 7, 20261218];
const pick = <T,>(r: () => number, xs: readonly T[]) => xs[Math.floor(r() * xs.length)];
const SEG_CHARS = 'abcxyzABC_-.0123456789 中文用户';
const seg = (r: () => number) => {
  const n = 1 + Math.floor(r() * 8);
  let s = '';
  for (let i = 0; i < n; i++) s += pick(r, [...SEG_CHARS]);
  return s.trim() || 'd';
};
const PREFIX = ['保存到 ', '停机帧：', '', '目录 ', '「'] as const;
const SUFFIX = ['', '，请查看', ' 已写入', '」', '\n下一行'] as const;

describe('maskPaths：干净模式只留文件名', () => {
  it('原始样例：日志目录与停机帧路径不显示用户名', () => {
    expect(maskPaths('C:\\Users\\xiaoyu\\AppData\\Local\\auto-bdsp-rng\\logs')).toBe('…\\logs');
    expect(maskPaths('已保存 C:\\Users\\xiaoyu\\Videos\\stop 1.png，可在轮次记录查看')).toBe('已保存 …\\stop 1.png，可在轮次记录查看');
    expect(maskPaths('/home/xy/project/frame.png')).toBe('…/frame.png');
    expect(maskPaths('\\\\nas\\share\\clip.mp4')).toBe('…\\clip.mp4');
    expect(maskPaths('C:\\\\Users\\\\xiaoyu\\\\a.txt')).toBe('…\\a.txt');
    // 审查反例：扩展 UNC 与扩展盘符前缀也要隐藏服务器、共享名和用户目录。
    expect(maskPaths('\\\\?\\UNC\\server\\share\\clip.mp4')).toBe('…\\clip.mp4');
    expect(maskPaths('\\\\?\\C:\\Users\\xiaoyu\\a.txt')).toBe('…\\a.txt');
    expect(maskPaths('\\\\.\\D:\\logs\\b.log')).toBe('…\\b.log');
  });

  it('相对路径、网址、时间与普通文本保持原样', () => {
    for (const text of ['我的/新脚本.txt', 'script/阿尔宙斯.txt', 'https://github.com/a/b/USAGE.md', '12:30:05', '1/2/3', 'Adv 2 485 · 内敛', '']) {
      expect(maskPaths(text)).toBe(text);
    }
  });

  it('随机绝对路径：目录段全部隐藏，文件名与前后文保留，且幂等', () => {
    for (const seed of SEEDS) {
      const r = rng(seed);
      for (let i = 0; i < 400; i++) {
        const win = r() < 0.6;
        const user = `U${seed}x${i}`;
        const dirs = [user, ...Array.from({ length: Math.floor(r() * 4) }, () => seg(r))];
        const file = `${seg(r)}.png`.replace(/^[ .]+/, 'f');
        const sep = win ? (r() < 0.2 ? '\\\\' : '\\') : '/';
        const ext = win && sep === '\\' ? pick(r, ['', '', '\\\\?\\', '\\\\.\\', '\\\\?\\UNC\\srv\\']) : '';
        const root = win ? `${ext.endsWith('UNC\\srv\\') ? ext : `${ext}${pick(r, ['C', 'D', 'e'])}:${sep}`}Users${sep}` : '/home/';
        const before = pick(r, PREFIX);
        const after = pick(r, SUFFIX);
        const text = `${before}${root}${dirs.join(sep)}${sep}${file}${after}`;
        const out = maskPaths(text);
        const ctx = `seed=${seed} case=${i} text=${JSON.stringify(text)} out=${JSON.stringify(out)}`;
        expect(out, ctx).not.toContain(user);
        expect(out, ctx).toBe(`${before}…${win ? '\\' : '/'}${file}${after}`);
        expect(maskPaths(out), ctx).toBe(out);
      }
    }
  });

  it('一段文本里的两条路径分别脱敏', () => {
    expect(maskPaths('从 C:\\Users\\a\\x.txt 复制到 D:\\backup\\b\\y.txt')).toBe('从 …\\x.txt 复制到 …\\y.txt');
  });
});

describe('readVideoParams', () => {
  it('mode=record 打开干净模式，其他值不打开', () => {
    expect(readVideoParams('?mode=record').record).toBe(true);
    expect(readVideoParams('?scene=waiting&mode=record&motion=0').record).toBe(true);
    for (const search of ['', '?mode=Record', '?mode=', '?record=1']) expect(readVideoParams(search).record).toBe(false);
  });

  it('motion 只接受 0–10 的有限数', () => {
    expect(readVideoParams('?motion=0').motion).toBe(0);
    expect(readVideoParams('?motion=2').motion).toBe(2);
    expect(readVideoParams('?motion=0.5').motion).toBe(0.5);
    for (const search of ['', '?motion=', '?motion=abc', '?motion=-1', '?motion=11', '?motion=Infinity']) expect(readVideoParams(search).motion).toBeUndefined();
  });
});
