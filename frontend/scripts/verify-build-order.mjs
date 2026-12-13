// 验证开发资源写入 public 后，四种命令顺序得到完全一致的正式 dist 资源。
import { createHash } from 'node:crypto';
import { existsSync, mkdirSync, readdirSync, readFileSync, rmSync, statSync, writeFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { execFileSync } from 'node:child_process';

const root = resolve(import.meta.dirname, '..');
const publicSample = resolve(root, 'public', 'sample');
const dist = resolve(root, 'dist');
const npm = process.platform === 'win32' ? 'npm.cmd' : 'npm';

function run(args) {
  const [command, ...rest] = args;
  execFileSync(npm, ['run', command, ...rest], { cwd: root, stdio: 'inherit', shell: process.platform === 'win32' });
}
function runNode(script, ...args) {
  execFileSync(process.execPath, [script, ...args], { cwd: root, stdio: 'inherit' });
}
function manifest(dir) {
  const result = [];
  function walk(current, prefix = '') {
    for (const name of readdirSync(current).sort()) {
      const path = resolve(current, name);
      const relative = prefix ? `${prefix}/${name}` : name;
      if (statSync(path).isDirectory()) walk(path, relative);
      else result.push([relative, statSync(path).size, createHash('sha256').update(requireFile(path)).digest('hex')]);
    }
  }
  walk(dir);
  return result;
}
function requireFile(path) {
  // 动态导入会使脚本在 Node ESM 下失去同步读接口，这里使用原生同步读取。
  return readFileSync(path);
}
function prepareDev() {
  mkdirSync(publicSample, { recursive: true });
  writeFileSync(resolve(publicSample, 'order-probe.txt'), 'development-only\n');
  runNode(resolve(root, 'scripts', 'copy-assets.mjs'), '--dev');
  for (const name of ['frame-cave.jpg', 'iv-species-bdsp.json', 'order-probe.txt']) {
    if (!existsSync(resolve(publicSample, name))) throw new Error(`开发样例资源缺失：public/sample/${name}`);
  }
}
function build() {
  run(['build']);
  return manifest(dist);
}
function assertProduction(manifestEntries) {
  const jsFiles = manifestEntries
    .map(([name]) => name)
    .filter((name) => name.endsWith('.js'));
  const forbidden = ['SampleBackend', 'estimateHuntDelay', 'window.__store', 'frame-cave.jpg', 'iv-species-bdsp.json'];
  for (const name of jsFiles) {
    const text = readFileSync(resolve(dist, name), 'utf8');
    for (const token of forbidden) {
      if (text.includes(token)) throw new Error(`正式 JS ${name} 包含开发专用内容：${token}`);
    }
  }
  if (manifestEntries.some(([name]) => name === 'sample' || name.startsWith('sample/'))) {
    throw new Error('正式 dist 携带开发样例资源');
  }
}

const results = [];
// 由正式 assets 脚本按文件白名单清理，避免删掉用户放入的未知样例资源。
runNode(resolve(root, 'scripts', 'copy-assets.mjs'));
results.push(['clean-checkout-build', build()]);
prepareDev();
results.push(['dev-build', build()]);
prepareDev();
results.push(['build-dev-build', build()]);
results.push(['repeat-build', build()]);
const expected = JSON.stringify(results[0][1]);
for (const [name, value] of results) {
  if (JSON.stringify(value) !== expected) throw new Error(`${name} 的 dist 清单或体积与首次构建不同`);
}
if (results.some(([, value]) => value.some(([name]) => name === 'sample' || name.startsWith('sample/')))) throw new Error('正式 dist 携带开发样例资源');
for (const [, value] of results) assertProduction(value);
console.log(`构建顺序回归通过：${results.map(([name]) => name).join('、')}`);
