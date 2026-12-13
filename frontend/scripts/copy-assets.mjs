// 校验前端运行所需的静态资源。字体、图标与宝可梦图标与仓库 docs/assets 相同，不重复入库：
// 缺失时从 docs/assets 补齐；若前端被单独拷出，则仅给出提示，界面回退到系统字体/占位图标，不阻断启动。
import { existsSync, mkdirSync, copyFileSync, readdirSync, rmSync } from 'node:fs';
import { resolve, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';

const root = resolve(dirname(fileURLToPath(import.meta.url)), '..');
const pub = resolve(root, 'public');
const docs = resolve(root, '..', 'docs', 'assets');

const wanted = [
  ['fonts/MiSans-Regular.otf', 'fonts/MiSans-Regular.otf'],
  ['fonts/MiSans-Medium.otf', 'fonts/MiSans-Medium.otf'],
  ['fonts/MiSans-LICENSE.pdf', 'fonts/MiSans-LICENSE.pdf'],
  ['icon.png', 'app-icon.png'],
];

let missing = 0;
for (const [dst, src] of wanted) {
  const target = resolve(pub, dst);
  if (existsSync(target)) continue;
  const from = resolve(docs, src);
  if (existsSync(from)) {
    mkdirSync(dirname(target), { recursive: true });
    copyFileSync(from, target);
    console.log(`[assets] 已补齐 ${dst}`);
  } else {
    missing++;
    console.warn(`[assets] 缺少 ${dst}，界面将使用系统字体/占位图标`);
  }
}
const spr = resolve(pub, 'sprites');
if (!existsSync(spr) || readdirSync(spr).length === 0) {
  const from = resolve(docs, 'pokemon');
  if (existsSync(from)) {
    mkdirSync(spr, { recursive: true });
    for (const f of readdirSync(from)) if (f.endsWith('.png')) copyFileSync(resolve(from, f), resolve(spr, f));
    console.log('[assets] 已补齐宝可梦图标');
  }
}
const devSample = process.argv.includes('--dev');
const samplePublic = resolve(pub, 'sample');
// 仅清理本项目生成的样例文件，保留玩家放入 public/sample 的其它内容。
const generatedSampleFiles = ['frame-cave.jpg', 'iv-species-bdsp.json', 'order-probe.txt'];
if (devSample) {
  const sample = resolve(root, 'sample-assets');
  if (existsSync(sample)) {
    mkdirSync(samplePublic, { recursive: true });
    for (const file of readdirSync(sample)) copyFileSync(resolve(sample, file), resolve(samplePublic, file));
    console.log('[assets] 已补齐开发样例资源');
  }
} else if (existsSync(samplePublic)) {
  // 正式构建前清理开发样例，避免 dev -> build 顺序把样例带入 dist。
  let cleaned = 0;
  for (const file of generatedSampleFiles) {
    const target = resolve(samplePublic, file);
    if (existsSync(target)) { rmSync(target); cleaned++; }
  }
  if (readdirSync(samplePublic).length === 0) rmSync(samplePublic, { recursive: true });
  if (cleaned) console.log(`[assets] 已清理 ${cleaned} 个开发样例资源`);
}

if (!missing) console.log('[assets] 静态资源就绪');
