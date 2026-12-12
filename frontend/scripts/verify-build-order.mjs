// 验证开发资源写入 public 后，四种命令顺序得到完全一致的正式 dist 资源。
import { existsSync, mkdirSync, readdirSync, rmSync, statSync, writeFileSync } from 'node:fs';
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
function manifest(dir) {
  const result = [];
  function walk(current, prefix = '') {
    for (const name of readdirSync(current).sort()) {
      const path = resolve(current, name);
      const relative = prefix ? `${prefix}/${name}` : name;
      if (statSync(path).isDirectory()) walk(path, relative);
      else result.push([relative, statSync(path).size]);
    }
  }
  walk(dir);
  return result;
}
function prepareDev() {
  mkdirSync(publicSample, { recursive: true });
  writeFileSync(resolve(publicSample, 'order-probe.txt'), 'development-only\n');
}
function build() {
  run(['build']);
  return manifest(dist);
}

const results = [];
rmSync(publicSample, { recursive: true, force: true });
results.push(['clean-checkout-build', build()]);
prepareDev();
run(['assets', '--dev']);
results.push(['dev-build', build()]);
run(['assets', '--dev']);
results.push(['build-dev-build', build()]);
results.push(['repeat-build', build()]);
const expected = JSON.stringify(results[0][1]);
for (const [name, value] of results) {
  if (JSON.stringify(value) !== expected) throw new Error(`${name} 的 dist 清单或体积与首次构建不同`);
}
if (results.some(([, value]) => value.some(([name]) => name.includes('/sample/')))) throw new Error('正式 dist 携带开发样例资源');
console.log(`构建顺序回归通过：${results.map(([name]) => name).join('、')}`);
