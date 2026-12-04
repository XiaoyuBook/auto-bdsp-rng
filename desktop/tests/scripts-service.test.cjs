const assert = require('node:assert/strict');
const fs = require('node:fs/promises');
const path = require('node:path');
const { existsSync } = require('node:fs');
const { setTimeout: delay } = require('node:timers/promises');
const { test } = require('node:test');
const { RuntimeClient } = require('../runtime-client.cjs');
const { createScripts } = require('../scripts-service.cjs');
const { createStorage } = require('../script-storage.cjs');
const { checkpointScript, ordinaryCheckpointScript, editedVisionScript, frameFixture, publishFrame } = require('./script-host-video-cpp.cjs');

const executable = process.env.AUTO_POKE_RUNTIME || path.join(__dirname, '..', 'runtime', 'poke-runtime.exe');
const native = { skip: !existsSync(executable) && '请先准备 poke-runtime.exe' };

async function fixture(t, controller = {}, options = {}) {
  const root = await fs.mkdtemp(path.join(__dirname, '..', '.test-output', 'scripts-').replace(/\\/g, path.sep));
  const userData = path.join(root, 'user');
  const existingRoot = path.join(root, 'original');
  await fs.mkdir(existingRoot);
  const events = [];
  const logs = [];
  const warnings = [];
  const service = createScripts({ executable, controller, emit: event => events.push(event), log: entry => (entry.level === 'warn' ? warnings : logs).push(entry), userData, existingRoot, ...options });
  t.after(async () => {
    await service.close();
    await controller.close?.();
    await fs.rm(root, { recursive: true, force: true, maxRetries: 5, retryDelay: 25 });
  });
  return { service, events, logs, warnings, root, userData, existingRoot };
}

async function until(events, predicate) {
  for (let index = 0; index < 400; index++) {
    const found = events.find(predicate);
    if (found) return found;
    await delay(10);
  }
  assert.fail(`Missing event: ${JSON.stringify(events.slice(-8))}`);
}

async function ensureOutput() { await fs.mkdir(path.join(__dirname, '..', '.test-output'), { recursive: true }); }

async function mockController() {
  const controller = new RuntimeClient({ executable, role: 'controller', testMode: true });
  await controller.call('controller.connect', { port: 'mock' });
  controller.sequence = async args => {
    const events = [];
    const onEvent = event => { if (event.event === 'controller.action.done') events.push(event); };
    controller.on('event', onEvent);
    try {
      const { operation } = await controller.call('controller.sequence', args);
      const event = await until(events, e => e.operation === operation);
      if (event.status !== 'completed') throw new Error(event.message || 'cancelled');
      return event;
    } finally { controller.off('event', onEvent); }
  };
  return controller;
}

test('script storage shadows originals, preserves BOM and newline, and rejects unsafe paths', async t => {
  await ensureOutput();
  const { service, existingRoot, userData, root } = await fixture(t);
  const filename = 'BDSP测试测种.txt';
  const original = Buffer.from('\uFEFF_帧数 = 42\r\nA\r\n');
  await fs.writeFile(path.join(existingRoot, filename), original);
  await fs.writeFile(path.join(existingRoot, '旧脚本.txt'), Buffer.from([0x23, 0x20, 0xd6, 0xd0, 0xce, 0xc4, 0x0a, 0x41, 0x0a]));
  const files = await service.request('scripts.list');
  assert.equal(files.length, 2);
  assert.deepEqual(files.find(file => file.path === filename), { path: filename, name: filename, category: 'seed', params: { _帧数: 42 }, builtin: true });
  assert.deepEqual(files.find(file => file.path === '旧脚本.txt'), { path: '旧脚本.txt', name: '旧脚本.txt', category: 'misc', params: {}, builtin: true });
  await service.request('scripts.save', { path: filename, text: '_帧数 = 23\nB\n' });
  assert.deepEqual(await fs.readFile(path.join(existingRoot, filename)), original);
  assert.deepEqual(await fs.readFile(path.join(userData, 'script-overrides', filename)), Buffer.from('\uFEFF_帧数 = 23\r\nB\r\n'));
  assert.deepEqual(await service.request('scripts.read', { path: filename }), { text: '_帧数 = 23\r\nB\r\n' });
  assert.deepEqual(await service.request('scripts.read', { path: '旧脚本.txt' }), { text: '# 中文\nA\n' });
  await service.request('scripts.save', { path: '旧脚本.txt', text: '# 中文\nB\n' });
  assert.deepEqual(await fs.readFile(path.join(userData, 'script-overrides', '旧脚本.txt')), Buffer.from([0x23, 0x20, 0xd6, 0xd0, 0xce, 0xc4, 0x0a, 0x42, 0x0a]));
  await service.request('scripts.save', { path: '我的/new.ecs', text: 'A\n' });
  assert.deepEqual(await service.request('scripts.read', { path: '我的/new.ecs' }), { text: 'A\n' });
  for (const candidate of ['a/../evil.txt', '../evil.txt', 'C:/evil.txt', 'a\\evil.txt', '/evil.txt', 'evil.txt:bar', 'NUL.txt', '.hidden.txt']) {
    await assert.rejects(service.request('scripts.save', { path: candidate, text: 'A' }), /路径无效/);
  }
  await fs.symlink(root, path.join(existingRoot, 'link'), 'junction');
  await assert.rejects(service.request('scripts.read', { path: 'link/safe.txt' }), /包含链接/);
});

test('uses the JS checkpoint executor when only a compiler client is available', async t => {
  await ensureOutput();
  const controllerCalls = [];
  const controller = { async call(method) {
    controllerCalls.push(method);
    return method === 'controller.acquire' ? { owner: 'fallback-test' } : undefined;
  } };
  const source = 'fallback.ecs';
  const compile = {
    async call(method, { text }) {
      assert.equal(method, 'ecs.compile');
      return { metadata: { requires_video: false }, ast: { libraries: [], main: { source, statements: [
        { node: 'Wait', location: { source, line: 1 }, duration: { node: 'Literal', value: { integer: '250' } } },
        { node: 'CallStatement', name: 'PRINT', location: { source, line: 2 },
          arguments: [{ node: 'Literal', value: text.split('"')[1] }] },
      ] } } };
    },
    async close() {},
  };
  const { service, events, logs } = await fixture(t, controller, { executable: undefined, createClient: () => compile });
  await service.request('scripts.run', { path: source, text: 'WAIT 250\nPRINT "old"' });
  await until(events, e => e.state?.waitLeftMs > 0);
  await service.request('scripts.pause');
  await until(events, e => e.state?.status === 'paused');
  assert.deepEqual(await service.request('scripts.resume', { text: 'WAIT 250\nPRINT "new"' }), { ok: true });
  await until(events, e => e.state?.status === 'idle');
  assert.deepEqual(logs.map(entry => entry.message), ['new']);
  assert.deepEqual(controllerCalls, ['controller.acquire', 'controller.reset', 'controller.release']);
});

test('pure keys need no video, pause resets controller, and edited suffix resumes in the same loop', native, async t => {
  await ensureOutput();
  const controller = await mockController();
  const { service, events, logs } = await fixture(t, controller);
  const text = '_次数 = 2\nFOR _次数\nA DOWN\nWAIT 400\nA UP\nPRINT "old"\nNEXT\n';
  await service.request('scripts.run', { path: '实验.txt', text });
  await until(events, e => e.state?.canPause && e.state?.line === 4 && e.state?.waitLeftMs > 0);
  assert.notEqual((await controller.call('controller.status')).report.buttons, 0);
  await service.request('scripts.pause');
  const paused = await until(events, e => e.state?.status === 'paused');
  assert.ok(paused.state.waitLeftMs > 0 && paused.state.waitLeftMs <= 400);
  const neutral = await controller.call('controller.status');
  assert.equal(neutral.report.buttons, 0);
  assert.equal(neutral.owned, true);
  assert.equal((await service.request('scripts.resume', { text: text.replace('NEXT', '') })).ok, false);
  assert.equal((await service.request('scripts.resume', { text: text.replace('A DOWN', 'B DOWN') })).ok, false);
  assert.equal(events.at(-1).state.status, 'paused');
  assert.equal((await service.request('scripts.resume', { text: text.replace('"old"', '"edited"') })).ok, true);
  await service.onDeviceLost('video', 'test video loss');
  await until(events, e => e.state?.status === 'idle');
  const finished = await controller.call('controller.status');
  assert.equal(finished.report.buttons, 0);
  assert.equal(finished.owned, false);
  assert.deepEqual(logs.map(entry => entry.message), ['edited', 'edited']);
});

test('pause at the next statement waits for the active timed button and permits replacing that statement', native, async t => {
  await ensureOutput();
  const controller = await mockController();
  const { service, events, logs } = await fixture(t, controller);
  await service.request('scripts.run', { path: 'timed.ecs', text: 'A 280\nWAIT 10000\nPRINT "old"' });
  for (let n = 0; n < 20; n++) {
    if ((await controller.call('controller.status')).report.buttons !== 0) break;
    await delay(5);
  }
  assert.notEqual((await controller.call('controller.status')).report.buttons, 0);
  await service.request('scripts.pause');
  assert.equal(events.at(-1).state.status, 'pausing');
  const { state } = await until(events, e => e.state?.status === 'paused');
  assert.equal(state.line, 2);
  assert.equal(state.action, '即将执行');
  assert.equal((await controller.call('controller.status')).report.buttons, 0);
  assert.deepEqual(await service.request('scripts.resume', { text: 'A 280\nWAIT 1\nPRINT "new"' }), { ok: true });
  await until(events, e => e.state?.status === 'idle');
  assert.deepEqual(logs.map(e => e.message), ['new']);
});

test('paused WAIT keeps variables, and stop while paused releases the execution slot', native, async t => {
  await ensureOutput();
  const controller = await mockController();
  const { service, events, logs } = await fixture(t, controller);
  const text = 'PRINT "before"\n$n = 7\nA DOWN\nWAIT 300\nA UP\nPRINT $n';
  await service.request('scripts.run', { path: 'variables.ecs', text });
  await until(events, e => e.state?.line === 4 && e.state?.waitLeftMs > 0);
  await service.request('scripts.pause');
  const { state } = await until(events, e => e.state?.status === 'paused');
  await assert.rejects(service.request('scripts.run', { path: 'other.ecs', text: 'A' }), /已有脚本/);
  await delay(60);
  assert.equal(events.at(-1).state.waitLeftMs, state.waitLeftMs);
  assert.equal((await service.request('scripts.resume', { text: text.replace('WAIT 300', 'WAIT 1') })).ok, false);
  const start = Date.now();
  assert.deepEqual(await service.request('scripts.resume', { text: text.replace('PRINT $n', '$n += 1\nPRINT $n') }), { ok: true });
  await until(events, e => e.state?.status === 'idle');
  assert.ok(Date.now() - start >= state.waitLeftMs - 30);
  assert.deepEqual(logs.map(e => e.message), ['before', '8']);
  events.length = 0;
  await service.request('scripts.run', { path: 'paused.ecs', text: 'A DOWN\nWAIT 10000\nPRINT "never"' });
  await until(events, e => e.state?.line === 2 && e.state?.waitLeftMs > 0);
  await service.request('scripts.pause');
  await until(events, e => e.state?.status === 'paused');
  await service.request('scripts.stop');
  assert.equal((await controller.call('controller.status')).owned, false);
  assert.deepEqual(logs.map(e => e.message), ['before', '8']);
});

test('hot edit inside a function preserves arguments and active FOR scope', native, async t => {
  await ensureOutput();
  const controller = await mockController();
  const { service, events, logs } = await fixture(t, controller);
  const text = 'FUNC show($n:INT)\nWAIT 180\nPRINT $n\nENDFUNC\nFOR $i = 1 TO 2\nshow($i)\nNEXT\nPRINT "done"';
  await service.request('scripts.run', { path: 'function.ecs', text });
  await until(events, e => e.state?.line === 2 && e.state?.waitLeftMs > 0);
  await service.request('scripts.pause');
  const { state } = await until(events, e => e.state?.status === 'paused');
  assert.deepEqual(state.loop, { i: 1, n: 2, line: 5 });
  assert.deepEqual(state.caller, { line: 6, source: 'function.ecs' });
  assert.deepEqual(await service.request('scripts.resume', { text: text.replace('PRINT $n', '$result = $n + 10\nPRINT $result') }), { ok: true });
  await until(events, e => e.state?.status === 'idle');
  assert.deepEqual(logs.map(e => e.message), ['11', '12', 'done']);
});

test('repeated edits remap active function and loop positions and insert a loop tail', native, async t => {
  await ensureOutput();
  const controller = await mockController();
  const { service, events, logs } = await fixture(t, controller);
  const text = 'FUNC demo()\nWAIT 200\nWAIT 250\nPRINT "old"\nENDFUNC\nFOR 1\ndemo()\nNEXT';
  await service.request('scripts.run', { path: 'remap.ecs', text });
  await until(events, e => e.state?.line === 2 && e.state?.waitLeftMs > 0);
  await service.request('scripts.pause');
  await until(events, e => e.state?.status === 'paused');
  const first = text.replace('WAIT 250', 'PRINT "inserted"\nWAIT 250');
  assert.equal((await service.request('scripts.resume', { text: first })).ok, true);
  await until(events, e => e.state?.line === 4 && e.state?.waitLeftMs > 0);
  events.length = 0;
  await service.request('scripts.pause');
  const { state } = await until(events, e => e.state?.status === 'paused');
  assert.deepEqual(state.caller, { line: 8, source: 'remap.ecs' });
  assert.deepEqual(state.loop, { i: 1, n: 1, line: 7 });
  assert.equal((await service.request('scripts.resume', { text: first.replace('PRINT "old"', 'PRINT "new"\nPRINT "end"') })).ok, true);
  await until(events, e => e.state?.status === 'idle');
  assert.deepEqual(logs.map(e => e.message), ['inserted', 'new', 'end']);
  events.length = 0;
  logs.length = 0;
  await service.request('scripts.run', { path: 'tail.ecs', text: 'FOR 2\nWAIT 170\nNEXT' });
  await until(events, e => e.state?.line === 2 && e.state?.waitLeftMs > 0);
  await service.request('scripts.pause');
  await until(events, e => e.state?.status === 'paused');
  assert.equal((await service.request('scripts.resume', { text: 'FOR 2\nWAIT 170\nPRINT "added"\nNEXT' })).ok, true);
  await until(events, e => e.state?.status === 'idle');
  assert.deepEqual(logs.map(e => e.message), ['added', 'added']);
});

test('stop interrupts a long timed button and restores the neutral report', native, async t => {
  await ensureOutput();
  const controller = await mockController();
  const { service, events } = await fixture(t, controller);
  const reports = [];
  controller.on('event', event => { if (event.event === 'controller.state') reports.push(event.state); });
  await service.request('scripts.run', { path: 'long.ecs', text: 'A 60000\nB' });
  await until(reports, report => report.report.buttons !== 0);
  await service.request('scripts.stop');
  const final = await controller.call('controller.status');
  assert.equal(final.owned, false);
  assert.equal(final.report.buttons, 0);
  assert.equal(events.at(-1).state.status, 'idle');
});

test('advanced WAIT freezes, releases and restores held inputs, and runs only the edited suffix', native, async t => {
  await ensureOutput();
  const controller = await mockController();
  const { service, events, logs } = await fixture(t, controller);
  const text = '$items = [1, 2]\nPRINT "native"\nA DOWN\nWAIT 20000\nPRINT "old"';
  await service.request('scripts.run', { path: 'advanced.ecs', text });
  assert.equal((await until(events, e => e.state?.status === 'running')).state.canPause, true);
  await until(events, e => e.state?.status === 'running' && e.state?.line === 4 && e.state?.action?.startsWith('等待 '));
  const held = (await controller.call('controller.status')).report.buttons;
  assert.notEqual(held, 0);
  await service.request('scripts.pause');
  const { state } = await until(events, e => e.state?.status === 'paused');
  assert.equal(state.line, 4);
  assert.equal(state.source, 'advanced.ecs');
  assert.ok(state.waitLeftMs > 18_000 && state.waitLeftMs <= 20_000);
  assert.equal((await controller.call('controller.status')).report.buttons, 0);
  assert.equal((await service.request('scripts.resume', { text: text.replace('PRINT "old"', 'FOR 2') })).ok, false);
  assert.equal((await service.request('scripts.resume', { text: text.replace('A DOWN', 'B DOWN') })).ok, false);
  await delay(200);
  assert.equal(events.at(-1).state.waitLeftMs, state.waitLeftMs);
  assert.equal(events.at(-1).state.status, 'paused');
  const resumedAt = performance.now();
  assert.deepEqual(await service.request('scripts.resume', { text: text.replace('"old"', '"new"') }), { ok: true });
  assert.equal((await controller.call('controller.status')).report.buttons, held);
  const deadline = AbortSignal.timeout(state.waitLeftMs + 4_000);
  while (events.at(-1).state.status !== 'idle') await delay(25, undefined, { signal: deadline });
  assert.ok(performance.now() - resumedAt >= state.waitLeftMs - 40);
  assert.deepEqual(logs.map(entry => entry.message.trim()), ['native', 'new']);
  assert.equal((await controller.call('controller.status')).report.buttons, 0);
  assert.equal((await controller.call('controller.status')).owned, false);
  await assert.rejects(service.request('scripts.run', { path: 'invalid.ecs', text: 'FOR 2\nA' }));
  assert.equal(events.at(-1).state.status, 'error');
});

for (const [mode, text, firstLog, waitLine, waitMs] of [
  ['ordinary', ordinaryCheckpointScript, 'before', 3, 1000],
  ['advanced', checkpointScript, 'native', 4, 500],
]) test(`${mode} paused WAIT accepts a new visual statement and fetches a frame only when reached`, native, async t => {
  await ensureOutput();
  const frame = frameFixture();
  const name = 'vision.ecs';
  for (const scenario of [
    { name: 'A skips vision without a video source', takeBranch: false, logs: [firstLog, 'new'], videoRequests: 0 },
    { name: 'B1 reads the connected video frame', takeBranch: true, logs: [firstLog, '100', 'new'], videoRequests: 1, publish: true },
    { name: 'B2 fails at the visual expression and releases A', takeBranch: true, logs: [firstLog], videoRequests: 1, error: true },
  ]) await t.test(scenario.name, {
    skip: scenario.publish && !frame && 'Build the native frame publisher with runtime:prepare --build.',
  }, async child => {
    const controller = await mockController();
    let availableVideo;
    const requestedAt = [];
    const { service, events, logs, existingRoot } = await fixture(child, controller, {
      getVideo() { requestedAt.push(performance.now()); return availableVideo; },
    });
    if (scenario.publish) {
      await fs.mkdir(path.join(existingRoot, 'ImgLabel'));
      await fs.writeFile(path.join(existingRoot, 'ImgLabel', '宝可表.IL'), JSON.stringify(frame.label));
    }
    const status = () => controller.call('controller.status');
    await service.request('scripts.run', { path: name, text });
    await until(events, event => event.state?.line === waitLine && event.state.action?.startsWith('等待 '));
    const held = (await status()).report.buttons;
    assert.notEqual(held, 0);
    await service.request('scripts.pause');
    const { state: paused } = await until(events, event => event.state?.status === 'paused');
    assert.equal(paused.line, waitLine);
    assert.ok(paused.waitLeftMs > 0 && paused.waitLeftMs <= waitMs);
    const neutral = await status();
    assert.equal(neutral.report.buttons, 0);
    assert.equal(neutral.owned, true);
    assert.equal(requestedAt.length, 0);
    if (scenario.publish) ({ video: availableVideo } = await publishFrame(child, frame));

    const resumedAt = performance.now();
    assert.deepEqual(await service.request('scripts.resume', {
      text: editedVisionScript(scenario.takeBranch, scenario.publish, text),
    }), { ok: true });
    assert.equal((await status()).report.buttons, held);
    assert.equal(requestedAt.length, 0);
    const { state: final } = await until(events, event => ['idle', 'error'].includes(event.state?.status));
    assert.equal(final.status, scenario.error ? 'error' : 'idle');
    assert.ok((requestedAt[0] ?? performance.now()) - resumedAt >= paused.waitLeftMs - 40);
    assert.equal(requestedAt.length, scenario.videoRequests);
    if (scenario.error) {
      assert.equal(final.error.line, waitLine + 2);
      assert.equal(final.error.file, name);
      assert.match(final.error.message, /连接视频源/);
    }
    assert.deepEqual(logs.filter(entry => entry.level === 'info').map(entry => entry.message.trim()), scenario.logs);
    const released = await status();
    assert.equal(released.report.buttons, 0);
    assert.equal(released.owned, false);
    child.diagnostic(`waitLeftMs=${paused.waitLeftMs}, heldButtons=${held}, videoRequests=${requestedAt.length}, logs=${JSON.stringify(scenario.logs)}, buttons=${released.report.buttons}, owned=${released.owned}${final.error ? `, error=${final.error.message}` : ''}`);
  });
});

test('advanced FOR and WHILE keep their positions and use the edited nested tail', native, async t => {
  await ensureOutput();
  const { service, events, logs } = await fixture(t, await mockController());
  const text = '$items = [1, 2]\nFOR 2\n$i = 0\nWHILE $i < LEN($items)\n$i += 1\nWAIT 260\nPRINT "old"\nEND\nNEXT\nPRINT "end-old"';
  await service.request('scripts.run', { path: 'loops.ecs', text });
  await until(events, e => e.state?.line === 6 && e.state?.action?.startsWith('等待 '));
  await service.request('scripts.pause');
  const { state } = await until(events, e => e.state?.status === 'paused');
  assert.equal(state.line, 6);
  assert.equal(state.loop.i, 1);
  assert.deepEqual(await service.request('scripts.resume', { text: text.replace('"old"', '"nested-new"').replace('"end-old"', '"end-new"') }), { ok: true });
  await until(events, e => e.state?.status === 'idle');
  assert.deepEqual(logs.map(entry => entry.message.trim()), ['nested-new', 'nested-new', 'nested-new', 'nested-new', 'end-new']);
});

test('advanced imported pauses carry the library location and can be stopped while neutral', native, async t => {
  await ensureOutput();
  const controller = await mockController();
  const { service, events } = await fixture(t, controller);
  await service.request('scripts.save', { path: 'lib/helper.ecs', text: 'FUNC held()\n$items = [1, 2]\nA DOWN\nWAIT 20000\nENDFUNC' });
  const text = 'IMPORT "helper.ecs"\nheld()\nPRINT "old"';
  await service.request('scripts.run', { path: 'import-native.ecs', text });
  await until(events, e => e.state?.line === 4 && e.state?.source === 'lib/helper.ecs');
  await service.request('scripts.pause');
  const { state } = await until(events, e => e.state?.status === 'paused');
  assert.deepEqual(state.caller, { line: 2, source: 'import-native.ecs' });
  assert.equal(state.source, 'lib/helper.ecs');
  assert.equal(state.line, 4);
  assert.equal((await controller.call('controller.status')).report.buttons, 0);
  await service.request('scripts.stop');
  assert.equal((await controller.call('controller.status')).owned, false);
  assert.equal(events.at(-1).state.status, 'idle');
});

test('automated scripts observe timing guards before inputs and settle only after control release', native, async t => {
  await ensureOutput();
  const controller = await mockController();
  const { service, events, existingRoot } = await fixture(t, controller);
  await fs.writeFile(path.join(existingRoot, 'test.ecs'), 'A DOWN\nWAIT 30000');
  assert.deepEqual(await service.validateTaskScript('test.ecs'), { requiresVideo: false });
  const tooLate = Object.assign(new Error('目标帧已过'), { code: 'MISSED_TRIGGER' });
  let timingChecks = 0;
  await assert.rejects(service.runTaskScript('test.ecs', {
    beforeStart() { timingChecks++; throw tooLate; },
  }), error => error === tooLate && error.code === 'MISSED_TRIGGER');
  assert.equal(timingChecks, 1);
  assert.equal((await controller.call('controller.status')).owned, false);
  const history = (await controller.call('controller.debug')).history;
  assert.ok(history.every(row => row.bytes[0] === 0 && row.bytes[1] === 0));

  const abort = new AbortController();
  const timestamps = [];
  const reports = [];
  controller.on('event', event => { if (event.event === 'controller.state') reports.push(event.state); });
  const running = service.runTaskScript('test.ecs', {
    text: 'PRINT "task"\nA DOWN\nWAIT 30000', signal: abort.signal,
    beforeStart: () => timestamps.push('guard'), onLog: text => timestamps.push(text.trim()),
  });
  await until(reports, report => report.report.buttons !== 0);
  await assert.rejects(service.request('scripts.run', { path: 'editor.ecs', text: 'B' }), /已有脚本/);
  const stopped = new Error('用户停止本任务');
  abort.abort(stopped);
  await assert.rejects(running, error => error === stopped);
  const status = await controller.call('controller.status');
  assert.equal(status.owned, false);
  assert.equal(status.report.buttons, 0);
  assert.deepEqual(timestamps, ['guard', 'task', 'guard']);
  assert.deepEqual(events, []);
});

test('a naming script that crosses its trigger during WAIT sends no button or stick input', native, async t => {
  await ensureOutput();
  const controller = await mockController();
  const { service } = await fixture(t, controller);
  const missed = Object.assign(new Error('已错过取名触发帧'), { code: 'tid.missedTrigger' });
  let waited = false;
  let checks = 0;
  const sequence = controller.sequence;
  controller.sequence = async args => {
    assert.ok(args.actions.every(action => action.kind === 'wait'), 'input sequence was sent after the trigger passed');
    await sequence(args);
    waited = true;
  };
  await assert.rejects(service.runTaskScript('naming.ecs', {
    text: 'WAIT 10\nA 25',
    beforeStart() {
      checks++;
      if (waited) throw missed;
    },
  }), error => error === missed && error.code === 'tid.missedTrigger');
  assert.equal(checks, 2);
  assert.equal(waited, true);
  const status = await controller.call('controller.status');
  assert.equal(status.owned, false);
  assert.equal(status.report.buttons, 0);
  assert.ok((await controller.call('controller.debug')).history.every(row => row.bytes[0] === 0 && row.bytes[1] === 0));
});

test('automated scripts resolve trusted built-in assets and use their original dependency directory', native, async t => {
  await ensureOutput();
  const controller = await mockController();
  const { service, userData, existingRoot } = await fixture(t, controller);
  const relative = '__builtin__/bdsp-starter/seed.ecs';
  await service.request('scripts.save', { path: relative, text: 'invalid editor-only shadow' });
  const expected = await service.validateTaskScript(relative);
  assert.equal(typeof expected.requiresVideo, 'boolean');
  const sibling = path.join(existingRoot, 'my');
  await fs.mkdir(path.join(sibling, 'lib'), { recursive: true });
  await fs.writeFile(path.join(sibling, 'lib', 'common.ecs'), 'FUNC f()\nPRINT "library"\nENDFUNC');
  const logs = [];
  await service.runTaskScript('my/test.ecs', { text: 'IMPORT "common.ecs"\nf()', onLog: text => logs.push(text.trim()) });
  assert.deepEqual(logs, ['library']);
  assert.deepEqual((await fs.readdir(userData)).sort(), ['script-overrides']);
});

test('task script snapshots preserve the saved text and imported library across edits', native, async t => {
  await ensureOutput();
  const controller = await mockController();
  const { service, existingRoot } = await fixture(t, controller);
  const library = path.join(existingRoot, 'lib');
  const relative = 'snapshot.ecs';
  await fs.mkdir(library);
  await fs.writeFile(path.join(library, 'common.ecs'), 'FUNC f()\nPRINT "original library"\nENDFUNC');
  await service.request('scripts.save', { path: relative, text: 'IMPORT "common.ecs"\nf()\nPRINT "original script"' });
  const snapshot = await service.freezeTaskScript(relative);
  try {
    await fs.writeFile(path.join(library, 'common.ecs'), 'FUNC f()\nPRINT "changed library"\nENDFUNC');
    await service.request('scripts.save', { path: relative, text: 'PRINT "changed script"' });
    const output = [];
    const result = await service.runTaskScript(relative, { snapshot, onLog: text => output.push(text.trim()) });
    assert.deepEqual(output, ['original library', 'original script']);
    assert.ok(['unconfirmed', 'confirmed'].includes(result.controllerNeutral.status));
  } finally { await snapshot.close(); }
  assert.throws(() => service.runTaskScript(relative, { snapshot }), /快照已失效/);
});

test('recording appends accepted manual transitions with waits and closes open buttons on pause', async t => {
  await ensureOutput();
  const { service, events } = await fixture(t);
  await service.request('scripts.record', { action: 'start' });
  const input = (key, pressed, ts) => service.onManualInput({ key, pressed, ts });
  input('A', true, 100);
  input('A', true, 120);
  input('B', true, 130);
  input('A', false, 160);
  await service.request('scripts.record', { action: 'pause' });
  input('B', false, 200);
  input('X', true, 205);
  await service.request('scripts.record', { action: 'resume' });
  input('X', false, 210);
  input('Y', true, 300);
  await service.onDeviceLost('controller', 'test controller loss');
  assert.deepEqual(events.filter(e => e.type === 'script.recorded').map(e => e.lines), [
    ['A DOWN'], ['WAIT 30', 'B DOWN'], ['WAIT 30', 'A UP'], ['B UP'], ['Y DOWN'], ['Y UP'],
  ]);
  assert.equal(events.at(-1).state.recording, 'off');
});


test('existing scripts may use EXE-neighbor lib and .IL without overwriting legacy files', async t => {
  await ensureOutput();
  const { userData, root, existingRoot } = await fixture(t);
  const legacyRoot = path.join(root, 'legacy');
  await fs.mkdir(path.join(legacyRoot, 'script'), { recursive: true });
  await fs.mkdir(path.join(legacyRoot, 'lib'));
  const legacyScript = path.join(legacyRoot, 'script', '测种.txt');
  const legacyLabel = path.join(legacyRoot, 'script', '对话.IL');
  await fs.writeFile(legacyScript, 'IMPORT "helper.ecs"\r\nWAIT 1\r\n');
  await fs.writeFile(legacyLabel, Buffer.from([1, 2, 3]));
  await fs.writeFile(path.join(legacyRoot, 'lib', 'helper.ecs'), 'FUNC hello()\nENDFUNC');
  const storage = createStorage({ userData, existingRoot, legacyRoot });
  assert.equal((await storage.list()).some(script => script.path === '测种.txt'), true);
  assert.match((await storage.read('测种.txt')).text, /IMPORT "helper.ecs"/);
  const staged = await storage.stage('测种.txt');
  try {
    assert.deepEqual(await fs.readFile(path.join(staged.root, 'ImgLabel', '对话.IL')), Buffer.from([1, 2, 3]));
    assert.match(await fs.readFile(path.join(staged.root, 'lib', 'helper.ecs'), 'utf8'), /FUNC hello/);
  } finally { await staged.close(); }
  await storage.save('测种.txt', 'WAIT 2');
  assert.equal((await storage.read('测种.txt')).text, 'WAIT 2');
  assert.equal(await fs.readFile(legacyScript, 'utf8'), 'IMPORT "helper.ecs"\r\nWAIT 1\r\n');
  assert.deepEqual(await fs.readFile(legacyLabel), Buffer.from([1, 2, 3]));
});

test('pauses inside an imported IF/WHILE call and resumes an edited unexecuted suffix', native, async t => {
  await ensureOutput();
  const controller = await mockController();
  const { service, events, logs, existingRoot } = await fixture(t, controller);
  await fs.mkdir(path.join(existingRoot, 'lib'));
  await fs.writeFile(path.join(existingRoot, 'lib', 'helper.ecs'), [
    'FUNC held()', '$n = 0', 'WHILE $n < 2', '$n += 1', 'IF $n == 1', 'A DOWN', 'WAIT 250', 'A UP', 'ENDIF', 'END', 'ENDFUNC',
  ].join('\n'));
  const text = 'IMPORT "helper.ecs"\nheld()\nPRINT "before edit"';
  await service.request('scripts.run', { path: 'import.ecs', text });
  await until(events, e => e.state?.source === 'lib/helper.ecs' && e.state?.line === 7 && e.state.waitLeftMs > 0);
  await service.request('scripts.pause');
  const { state } = await until(events, e => e.state?.status === 'paused');
  assert.equal(state.source, 'lib/helper.ecs');
  assert.equal(state.line, 7);
  assert.ok(state.waitLeftMs > 0 && state.waitLeftMs <= 250);
  assert.deepEqual(state.caller, { line: 2, source: 'import.ecs' });
  assert.equal((await controller.call('controller.status')).report.buttons, 0);
  const edited = text.replace('before edit', 'after edit');
  assert.deepEqual(await service.request('scripts.resume', { text: edited }), { ok: true });
  await until(events, e => e.state?.status === 'idle');
  assert.deepEqual(logs.map(e => e.message), ['after edit']);
});

test('reports compile and runtime errors at the imported source line without exposing the staging directory', native, async t => {
  await ensureOutput();
  const controller = await mockController();
  const { service, events, existingRoot } = await fixture(t, controller);
  await fs.mkdir(path.join(existingRoot, 'lib'));
  const helper = path.join(existingRoot, 'lib', 'helper.ecs');
  const text = 'IMPORT "helper.ecs"\nbroken()';
  await fs.writeFile(helper, 'FUNC broken()\nWAIT -1\nENDFUNC');
  await service.request('scripts.run', { path: 'errors.ecs', text });
  const runtimeError = (await until(events, e => e.state?.status === 'error')).state.error;
  assert.equal(runtimeError.file, 'lib/helper.ecs');
  assert.equal(runtimeError.line, 2);
  events.length = 0;
  await fs.writeFile(helper, 'FUNC broken()\nWAIT');
  await assert.rejects(service.request('scripts.run', { path: 'errors.ecs', text }));
  const compileError = (await until(events, e => e.state?.status === 'error')).state.error;
  assert.equal(compileError.file, 'lib/helper.ecs');
  assert.doesNotMatch(compileError.message, /script-run-/);
});

test('comments mentioning TesserDetect do not require a video source', native, async t => {
  await ensureOutput();
  const controller = await mockController();
  const { service, events } = await fixture(t, controller);
  for (const text of ['WAIT 1', '# TesserDetect\nWAIT 1']) {
    events.length = 0;
    await service.request('scripts.run', { path: 'wait.ecs', text });
    await until(events, e => e.state?.status === 'idle');
    assert.equal(events.some(e => e.state?.status === 'error'), false);
  }
});

test('standby or repeated controller disconnect closes a pending stick and button exactly once', async t => {
  await ensureOutput();
  const { events, service } = await fixture(t);
  for (const terminate of [() => service.request('scripts.record', { action: 'stop' }), () => service.onDeviceLost('controller')]) {
    events.length = 0;
    await service.request('scripts.record', { action: 'start' });
    service.onManualInput({ key: 'A', pressed: true, ts: 20 });
    service.onManualInput({ side: 'LS', x: 128, y: 0, ts: 30 });
    await Promise.all([terminate(), terminate()]);
    await terminate();
    assert.deepEqual(events.filter(event => event.type === 'script.recorded').flatMap(event => event.lines),
      ['A DOWN', 'WAIT 10', 'LS 90', 'A UP', 'LS RESET']);
    assert.equal(events.filter(event => event.state?.recording === 'off').length, 1);
  }
});


test('manual vision only requires a frame for evaluated statements and releases held input on failure', {
  skip: !process.env.AUTO_BDSP_TEST_DEFER_VIDEO || native.skip,
}, async t => {
  await ensureOutput();
  const controller = await mockController();
  const { service, events } = await fixture(t, controller);
  const status = () => controller.call('controller.status');
  await service.request('scripts.run', { path: 'skip.ecs', text: 'IF FALSE\n$image = @未使用\n$text = OCR(0,0,1,1,"en")\nENDIF\nA 1' });
  await until(events, event => event.state?.status === 'idle');
  assert.equal(events.some(event => event.state?.status === 'error'), false);
  events.length = 0;
  await service.request('scripts.run', { path: 'missing.ecs', text: 'A DOWN\n$text = OCR(0,0,1,1,"en")\nB DOWN' });
  const error = (await until(events, event => event.state?.status === 'error')).state.error;
  assert.equal(error.line, 2);
  assert.equal(error.file, 'missing.ecs');
  assert.match(error.message, /连接视频源/);
  assert.equal((await status()).report.buttons, 0);
  assert.equal((await status()).owned, false);
});


test('recorded diagonal buttons and stick angles replay in the pauseable interpreter', native, async t => {
  await ensureOutput();
  const controller = await mockController();
  const { service, events } = await fixture(t, controller);
  await service.request('scripts.record', { action: 'start' });
  service.onManualInput({ key: 'UP_LEFT', pressed: true, ts: 0 });
  service.onManualInput({ side: 'LS', x: 255, y: 128, ts: 50 });
  service.onManualInput({ key: 'UP_LEFT', pressed: false, ts: 350 });
  await service.request('scripts.record', { action: 'stop' });
  const text = events.filter(event => event.type === 'script.recorded').flatMap(event => event.lines).join('\n');
  assert.equal(text, 'UPLEFT DOWN\nWAIT 50\nLS 0\nWAIT 300\nUPLEFT UP\nLS RESET');
  events.length = 0; // Ignore the idle state from stopping the recorder.
  await service.request('scripts.run', { path: 'recorded.ecs', text });
  await until(events, event => event.state?.canPause && event.state?.line === 4 && event.state?.waitLeftMs > 0);
  assert.equal((await controller.call('controller.status')).report.lx, 255);
  await service.request('scripts.pause');
  await until(events, event => event.state?.status === 'paused');
  assert.equal((await controller.call('controller.status')).report.lx, 128);
  assert.deepEqual(await service.request('scripts.resume', { text }), { ok: true });
  await until(events, event => event.state?.status === 'idle');
  assert.equal((await controller.call('controller.status')).report.lx, 128);
});

test('native WAIT waitLeftMs ticks down while running, freezes when paused, and keeps ticking after resume', native, async t => {
  await ensureOutput();
  const controller = await mockController();
  const { service, events } = await fixture(t, controller);
  const text = 'WAIT 1500\nPRINT "done"';
  await service.request('scripts.run', { path: 'countdown.ecs', text });
  const initial = (await until(events, event => event.state?.status === 'running' && event.state?.waitLeftMs === 1500)).state;
  const ticked = (await until(events, event => event.state?.status === 'running' && event.state?.waitLeftMs > 0 && event.state.waitLeftMs < initial.waitLeftMs - 150)).state;
  assert.ok(ticked.waitLeftMs < initial.waitLeftMs);
  await service.request('scripts.pause');
  const paused = (await until(events, event => event.state?.status === 'paused')).state;
  assert.ok(paused.waitLeftMs > 0 && paused.waitLeftMs < initial.waitLeftMs);
  const pausedCount = events.length;
  await delay(250);
  assert.equal(events.length, pausedCount);
  assert.equal(events.at(-1).state.waitLeftMs, paused.waitLeftMs);
  assert.equal((await service.request('scripts.resume', { text: 'WAIT 100\nPRINT "done"' })).ok, false);
  await delay(150);
  assert.equal(events.at(-1).state.status, 'paused');
  assert.equal(events.at(-1).state.waitLeftMs, paused.waitLeftMs);
  const resumeIndex = events.length;
  assert.deepEqual(await service.request('scripts.resume', { text }), { ok: true });
  const resumedTick = (await until(events, (event, index) => index >= resumeIndex
    && event.state?.status === 'running'
    && typeof event.state?.waitLeftMs === 'number'
    && event.state.waitLeftMs < paused.waitLeftMs - 150)).state;
  assert.ok(resumedTick.waitLeftMs < paused.waitLeftMs);
  await until(events, event => event.state?.status === 'idle');
  const idleCount = events.length;
  await delay(150);
  assert.equal(events.length, idleCount);
});

test('JS stepper WAIT waitLeftMs ticks down while running, freezes when paused, and keeps ticking after resume', async t => {
  await ensureOutput();
  const controller = { async call(method) {
    return method === 'controller.acquire' ? { owner: 'stepper-countdown' } : undefined;
  } };
  const source = 'stepper-countdown.ecs';
  const compile = {
    async call() {
      return { metadata: { requires_video: false }, ast: { libraries: [], main: { source, statements: [
        { node: 'Wait', location: { source, line: 1 }, duration: { node: 'Literal', value: { integer: '900' } } },
        { node: 'CallStatement', name: 'PRINT', location: { source, line: 2 }, arguments: [{ node: 'Literal', value: 'ok' }] },
      ] } } };
    },
    async close() {},
  };
  const { service, events } = await fixture(t, controller, { executable: undefined, createClient: () => compile });
  await service.request('scripts.run', { path: source, text: 'WAIT 900\nPRINT "ok"' });
  await until(events, event => event.state?.status === 'running' && event.state?.waitLeftMs === 900);
  const ticked = (await until(events, event => event.state?.status === 'running' && event.state?.waitLeftMs > 0 && event.state.waitLeftMs < 750)).state;
  assert.ok(ticked.waitLeftMs < 900);
  await service.request('scripts.pause');
  const paused = (await until(events, event => event.state?.status === 'paused')).state;
  const pausedCount = events.length;
  await delay(250);
  assert.equal(events.length, pausedCount);
  assert.equal(events.at(-1).state.waitLeftMs, paused.waitLeftMs);
  const resumeIndex = events.length;
  assert.deepEqual(await service.request('scripts.resume', { text: 'WAIT 900\nPRINT "ok"' }), { ok: true });
  const resumedTick = (await until(events, (event, index) => index >= resumeIndex
    && event.state?.status === 'running'
    && typeof event.state?.waitLeftMs === 'number'
    && event.state.waitLeftMs < paused.waitLeftMs - 150)).state;
  assert.ok(resumedTick.waitLeftMs < paused.waitLeftMs);
  await until(events, event => event.state?.status === 'idle');
  const idleCount = events.length;
  await delay(150);
  assert.equal(events.length, idleCount);
});
