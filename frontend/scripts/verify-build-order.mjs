// 每个顺序从无 public/dist 的独立目录开始，仅共享已安装依赖，不触碰现有开发资源和截图。
import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { cpSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync, symlinkSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { resolve } from 'node:path';
import { checkRelease, releaseFiles } from './assets.mjs';

const project = resolve(import.meta.dirname, '..');
const sandbox = mkdtempSync(resolve(tmpdir(), 'bdsp-order-'));
const root = resolve(sandbox, 'frontend');
const dist = resolve(root, 'dist');
const sample = resolve(root, 'public/sample');
const probe = resolve(sample, 'order-probe.txt');
const icon = resolve(root, 'public/icon.png');
const expected = new Map();

function prepareDev(iconContents) {
  mkdirSync(sample, { recursive: true });
  writeFileSync(probe, '保留用户内容');
  // 本地替换图标或留下旧缓存时，正式包必须仍从 docs/assets 取源，开发原件也须保留。
  writeFileSync(icon, iconContents);
  execFileSync(process.execPath, ['scripts/copy-assets.mjs', '--dev'], { cwd: root, stdio: 'inherit' });
  assert.equal(readFileSync(icon, 'utf8'), iconContents);
  // 独立列出两项，避免生成器与验证器同时漏掉同一资源。
  for (const name of ['frame-cave.jpg', 'iv-species-bdsp.json']) {
    const file = resolve(sample, name);
    assert.ok(existsSync(file), `缺少开发样例 ${name}`);
    assert.ok(readFileSync(file).equals(readFileSync(resolve(project, 'sample-assets', name))), `开发资源不符 ${name}`);
  }
}

function build(order, iconContents) {
  execFileSync(process.execPath, [process.env.npm_execpath, 'run', 'build'], { cwd: root, stdio: 'inherit' });
  if (iconContents !== undefined) {
    assert.equal(readFileSync(probe, 'utf8'), '保留用户内容');
    assert.equal(readFileSync(icon, 'utf8'), iconContents);
  }
  assert.ok(readFileSync(resolve(dist, 'icon.png')).equals(readFileSync(resolve(project, '../docs/assets/app-icon.png'))), '正式图标必须来自 docs/assets/app-icon.png');
  const paths = readdirSync(dist, { recursive: true, withFileTypes: true })
    .filter((item) => item.isFile()).map((item) => resolve(item.parentPath, item.name).slice(dist.length + 1).replaceAll('\\', '/')).sort();
  checkRelease(dist, paths);
  assert.ok(paths.includes('index.html') && paths.some((name) => name.endsWith('.js')) && paths.some((name) => name.endsWith('.css')));
  const assets = releaseFiles(project);
  assert.ok(assets.some(([name]) => name.startsWith('sprites/')), '缺少正式宝可梦图标清单');
  assert.deepEqual(paths.filter((name) => name !== 'index.html' && !name.startsWith('assets/')), assets.map(([name]) => name).sort());
  for (const [name, source] of assets) assert.ok(readFileSync(resolve(dist, name)).equals(readFileSync(source)), `正式资源不符 ${name}`);
  // 文件内容和相对路径逐项比对，不能用尺寸近似代替 SHA-256。
  const manifest = new Map(paths.map((name) => [name, createHash('sha256').update(readFileSync(resolve(dist, name))).digest('hex')]));
  if (!expected.size) for (const [name, hash] of manifest) expected.set(name, hash);
  else assert.deepEqual(manifest, expected, `${order} 的文件或 SHA-256 发生变化`);
  console.log(`PASS ${order}，${paths.length} 个文件，${assets.length} 项正式资源`);
}

try {
  mkdirSync(root);
  for (const path of ['src', 'package.json', 'tsconfig.json', 'index.html', 'vite.config.ts', 'scripts', 'sample-assets']) {
    cpSync(resolve(project, path), resolve(root, path), { recursive: true });
  }
  for (const path of ['fonts', 'pokemon', 'app-icon.png']) {
    cpSync(resolve(project, '../docs/assets', path), resolve(sandbox, 'docs/assets', path), { recursive: true });
  }
  // tsc 同时检查前端测试，校准和预检回执与 Rust 场景共用。
  for (const name of ['shiny-calibration.json', 'sample-preflight.json']) {
    const fixture = `crates/core_scenarios/tests/fixtures/${name}`;
    cpSync(resolve(project, '..', fixture), resolve(sandbox, fixture));
  }
  symlinkSync(resolve(project, 'node_modules'), resolve(root, 'node_modules'), 'junction');
  build('clean → build');
  // 第二组从无构建产物、无开发资源的状态开始。
  rmSync(dist, { recursive: true });
  rmSync(resolve(root, 'public'), { recursive: true });
  prepareDev('用户自定义图标');
  build('dev → build', '用户自定义图标');
  prepareDev('旧版图标缓存');
  build('build → dev → build', '旧版图标缓存');
  build('repeated build', '旧版图标缓存');
} finally {
  // 只移除本次 mkdtemp 生成的目录，junction 本身随之解除，保留依赖源目录。
  rmSync(sandbox, { recursive: true });
}
