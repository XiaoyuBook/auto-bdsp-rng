const assert = require('node:assert/strict');
const { EventEmitter } = require('node:events');
const fs = require('node:fs/promises');
const path = require('node:path');
const { test } = require('node:test');
const { createGamepadNotify } = require('../src/gamepad-notify-service.cjs');

const directory = path.join(__dirname, '..', '.test-output');

async function fixture(t, overrides = {}) {
  await fs.mkdir(directory, { recursive: true });
  const userData = await fs.mkdtemp(path.join(directory, 'gamepad-'));
  t.after(() => fs.rm(userData, { recursive: true, force: true }));
  const calls = [];
  const nativeNotifications = [];
  const opened = [];
  const options = {
    userData,
    devices: { async request(...args) { calls.push(args); } },
    app: { getVersion: () => '0.2.0', getName: () => 'Auto BDSP RNG', isPackaged: true },
    Notification: class extends EventEmitter {
      static isSupported() { return true; }
      constructor(options) { super(); this.options = options; }
      show() { nativeNotifications.push(this.options); this.emit('show'); }
    },
    shell: { async openExternal(url) { opened.push(url); }, async openPath(path) { opened.push(path); return ''; } },
    ...overrides,
  };
  return { calls, nativeNotifications, opened, userData, options, service: createGamepadNotify(options) };
}

const release = (tag_name, overrides = {}) => ({
  tag_name, assets: [{ name: `Auto-BDSP-RNG-${tag_name.replace(/^v/, '')}-win-x64.zip` }],
  body: `${tag_name} notes`, ...overrides,
});

test('virtual pad delegates physical presses and neutral release through the device service', async t => {
  let allowed = true;
  const { service, calls } = await fixture(t, { canUseManual: () => allowed });
  await service.request('controller.key', { key: 'A', pressed: true });
  await service.request('controller.key', { key: 'UP_RIGHT', pressed: true });
  allowed = false;
  await assert.rejects(service.request('controller.key', { key: 'X', pressed: true }), /自动任务/);
  await service.request('controller.key', { key: 'A', pressed: false });
  await service.request('controller.release');
  await service.release();
  service.onDeviceLost('video');
  service.onDeviceLost('controller');
  await assert.rejects(service.request('controller.key', { key: 'invalid', pressed: true }), /按键/);
  assert.deepEqual(calls, [
    ['controller.key', { key: 'A', pressed: true }], ['controller.key', { key: 'UP_RIGHT', pressed: true }],
    ['controller.key', { key: 'A', pressed: false }], ['controller.release', {}],
    ['controller.release', {}], ['controller.release', {}],
  ]);
});

test('virtual pad propagates disconnected or busy errors from the controller', async t => {
  const disconnected = Object.assign(new Error('请先连接伊机控。'), { code: 'NOT_CONNECTED' });
  const { service } = await fixture(t, { devices: { async request() { throw disconnected; } } });
  await assert.rejects(service.request('controller.key', { key: 'A', pressed: true }), { code: 'NOT_CONNECTED' });
  service.onDeviceLost('video');
});

test('keyboard mapping defaults, normalizes input, persists and keeps the previous valid mapping after rejection', async t => {
  const { service, options, userData } = await fixture(t);
  const defaults = await service.request('controller.getKeymap');
  assert.equal(defaults.mapping.l, 'A');
  assert.equal(defaults.mapping.arrowup, 'UP');
  defaults.mapping.l = 'B';
  assert.equal((await service.request('controller.getKeymap')).mapping.l, 'A');
  const mapping = { z: 'B', arrowup: 'A', ' ': 'RCLICK' };
  assert.deepEqual(await service.request('controller.saveKeymap', { mapping: { Z: 'B', ArrowUp: 'A', ' ': 'RCLICK' } }), { mapping });
  for (const invalid of [{ Z: 'B', z: 'A' }, { z: 'invalid' }, { Escape: 'A' }, JSON.parse('{"__proto__":"A"}')]) {
    await assert.rejects(service.request('controller.saveKeymap', { mapping: invalid }), /不支持或重复/);
  }
  assert.deepEqual(await createGamepadNotify(options).request('controller.getKeymap'), { mapping });
  const entries = await fs.readdir(userData);
  assert.deepEqual(entries, ['controller-keymap.json']);
  await fs.writeFile(path.join(userData, entries[0]), '{broken');
  assert.equal((await createGamepadNotify(options).request('controller.getKeymap')).mapping.l, 'A');
});

test('native notification acknowledges display and optionally delivers automation results', async t => {
  const { service, nativeNotifications, options } = await fixture(t);
  const normalStop = { type: 'run.stopped', report: { code: 'user', title: '已停止' } };
  const guardStop = { type: 'run.stopped', report: { code: 'reverseGuard', title: '反查保护', detail: '唯一闪' } };
  const done = { type: 'naming.result', result: { status: 'done', targetTid: 12 } };
  assert.deepEqual(await service.request('notify.getSettings'), { enabled: false });
  service.onEvent(guardStop);
  assert.equal(nativeNotifications.length, 0);
  assert.deepEqual(await service.request('notify.test'), { ok: true });
  assert.deepEqual(await service.request('notify.saveSettings', { enabled: true }), { enabled: true });
  assert.deepEqual(await createGamepadNotify(options).request('notify.getSettings'), { enabled: true });
  await assert.rejects(service.request('notify.saveSettings', { enabled: 'true' }), /设置无效/);
  service.onEvent(normalStop);
  service.onEvent(guardStop);
  service.onEvent({ ...done, result: { status: 'failed' } });
  service.onEvent(done);
  assert.deepEqual(nativeNotifications, [
    { title: 'Auto BDSP RNG', body: '这是一条测试通知。' }, { title: '反查保护', body: '唯一闪' },
    { title: '取名完成', body: '目标 TID 000012' },
  ]);
});

test('notification support and delivery failures return an actionable error', async t => {
  class Failing extends EventEmitter {
    static isSupported() { return true; }
    show() { this.emit('failed', {}, '通知被系统拒绝'); }
  }
  const { options, service } = await fixture(t, { Notification: Failing, notificationTimeoutMs: 10 });
  assert.deepEqual(await service.request('notify.test'), { ok: false, error: '通知被系统拒绝' });
  const unsupported = createGamepadNotify({ ...options, Notification: { isSupported: () => false } });
  assert.match((await unsupported.request('notify.test')).error, /不支持/);
  class Silent extends Failing { show() {} }
  const silent = createGamepadNotify({ ...options, Notification: Silent });
  assert.match((await silent.request('notify.test')).error, /显示确认/);
});

test('app exposes the installed version, chooses the newest matching desktop asset and opens fixed official paths', async t => {
  let checks = 0;
  const { service, opened, userData } = await fixture(t, { fetchRelease: async (url, options) => {
    assert.equal(new URL(url).hostname, 'api.github.com');
    assert.equal(options.redirect, 'error');
    assert.ok(options.signal instanceof AbortSignal);
    checks++;
    return { ok: true, json: async () => [
      release('v0.9.0', { draft: true }), release('v0.8.0', { prerelease: true }),
      release('v3.4.3', { assets: [{ name: 'auto-bdsp-rng-v3.4.3-windows-x64.zip' }] }),
      release('v0.9.0-rc.1'), release('v0.11.0', { html_url: 'https://example.test/' }), release('v0.9.0'),
    ] };
  } });
  assert.deepEqual(await service.request('app.getInfo'), { name: 'Auto BDSP RNG', version: '0.2.0', isPackaged: true });
  const update = service.request('app.checkUpdate');
  assert.deepEqual(await service.request('app.checkUpdate'), await update);
  assert.equal(checks, 1);
  assert.deepEqual(await update, { current: '0.2.0', latest: '0.11.0', hasUpdate: true, notes: 'v0.11.0 notes' });
  await service.request('app.openRelease', { url: 'https://example.test/' });
  await service.request('app.openGuide');
  await service.request('app.openLogs');
  assert.deepEqual(opened, [
    'https://github.com/XiaoyuBook/auto-bdsp-rng/releases/tag/v0.11.0',
    'https://github.com/XiaoyuBook/auto-bdsp-rng/blob/main/docs/USAGE.md', path.join(userData, 'logs'),
  ]);
  assert.ok((await fs.stat(path.join(userData, 'logs'))).isDirectory());
});

test('update errors, older versions and missing releases are reported without a fake update', async t => {
  let round = 0;
  const { service, opened } = await fixture(t, { fetchRelease: async () => {
    round++;
    if (round === 1) return { ok: false, status: 429 };
    if (round === 2) return { ok: true, json: async () => [release('v0.1.0')] };
    return { ok: true, json: async () => [] };
  } });
  let status = await service.request('app.checkUpdate');
  assert.match(status.error, /HTTP 429/);
  assert.equal(status.hasUpdate, false);
  status = await service.request('app.checkUpdate');
  assert.equal(status.latest, '0.1.0');
  assert.equal(status.hasUpdate, false);
  status = await service.request('app.checkUpdate');
  assert.equal(status.latest, status.current);
  assert.match(status.notes, /暂未发布/);
  await service.request('app.openRelease');
  assert.deepEqual(opened, ['https://github.com/XiaoyuBook/auto-bdsp-rng/releases']);
});
