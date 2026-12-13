import assert from 'node:assert/strict';
import { test } from 'node:test';
import { cpSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { execFileSync } from 'node:child_process';
import { tmpdir } from 'node:os';
import { resolve } from 'node:path';

// 真实执行资源脚本，覆盖旧脚本误删 order-probe.txt 及用户同名样例的反例。
test('资源准备保留 public/sample 中已有的每个文件', (t) => {
  const root = mkdtempSync(resolve(tmpdir(), 'bdsp-assets-'));
  t.after(() => rmSync(root, { recursive: true }));
  const sample = resolve(root, 'public/sample');
  mkdirSync(sample, { recursive: true });
  cpSync(import.meta.dirname, resolve(root, 'scripts'), { recursive: true });
  cpSync(resolve(import.meta.dirname, '../sample-assets'), resolve(root, 'sample-assets'), { recursive: true });
  const names = ['order-probe.txt', 'frame-cave.jpg', 'iv-species-bdsp.json', 'notes.txt'];
  for (const name of names) writeFileSync(resolve(sample, name), `用户数据 ${name}`);
  const prepare = (...args) => execFileSync(process.execPath, ['scripts/copy-assets.mjs', ...args], { cwd: root, stdio: 'pipe' });
  const check = () => {
    for (const name of names) assert.equal(readFileSync(resolve(sample, name), 'utf8'), `用户数据 ${name}`);
  };
  prepare();
  check();
  assert.throws(() => prepare('--dev'), /同名文件/);
  check();
});

import { checkRelease } from './assets.mjs';

// 同时覆盖根目录和嵌套目录；污染放在第二个分块，以免只查入口文件时误报通过。
test('任意路径的样例资源及非入口脚本内的开发内容均被拒绝', (t) => {
  const dist = mkdtempSync(resolve(tmpdir(), 'bdsp-dist-'));
  t.after(() => rmSync(dist, { recursive: true }));
  for (const path of ['sample/test.txt', 'assets/sample/probe.png', 'frame-cave.jpg', 'data/iv-species-bdsp.json']) {
    assert.throws(() => checkRelease(dist, [path]), /开发资源/);
  }
  const paths = ['entry.js', 'lazy.js', 'aux.mjs'];
  for (const path of paths) writeFileSync(resolve(dist, path), 'export default 1;');
  checkRelease(dist, paths);
  for (const path of paths) {
    for (const token of ['window.__store', 'SampleBackend', 'estimateHuntDelay', '开发预览 · 场景回放']) {
      writeFileSync(resolve(dist, path), token);
      assert.throws(() => checkRelease(dist, paths), /开发内容/);
    }
    writeFileSync(resolve(dist, path), 'export default 1;');
  }
});
