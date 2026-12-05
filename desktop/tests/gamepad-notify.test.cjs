const assert = require('node:assert/strict');
const { EventEmitter } = require('node:events');
const fs = require('node:fs/promises');
const { createServer } = require('node:http');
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

const qqImage = Buffer.from('qq-test-image');
const storage = {
  isEncryptionAvailable: () => true,
  encryptString: value => Buffer.from([...Buffer.from(value)].map(byte => byte ^ 255)),
  decryptString: value => Buffer.from([...value].map(byte => byte ^ 255)).toString(),
};

async function qqFixture(t, overrides = {}) {
  const requests = [];
  let failMessage = false;
  const server = createServer(async (req, res) => {
    const bytes = [];
    for await (const chunk of req) bytes.push(chunk);
    const body = Buffer.concat(bytes);
    const data = req.headers['content-type'] === 'application/json' ? JSON.parse(body.toString()) : body;
    requests.push({ url: req.url, method: req.method, authorization: req.headers.authorization, data });
    const asset = `${base}/media`;
    if (req.url === '/token') return res.end(JSON.stringify({ access_token: 'test-token', expires_in: 120 }));
    if (req.url === '/gateway') return res.end(JSON.stringify({ url: 'ws://127.0.0.1/mock-gateway' }));
    if (req.url === '/media') return res.end();
    if (req.url.endsWith('/upload_prepare')) {
      return res.end(JSON.stringify({ upload_id: 'upload-1', block_size: 100, parts: [{ index: 1, presigned_url: asset }] }));
    }
    if (req.url.endsWith('/upload_part_finish')) return res.end('{}');
    if (req.url.endsWith('/files')) return res.end(JSON.stringify({ file_info: 'mock-image' }));
    if (req.url.endsWith('/messages') && !(failMessage && req.url.includes('/groups/'))) return res.end('{"id":"message-id"}');
    res.writeHead(403).end(JSON.stringify({ message: 'QQ 权限不足 test-secret test-token' }));
  });
  await new Promise((resolve, reject) => {
    server.once('error', reject);
    server.listen(0, '127.0.0.1', resolve);
  });
  t.after(() => new Promise(resolve => server.close(resolve)));
  const base = `http://127.0.0.1:${server.address().port}`;
  const logs = [];
  const fixtureResult = await fixture(t, {
    safeStorage: storage, log: entry => logs.push(entry),
    qqOptions: { apiBase: base, tokenUrl: `${base}/token`, getImage: () => qqImage, ...overrides },
  });
  t.after(() => fixtureResult.service.close());
  return { ...fixtureResult, requests, logs, fail() { failMessage = true; } };
}

const qqInputs = { appId: 'test-app', secret: 'test-secret', userOpenid: 'user/1', groupOpenid: 'group-1',
  userEnabled: true, groupEnabled: true, onStopped: true, enabled: true };

function messagePosts(requests) {
  return requests.filter(request => request.url.endsWith('/messages') && request.data.msg_type === 0);
}

test('QQ settings persist independently and reload OS-protected credentials', async t => {
  const { service, userData, options } = await qqFixture(t);
  const defaults = await service.request('notify.getQqSettings');
  assert.equal(defaults.enabled, false);
  assert.equal(defaults.onCompleted, true);
  assert.equal(defaults.onFailed, true);
  assert.equal(defaults.onStopped, false);
  assert.equal(defaults.attachImage, true);
  assert.equal(defaults.hasSecret, false);
  const stored = await service.request('notify.saveQqSettings', { ...qqInputs, rememberSecret: true });
  assert.equal(stored.hasSecret, true);
  assert.equal(stored.userBound, true);
  assert.equal(stored.groupBound, true);
  assert.equal(Object.hasOwn(stored, 'secret'), false);
  const disk = await fs.readFile(path.join(userData, 'qq-notifications.json'), 'utf8');
  assert.doesNotMatch(disk, /test-secret/);
  assert.ok(JSON.parse(disk).protectedSecret);
  const reopened = createGamepadNotify(options);
  t.after(() => reopened.close());
  assert.deepEqual(await reopened.request('notify.getQqSettings'), stored);
  assert.equal((await reopened.request('notify.verifyQq')).ok, true);
  assert.deepEqual(await reopened.request('notify.getSettings'), { enabled: false });
  const withoutStorage = createGamepadNotify({ ...options, safeStorage: undefined });
  t.after(() => withoutStorage.close());
  assert.equal((await withoutStorage.request('notify.getQqSettings')).enabled, false);
  await assert.rejects(withoutStorage.request('notify.saveQqSettings', { ...qqInputs, rememberSecret: true }), /保护 AppSecret/);
  await service.request('notify.saveQqSettings', { rememberSecret: false });
  const sessionOnly = createGamepadNotify(options);
  t.after(() => sessionOnly.close());
  assert.equal((await sessionOnly.request('notify.getQqSettings')).hasSecret, false);
  assert.equal((await sessionOnly.request('notify.getQqSettings')).enabled, false);
  assert.equal((await service.request('notify.getQqSettings')).hasSecret, true);
});

test('QQ verification and test send authenticated text and image to user and group', async t => {
  const { service, requests, nativeNotifications, opened } = await qqFixture(t);
  assert.match((await service.request('notify.testQq')).error, /填写 AppID/);
  await service.request('notify.saveQqSettings', { ...qqInputs, enabled: false });
  assert.equal((await service.request('notify.verifyQq')).ok, true);
  const result = await service.request('notify.testQq');
  assert.equal(result.ok, true);
  assert.deepEqual(result.deliveries.map(({ kind, ok }) => [kind, ok]), [['user', true], ['group', true]]);
  assert.deepEqual(requests[0], { url: '/token', method: 'POST', authorization: undefined,
    data: { appId: 'test-app', clientSecret: 'test-secret' } });
  assert.equal(requests.filter(request => request.url === '/token').length, 1);
  assert.deepEqual(messagePosts(requests).map(request => request.url), ['/v2/users/user%2F1/messages', '/v2/groups/group-1/messages']);
  assert.ok(messagePosts(requests).every(request => request.data.content.includes('测试图片')));
  const parts = requests.filter(request => request.url === '/media');
  assert.equal(parts.length, 2);
  assert.ok(parts.every(request => request.method === 'PUT' && !request.authorization && request.data.equals(qqImage)));
  assert.equal(requests.filter(request => request.data?.media?.file_info === 'mock-image').length, 2);
  assert.ok(requests.slice(1).filter(request => request.url !== '/media').every(request => request.authorization === 'QQBot test-token'));
  assert.deepEqual(nativeNotifications, []);
  assert.deepEqual(await service.request('notify.openQqGuide'), { ok: true });
  assert.match(opened[0], /QQ_BOT_SETUP\.md$/);
});

test('QQ sends shiny, failed stop, manual stop, and naming completion through task events', async t => {
  const { service, requests, fail, logs, nativeNotifications } = await qqFixture(t);
  const report = (runId, code, title, detail = '任务状态详情') => ({ type: 'run.stopped', report: { runId, code, title, detail } });
  await service.request('notify.saveQqSettings', { ...qqInputs, groupEnabled: false, attachImage: false, onStopped: false });
  const userStop = report('manual-before', 'user', '已停止');
  assert.equal(service.onEvent(userStop), undefined);
  await service.request('notify.saveQqSettings', { onStopped: true });
  service.onEvent({ type: 'run.started', runId: 'shiny', kind: 'starter' });
  service.onEvent({ type: 'round.started', summary: { runId: 'shiny', frozen: { species: 387 } } });
  assert.equal((await service.onEvent(report('shiny', 'starterShiny', '御三家疑似出闪'))).ok, true);
  assert.equal((await service.onEvent(report('device', 'deviceLost', '设备连接已中断'))).ok, true);
  assert.equal((await service.onEvent(report('manual', 'user', '用户停止'))).ok, true);
  const naming = { type: 'naming.result', result: { runId: 'TID-run', status: 'done', targetTid: 12 } };
  assert.equal((await service.onEvent(naming)).ok, true);
  assert.equal(service.onEvent(report('TID-run', 'completed', '取名脚本已执行完毕')), undefined);
  assert.equal(service.onEvent(naming), undefined);
  assert.equal(messagePosts(requests).length, 4);
  const messages = messagePosts(requests).map(item => item.data.content);
  assert.match(messages[0], /御三家乱数 · 任务完成\n目标：图鉴编号 387\n结果：已完成\n详情：御三家疑似出闪/);
  assert.match(messages[1], /任务异常[\s\S]*结果：失败[\s\S]*设备连接已中断/);
  assert.match(messages[2], /手动停止[\s\S]*结果：已停止/);
  assert.match(messages[3], /自动 TID 乱数 · 取名完成\n目标：TID 000012/);
  assert.deepEqual(nativeNotifications, []);
  assert.equal(requests.some(request => request.url.includes('upload')), false);
  fail();
  await service.request('notify.saveQqSettings', { groupEnabled: true });
  const result = await service.onEvent(report('denied', 'shinyFound', '已判定出闪'));
  assert.equal(result.ok, false);
  assert.deepEqual(result.deliveries.map(({ kind, ok }) => [kind, ok]), [['user', true], ['group', false]]);
  assert.match(result.error, /HTTP 403[\s\S]*QQ 权限不足/);
  assert.doesNotMatch(JSON.stringify(result), /test-secret|test-token/);
  assert.equal((await service.request('notify.getQqSettings')).lastError, result.error);
  assert.equal(logs.at(-1).level, 'error');
  assert.equal(logs.at(-1).runId, 'denied');
  const testResult = await service.request('notify.testQq');
  assert.equal(testResult.ok, false);
  assert.equal(testResult.deliveries[0].ok, true);
  assert.match(testResult.deliveries[1].error, /HTTP 403/);
});

async function waitFor(check) {
  const deadline = Date.now() + 2000;
  while (Date.now() < deadline) {
    const value = await check();
    if (value) return value;
    await new Promise(resolve => setTimeout(resolve, 10));
  }
  assert.fail('Timed out waiting for QQ gateway state');
}

test('QQ binding uses the gateway and only saves a matching current code for the selected target', async t => {
  const sockets = [];
  class Gateway extends EventTarget {
    sent = [];
    readyState = 1;
    constructor() { super(); sockets.push(this); }
    send(data) { this.sent.push(JSON.parse(data)); }
    message(data) { this.dispatchEvent(new MessageEvent('message', { data: JSON.stringify(data) })); }
    close() { this.readyState = 3; }
  }
  let clock = Date.now();
  const { service, options, requests } = await qqFixture(t, { WebSocketClass: Gateway, now: () => clock });
  await service.request('notify.saveQqSettings', { appId: 'test-app', secret: 'test-secret', rememberSecret: true });
  const status = () => service.request('notify.getQqBinding');
  for (const [index, kind] of ['user', 'group'].entries()) {
    assert.equal((await service.request('notify.startQqBinding', { kind })).status, 'connecting');
    const socket = await waitFor(() => sockets[index]);
    socket.message({ op: 10, d: { heartbeat_interval: 1000 } });
    assert.deepEqual(socket.sent[0], { op: 2, d: { token: 'QQBot test-token', intents: 1 << 25, shard: [0, 1] } });
    socket.message({ op: 0, t: 'READY' });
    const first = await status();
    assert.equal(first.status, 'waiting');
    assert.match(first.code, /^\d{6}$/);
    assert.equal(first.expiresAt, clock + 60_000);
    const t = kind === 'user' ? 'C2C_MESSAGE_CREATE' : 'GROUP_AT_MESSAGE_CREATE';
    const message = content => ({ op: 0, t, d: { author: { user_openid: 'private-bound' }, group_openid: 'group-bound', content } });
    socket.message(message(`7${first.code}`));
    assert.equal((await status()).status, 'waiting');
    clock += 60_000;
    socket.message(message(first.code));
    const renewed = await status();
    assert.equal(renewed.status, 'waiting');
    assert.notEqual(renewed.code, first.code);
    socket.message(message(`@bot ${renewed.code}`));
    assert.equal((await status()).status, 'bound');
    assert.equal(socket.readyState, 3);
  }
  assert.equal(requests.filter(request => request.url === '/gateway' && request.authorization === 'QQBot test-token').length, 2);
  const reopened = createGamepadNotify(options);
  t.after(() => reopened.close());
  const settings = await reopened.request('notify.getQqSettings');
  assert.deepEqual([settings.userOpenid, settings.groupOpenid], ['private-bound', 'group-bound']);
  assert.equal(settings.groupEnabled, true);
  assert.equal(settings.enabled, false);
  await service.request('notify.startQqBinding', { kind: 'user' });
  assert.equal((await service.request('notify.cancelQqBinding')).status, 'cancelled');
});


test('background keyboard only applies fresh input and standby releases output and ends recording', async t => {
  let focused = true;
  let allowed = true;
  let send;
  let stops = 0;
  let recordingStops = 0;
  const { service, calls } = await fixture(t, {
    canUseManual: () => allowed,
    isAppFocused: () => focused,
    onStandby: () => { recordingStops++; },
    keyboardSource: (_keys, sample) => { send = (...keys) => sample(new Set(keys)); return () => { stops++; }; },
  });
  const settle = () => new Promise(resolve => setImmediate(resolve));
  assert.deepEqual(await service.request('controller.getKeyboard'), { enabled: false, available: true });
  assert.deepEqual(await service.request('controller.setKeyboard', { enabled: true }), { enabled: true, available: true });
  send('l'); await settle();
  focused = false;
  send('l'); await settle();
  assert.deepEqual(calls, []);
  send(); await settle();
  send('l'); await settle();
  assert.deepEqual(calls.at(-1), ['controller.key', { key: 'A', pressed: true }]);
  allowed = false;
  send('l'); await settle();
  assert.deepEqual(calls.at(-1), ['controller.key', { key: 'A', pressed: false }]);
  allowed = true;
  send('l'); await settle();
  assert.equal(calls.length, 2);
  await service.request('controller.stick', { side: 'RS', x: 0, y: 128 });
  assert.deepEqual(calls.at(-1), ['controller.stick', { side: 'RS', x: 0, y: 128 }]);
  await service.request('controller.standby');
  send('q'); await settle();
  assert.equal(stops, 1);
  assert.equal(recordingStops, 1);
  assert.deepEqual(calls.at(-1), ['controller.release', {}]);
  assert.deepEqual(await service.request('controller.getKeyboard'), { enabled: false, available: true });
});


const settleInput = () => new Promise(resolve => setImmediate(resolve));

for (const interrupt of [false, true]) {
  test(`busy transport preserves HOME double taps${interrupt ? ' until controller takeover' : ''}`, async t => {
    let sample;
    const commands = [];
    const firstWrite = Promise.withResolvers();
    const { service } = await fixture(t, {
      keyboardSource: (_keys, emit) => { sample = (...keys) => emit(new Set(keys)); return () => {}; },
      isAppFocused: () => false,
      devices: { async request(cmd, payload) {
        commands.push([cmd, payload]);
        if (commands.length === 1) await firstWrite.promise;
      } },
    });
    await service.request('controller.setKeyboard', { enabled: true });
    sample();
    sample('h');
    await settleInput();
    assert.deepEqual(commands, [['controller.key', { key: 'HOME', pressed: true }]]);
    sample('h'); // a held key isn't another tap
    sample();
    sample('h');
    sample();
    const takeover = interrupt ? service.disableKeyboardForTakeover() : undefined;
    firstWrite.resolve();
    await takeover;
    await settleInput();
    const edges = interrupt ? [true] : [true, false, true, false];
    const expected = edges.map(pressed => ['controller.key', { key: 'HOME', pressed }]);
    if (interrupt) expected.push(['controller.release', {}]);
    assert.deepEqual(commands, expected);
  });
}

test('taking focus releases background input even when no new key event arrives', async t => {
  let focused = false;
  let sample;
  const { service, calls } = await fixture(t, {
    keyboardSource: (_keys, emit) => { sample = (...keys) => emit(new Set(keys)); return () => {}; },
    isAppFocused: () => focused,
  });
  await service.request('controller.setKeyboard', { enabled: true });
  sample();
  sample('h');
  await settleInput();
  focused = true;
  service.onWindowFocus();
  focused = false;
  sample('h'); // already held across the focus change
  await settleInput();
  assert.deepEqual(calls, [['controller.key', { key: 'HOME', pressed: true }], ['controller.release', {}]]);
  sample();
  sample('h');
  await settleInput();
  assert.deepEqual(calls.at(-1), ['controller.key', { key: 'HOME', pressed: true }]);
});

for (const entry of ['float close button', 'menu close', 'background Ctrl+Esc']) {
  test(`${entry} disarms keyboard and emits one recording tail with held inputs`, async t => {
    const { createDevices } = require('../devices.cjs');
    const { createScripts } = require('../scripts-service.cjs');
    const { userData } = await fixture(t);
    const events = [];
    const record = [];
    const emit = event => {
      events.push(event);
      if (event.type === 'script.recorded') record.push(...event.lines);
    };
    const pressed = new Set();
    const center = { x: 128, y: 128 };
    let sticks = { LS: center, RS: center };
    let aDown = 0;
    let resetCalls = 0;
    let stops = 0;
    let stopRecordingCalls = 0;
    let keyboardSample;
    const connected = { status: 'connected', name: 'COM4', owned: false };
    class Controller extends EventEmitter {
      async call(method, payload) {
        if (method === 'controller.connect' || method === 'controller.status') return connected;
        if (method === 'controller.key') {
          if (payload.down) {
            pressed.add(payload.key);
            if (payload.key === 'A') ++aDown;
          } else pressed.delete(payload.key);
          return connected;
        }
        if (method === 'controller.stick') {
          const { side, x, y } = payload;
          sticks[side] = { x, y };
          return connected;
        }
        if (method === 'controller.reset' || method === 'controller.stop' || method === 'controller.disconnect') {
          if (method === 'controller.reset') ++resetCalls;
          pressed.clear();
          sticks = { LS: center, RS: center };
          return { neutralReceipt: { status: 'confirmed' } };
        }
        throw new Error(`Unexpected controller RPC: ${method}`);
      }
      async close() {}
    }
    class Video extends EventEmitter { async close() {} }
    const devices = createDevices({ createClient: role => role === 'controller' ? new Controller() : new Video(),
      emit, onManualInput: input => scripts.onManualInput(input) });
    const scripts = createScripts({ controller: devices.controller, userData, emit });
    const service = createGamepadNotify({ devices, userData, emit, isAppFocused: () => false,
      onStandby: () => { ++stopRecordingCalls; return scripts.request('scripts.record', { action: 'stop' }); },
      keyboardSource: (keys, sample) => {
        assert.ok(keys.includes('ctrl+escape'));
        keyboardSample = (...keys) => sample(new Set(keys));
        return () => { ++stops; };
      },
    });
    t.after(async () => { await scripts.close(); await devices.close(); });
    await devices.request('devices.connectEasyCon', { port: 'COM4' });
    await scripts.request('scripts.record', { action: 'start' });
    await service.request('controller.setKeyboard', { enabled: true });
    keyboardSample(); await settleInput();
    keyboardSample('l'); await settleInput();
    await service.request('controller.key', { key: 'B', pressed: true });
    await service.request('controller.stick', { side: 'LS', x: 255, y: 128 });
    await service.request('controller.stick', { side: 'RS', x: 128, y: 0 });
    assert.deepEqual([...pressed], ['A', 'B']);
    assert.notDeepEqual(sticks, { LS: center, RS: center });
    const before = { aDown, lines: record.length };

    // The renderer's float and menu use the same IPC command; the background shortcut calls the same operation.
    if (entry === 'background Ctrl+Esc') keyboardSample('ctrl+escape', 'escape-held');
    else void service.request('controller.closeGamepad');
    assert.equal(stops, 1, 'the initiating path disarms the sampler synchronously');
    assert.equal(events.at(-1).type, 'controller.gamepadClosed');
    await Promise.all([service.request('controller.closeGamepad'), service.request('controller.closeGamepad')]);

    assert.deepEqual(await service.request('controller.getKeyboard'), { enabled: false, available: true });
    assert.equal(stops, 1);
    assert.equal(resetCalls, 1);
    assert.equal(pressed.size, 0);
    assert.deepEqual(sticks, { LS: center, RS: center });
    assert.equal(stopRecordingCalls, 1);
    assert.equal(events.filter(({ type }) => type === 'controller.gamepadClosed').length, 1);
    assert.equal(events.filter(({ type }) => type === 'script.state').at(-1).state.recording, 'off');
    assert.deepEqual(record.slice(before.lines).filter(line => !line.startsWith('WAIT ')), ['A UP', 'B UP', 'LS RESET', 'RS RESET']);
    const afterClose = record.length;
    keyboardSample(); await settleInput();
    keyboardSample('l'); await settleInput();
    assert.equal(aDown - before.aDown, 0);
    assert.equal(record.length - afterClose, 0);
  });
}

test('plain Esc toggles enabled and standby once per press, passing normal keys in standby', async t => {
  let sample;
  let focused = false;
  const { service, calls } = await fixture(t, { isAppFocused: () => focused,
    keyboardSource: (_keys, emit) => { sample = (...keys) => emit(new Set(keys)); return () => {}; } });
  const enabled = async () => (await service.request('controller.getKeyboard')).enabled;
  const send = async (...keys) => { sample(...keys); await settleInput(); };
  await service.request('controller.setKeyboard', { enabled: true });
  await send();
  await send('l');
  await send('escape', 'escape-held', 'l');
  assert.equal(await enabled(), false);
  await send('escape-held');
  await send('escape', 'escape-held');
  assert.equal(await enabled(), false);
  await send();
  const before = calls.length;
  await send('l');
  assert.equal(calls.length, before);
  await send('escape', 'escape-held', 'l');
  assert.equal(await enabled(), true);
  await send('l');
  assert.equal(calls.length, before, 'held input waits for a fresh keydown');
  await send();
  await send('l');
  assert.deepEqual(calls.at(-1), ['controller.key', { key: 'A', pressed: true }]);
  focused = true;
  await send('escape', 'escape-held');
  assert.equal(await enabled(), true, 'foreground shortcut is handled at the renderer');
  assert.equal((await service.request('controller.toggleKeyboard')).enabled, false);
  assert.equal((await service.request('controller.toggleKeyboard')).enabled, true);
  await service.request('controller.closeGamepad');
});

test('controller leases disable global keyboard until explicitly re-enabled, through completion, stop and reconnect', async t => {
  const { createDevices } = require('../devices.cjs');
  const { userData } = await fixture(t);
  const commands = [];
  const keyboardEvents = [];
  const samples = [];
  const pressed = new Set();
  let state = { status: 'idle' };
  let gamepad;
  let focused = false;
  class Controller extends EventEmitter {
    change(update) {
      state = update;
      this.emit('event', { event: 'controller.state', state });
      return state;
    }
    async call(method, params) {
      commands.push({ method, params });
      if (method === 'controller.list') return [{ id: 'COM4' }];
      if (method === 'controller.connect') return this.change({ status: 'connected', name: 'COM4', owned: false });
      if (method === 'controller.status') return state;
      if (method === 'controller.key') {
        if (params.down) pressed.add(params.key);
        else pressed.delete(params.key);
        return state;
      }
      if (method === 'controller.reset') {
        pressed.clear();
        return { neutralReceipt: { status: 'confirmed' } };
      }
      if (method === 'controller.acquire') {
        assert.equal(pressed.size, 0, 'manual output was released before acquire');
        this.change({ ...state, owned: true });
        return { owner: 'lease' };
      }
      if (method === 'controller.release' || method === 'controller.stop') {
        pressed.clear();
        return this.change({ ...state, owned: false });
      }
      if (method === 'controller.disconnect') return this.change({ status: 'idle' });
      throw new Error(`Unexpected RPC ${method}`);
    }
    async close() {}
  }
  class Video extends EventEmitter { async close() {} }
  const devices = createDevices({ createClient: role => role === 'controller' ? new Controller() : new Video(),
    emit: () => {}, onDisconnect: role => gamepad?.onDeviceLost(role),
    onControllerTakeover: () => gamepad?.disableKeyboardForTakeover() });
  gamepad = createGamepadNotify({ devices, userData, isAppFocused: () => focused,
    emit: event => keyboardEvents.push(event), keyboardSource: (_keys, sample) => { samples.push(sample); return () => {}; } });
  t.after(async () => { await gamepad.close(); await devices.close(); });
  const enableKeyboard = () => gamepad.request('controller.setKeyboard', { enabled: true });
  await assert.rejects(enableKeyboard(), /无法启用/, 'opening without a connected controller cannot enable');
  await devices.request('devices.connectEasyCon', { port: 'COM4' });
  const settle = () => new Promise(resolve => setImmediate(resolve));
  async function sample(...keys) { samples.at(-1)(new Set(keys)); await settle(); }
  const pressedCalls = () => commands.filter(({ method, params }) => method === 'controller.key' && params.down).length;
  const keyboardOff = { enabled: false, available: true };
  for (const [kind, finish] of [
    ['script', 'controller.release'], ['hunt', 'controller.stop'], ['tid', 'controller.release'],
    ['reconnect', 'devices.reconnectEasyCon'],
  ]) {
    await gamepad.request('controller.setKeyboard', { enabled: true });
    await sample();
    await sample('l');
    assert.deepEqual([...pressed], ['A']);
    const before = pressedCalls();
    // Automated hunts and TID runs can start capture before their first controller lease.
    if (kind === 'hunt' || kind === 'tid') {
      await gamepad.disableKeyboardForTakeover();
      assert.equal(pressed.size, 0);
    }
    const { owner } = await devices.controller.call('controller.acquire');
    assert.deepEqual(keyboardEvents.at(-1), { type: 'controller.keyboard', state: keyboardOff });
    assert.deepEqual(await gamepad.request('controller.getKeyboard'), keyboardOff);
    await sample();
    await assert.rejects(gamepad.request('controller.setKeyboard', { enabled: true }), /无法启用/);
    if (finish.startsWith('devices.')) await devices.request(finish);
    else await devices.controller.call(finish, { owner });
    await sample('l');
    assert.equal(pressedCalls() - before, 0, `${kind}: no A press after task finish`);
    assert.deepEqual(await gamepad.request('controller.getKeyboard'), keyboardOff);
    assert.equal(pressed.size, 0);
    await gamepad.request('controller.setKeyboard', { enabled: true });
    await sample('l');
    assert.equal(pressedCalls() - before, 0, `${kind}: still-held L must be ignored`);
    await sample();
    await sample('l');
    assert.equal(pressedCalls() - before, 1, `${kind}: fresh L after explicit re-enable`);
    await sample();
  }
  // Focus changes release foreground input while keeping an explicitly enabled listener.
  focused = true;
  await gamepad.request('controller.setKeyboard', { enabled: true });
  await sample();
  await gamepad.request('controller.key', { key: 'A', pressed: true });
  focused = false;
  await gamepad.request('controller.release');
  assert.equal(pressed.size, 0);
  assert.equal((await gamepad.request('controller.getKeyboard')).enabled, true);
  await sample('l');
  assert.deepEqual([...pressed], ['A']);
});