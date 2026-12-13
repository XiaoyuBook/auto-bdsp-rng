// 开发可单独使用前端源码，仓库静态资源缺失时提示；正式构建按同一清单打包。
import { constants, copyFileSync, existsSync, mkdirSync, readFileSync } from 'node:fs';
import { resolve, dirname } from 'node:path';
import { demoFiles, releaseFiles } from './assets.mjs';

const root = resolve(import.meta.dirname, '..');
for (const [name, source] of releaseFiles(root)) {
  const target = resolve(root, 'public', name);
  if (existsSync(target)) continue;
  if (!existsSync(source)) {
    console.warn(`[assets] 缺少 ${name}，开发界面将使用系统字体/占位图标`);
    continue;
  }
  mkdirSync(dirname(target), { recursive: true });
  copyFileSync(source, target, constants.COPYFILE_EXCL);
}

// 构建和测试均无权删除 public/sample 内容。开发遇到用户同名文件时也保留原件。
if (process.argv.includes('--dev')) {
  const sample = resolve(root, 'public/sample');
  mkdirSync(sample, { recursive: true });
  for (const name of demoFiles) {
    const source = resolve(root, 'sample-assets', name);
    const target = resolve(sample, name);
    if (!existsSync(target)) copyFileSync(source, target, constants.COPYFILE_EXCL);
    else if (!readFileSync(target).equals(readFileSync(source))) throw new Error(`请备份并移走同名文件 ${target}`);
  }
  console.log('[assets] 开发样例就绪');
}
