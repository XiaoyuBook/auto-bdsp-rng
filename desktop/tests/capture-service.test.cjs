const { EventEmitter } = require('node:events');
const { existsSync } = require('node:fs');
const { mkdir, mkdtemp, rm } = require('node:fs/promises');
const path = require('node:path');
const { setTimeout: delay } = require('node:timers/promises');
const { inflateSync } = require('node:zlib');
const test = require('node:test');
const assert = require('node:assert/strict');
const { createCapture } = require('../capture-service.cjs');
const { createDevices } = require('../devices.cjs');
const { createAutomationController } = require('../src/automation-controller.cjs');
const { createOcr } = require('../ocr-service.cjs');
const { createFrameStore, encodeBgrPng, readRuntimeFrame } = require('../frames.cjs');
const { RuntimeClient, runtimeExecutable } = require('../runtime-client.cjs');

const executable = runtimeExecutable({ packaged: false });
const nativeAvailable = process.platform === 'win32' && existsSync(executable);
const words = ['12345678', '87654321', '87654321', '12345678'];
const pair = ['1234567887654321', '8765432112345678'];
const roi = { x: 1, y: 1, w: 3, h: 2 };
const input = { configId: 'config_cave', seed0: pair[0], seed1: pair[1], maxAdv: 1_000_000 };

class FakeRuntime extends EventEmitter {
  calls = [];
  closed = false;
  terminated = false;

  call(method, params) {
    this.calls.push({ method, params });
    return this.respond?.(method, params) ?? Promise.resolve({});
  }

  terminate() { this.terminated = true; }
  async close() { this.closed = true; }
}

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}

async function waitFor(getValue) {
  const deadline = Date.now() + 8_000;
  do {
    const value = await getValue();
    if (value) return value;
    await delay(20);
  } while (Date.now() < deadline);
  assert.fail('Expected state did not arrive');
}

async function startSyntheticVideo(client, width, height, fps) {
  // All instances share the native capture mutex, including test-mode ones.
  // Retry the sanctioned API if an independent Electron test is using it.
  const deadline = Date.now() + 35_000;
  let state;
  do {
    await client.call('video.start', { deviceId: 'synthetic', width, height, fps });
    state = await waitFor(async () => {
      const video = await client.call('video.status');
      return video.status === 'connected' || video.status === 'failed' ? video : undefined;
    });
    if (state.status === 'connected') return state;
    if (state.code !== 'DEVICE_BUSY') break;
    await delay(200);
  } while (Date.now() < deadline);
  assert.fail(`Synthetic video connection failed: ${state.code}: ${state.message}`);
}

async function template() {
  const pixels = Buffer.from([0, 0, 0, 255, 255, 255, 230, 230, 230, 25, 25, 25]);
  const png = await encodeBgrPng({ width: 2, height: 2, pixels });
  return `data:image/png;base64,${png.toString('base64')}`;
}

async function captureFixture(t, options = {}) {
  const clients = [];
  const events = [];
  const activeConfigs = [];
  const config = {
    saved: { roi, threshold: 0.85, templateUrl: await template(), npc: 1, advanced: { timeDelay: 2 } },
    get(id, { useDraft } = {}) { return id === 'config_cave' ? (useDraft ? this.draft : this.saved) : undefined; },
    setActive(id) { activeConfigs.push(id); },
  };
  const state = { video: { status: 'connected', sourceId: 'camera-a', width: 10, height: 6, sharedMemory: { name: 'mock' } } };
  const service = createCapture({
    createClient: role => {
      assert.equal(role, 'blink');
      const client = new FakeRuntime();
      clients.push(client);
      return client;
    },
    config,
    getVideo: () => state.video,
    emit: event => events.push(event),
    ...options,
  });
  t.after(() => service.close());
  return { service, clients, events, config, activeConfigs, state };
}

async function userDataFixture(t) {
  const root = path.resolve(__dirname, '..', '.test-output');
  await mkdir(root, { recursive: true });
  const directory = await mkdtemp(path.join(root, 'capture-ocr-'));
  t.after(() => rm(directory, { recursive: true, force: true }));
  return directory;
}

function syntheticFrame(sourceId, variant = 0) {
  const width = 8, height = 6, stride = 28;
  const pixels = Buffer.alloc(stride * height, 0xff);
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) {
      pixels.set([variant + x, 20 + y, 40 + x + y], y * stride + x * 3);
    }
  }
  return { sourceId, width, height, sourceWidth: width, sourceHeight: height, stride, pixels, format: 'BGR24' };
}

function pngPixels(b64) {
  const png = Buffer.from(b64, 'base64');
  assert.equal(png.subarray(0, 8).toString('hex'), '89504e470d0a1a0a');
  const width = png.readUInt32BE(16), height = png.readUInt32BE(20);
  const chunks = [];
  for (let offset = 8; offset < png.length;) {
    const size = png.readUInt32BE(offset);
    if (png.toString('ascii', offset + 4, offset + 8) === 'IDAT') chunks.push(png.subarray(offset + 8, offset + 8 + size));
    offset += size + 12;
  }
  const decoded = inflateSync(Buffer.concat(chunks));
  const pixels = [];
  for (let y = 0; y < height; y++) {
    const row = y * (width * 3 + 1);
    assert.equal(decoded[row], 1);
    const rgb = [0, 0, 0];
    for (let x = 0; x < width; x++) {
      for (let c = 0; c < 3; c++) {
        rgb[c] = (rgb[c] + decoded[row + 1 + x * 3 + c]) & 255;
        pixels.push(rgb[c]);
      }
    }
  }
  return { width, height, pixels };
}

test('Seed and TID use the persisted eye, same native mapping, exact capture counts and raw recovered words', async t => {
  const { service, clients, events, config, activeConfigs } = await captureFixture(t);
  for (const [mode, nativeMode, total] of [['seed', 'recover', 40], ['tid', 'munchlax', 64]]) {
    const index = events.length;
    await service.request('capture.start', { mode, configId: 'config_cave', threshold: 0.5, video: { sharedMemory: 'untrusted' } });
    const client = clients.at(-1);
    const [{ method, params }] = client.calls;
    assert.equal(method, 'blink.start');
    assert.equal(params.mode, nativeMode);
    assert.equal(params.eye, config.saved.templateUrl);
    assert.equal(params.threshold, 0.85);
    assert.equal(params.npc, 1);
    assert.deepEqual(params.roi, { x: 1, y: 1, width: 3, height: 2 });
    assert.deepEqual(params.video, { sharedMemory: { name: 'mock' } });
    assert.equal(params.timeDelay, 2);
    client.emit('event', { event: 'progress', captured: total - 1 });
    client.emit('event', { event: 'solving' });
    client.emit('event', { event: 'result', result: { rawWords: words, words: ['A', 'B', 'C', 'D'] } });
    await waitFor(() => events.at(-1)?.type === 'capture.result');
    assert.deepEqual(events.slice(index, -1).map(({ done, total: target }) => [done, target]), [[0, total], [total - 1, total], [total, total]]);
    const result = events.at(-1);
    assert.equal(result.ok, true);
    assert.deepEqual(result.seeds, words);
    assert.deepEqual([result.seed0, result.seed1, result.adv], [...pair, 0]);
    assert.equal(result.mode, mode);
    assert.ok(Math.abs(Date.now() - result.measuredAt) < 5_000);
    assert.deepEqual(client.calls.map(call => call.method), ['blink.start']);
    assert.equal(client.closed, false);
    assert.equal(service.isBusy(), false);
  }
  assert.equal(clients[0].closed, true);
  await service.close();
  assert.equal(clients[1].closed, true);
  assert.deepEqual(activeConfigs, ['config_cave', null, 'config_cave', null]);
});

test('normal and one-PK correction retain the original seed and return native matched advances', async t => {
  const { service, clients, events } = await captureFixture(t);
  for (const [npcMode, total, adv] of [['normal', 7, 0], ['onePkNpc', 20, 48_123]]) {
    await service.request('capture.correct', { ...input, npcMode });
    const client = clients.at(-1);
    const params = client.calls[0].params;
    assert.equal(params.mode, 'reidentify');
    assert.equal(params.noisy, npcMode === 'onePkNpc');
    assert.deepEqual(params.seed, words);
    assert.deepEqual([params.searchMin, params.searchMax], [0, input.maxAdv + 1]);
    assert.deepEqual(events.at(-1), { type: 'capture.progress', mode: 'correction', done: 0, total });
    client.emit('event', { event: 'result', result: { matchedAdvance: adv, baselineAdvances: adv + 4 } });
    await waitFor(() => events.at(-1)?.type === 'capture.result');
    const result = events.at(-1);
    assert.equal(result.ok, true);
    assert.deepEqual([result.seed0, result.seed1, result.adv], [...pair, adv]);
  }
});

test('stopping is idempotent and blocks late native events from the stopped worker', async t => {
  const { service, clients, events } = await captureFixture(t);
  const start = () => service.request('capture.start', { mode: 'seed', configId: 'config_cave' });
  await start();
  await assert.rejects(start(), /已有任务/);
  const first = clients[0];
  await Promise.all([service.request('capture.stop'), service.request('capture.stop')]);
  assert.match(events.at(-1).message, /已停止捕获/);
  assert.equal(events.filter(e => e.type === 'capture.result').length, 1);
  await start();
  first.emit('event', { event: 'result', result: { rawWords: words } });
  first.emit('offline', new Error('old worker'));
  assert.equal(events.at(-1).type, 'capture.progress');
  clients[1].emit('offline', new Error('new worker failed'));
  await waitFor(() => events.at(-1)?.type === 'capture.result');
  assert.match(events.at(-1).message, /new worker failed/);
  assert.equal(clients[1].closed, true);
});

test('capture validates input, stops on a video switch and allows retry against the new mapping', async t => {
  const { service, clients, events, state, config } = await captureFixture(t);
  const start = (id = 'config_cave') => service.request('capture.start', { mode: 'seed', configId: id });
  await assert.rejects(start('missing'), /未找到/);
  await assert.rejects(service.request('capture.correct', { ...input, seed0: 'ZZ', npcMode: 'normal' }), /十六进制/);
  await assert.rejects(service.request('capture.correct', { ...input, maxAdv: 1_000_001, npcMode: 'normal' }), /最大搜索/);
  const saved = config.saved;
  config.saved = { ...saved, roi: { ...roi, x: 20 } };
  await assert.rejects(start(), /超出当前视频画面/);
  assert.equal(clients.length, 0);
  config.saved = saved;
  await start();
  state.video = { ...state.video, sourceId: 'camera-b', sharedMemory: { name: 'new' } };
  await service.onDeviceLost('video', '视频源已切换');
  assert.equal(events.at(-1).ok, false);
  assert.match(events.at(-1).message, /切换/);
  assert.equal(clients[0].closed, true);
  await start();
  assert.deepEqual(clients[1].calls[0].params.video, { sharedMemory: { name: 'new' } });
  const before = events.length;
  await service.close();
  assert.equal(events.length, before);
  assert.equal(clients[1].closed, true);
  await assert.rejects(start(), /关闭/);
});

test('live state comes from native tracking and stop/reopen preserves the latest real state and accepted Seed', async t => {
  const { service, clients, events, state, config } = await captureFixture(t);
  const start = useDraft => service.request('capture.start', { mode: 'tid', configId: 'config_cave', useDraft });
  await start(false);
  const native = clients[0];
  native.emit('event', { event: 'solving' });
  native.emit('event', { event: 'result', result: { rawWords: words } });
  const firstResult = events.at(-1);
  const accepted = { mode: 'tid', seed0: pair[0], seed1: pair[1], adv: 0, measuredAt: firstResult.measuredAt };
  assert.deepEqual(await service.request('capture.state'), { accepted, live: true, attempt: {
    mode: 'tid', status: 'success', done: 64, total: 64, message: firstResult.message,
  } });
  const tracked = ['0001000200030004', '0005000600070008'];
  const advance = advances => native.emit('event', { event: 'tracking', tracking: { advances, pair: tracked } });
  advance(2);
  assert.equal(events.at(-1).type, 'capture.live');
  assert.equal(events.at(-1).active, true);
  assert.deepEqual([events.at(-1).seed0, events.at(-1).seed1, events.at(-1).adv], [...tracked, 2]);
  const tickCount = events.length;
  advance(2);
  assert.equal(events.length, tickCount);
  await service.request('capture.liveStop');
  assert.equal(events.at(-1).active, false);
  assert.equal((await service.request('capture.state')).live, false);
  advance(5);
  assert.equal(events.at(-1).adv, 2);
  await service.request('capture.liveStart');
  assert.equal(events.at(-1).active, true);
  assert.equal(events.at(-1).adv, 5);

  config.draft = { ...config.saved, threshold: 0.91, roi: { x: 2, y: 2, w: 4, h: 3 } };
  await start(true);
  assert.equal(clients[1].calls[0].params.threshold, 0.91);
  assert.deepEqual(clients[1].calls[0].params.roi, { x: 2, y: 2, width: 4, height: 3 });
  assert.equal(events.at(-1).test, true);
  clients[1].emit('event', { event: 'result', result: { rawWords: ['1', '2', '3', '4'] } });
  await waitFor(() => events.at(-1)?.type === 'capture.result');
  assert.equal(events.at(-1).test, true);
  assert.deepEqual((await service.request('capture.state')).accepted, accepted);
  assert.equal(clients[1].closed, true);
  assert.equal(native.closed, false);

  await start(false);
  assert.equal(native.closed, true);
  await service.request('capture.stop');
  assert.deepEqual((await service.request('capture.state')).accepted, accepted);
  assert.equal((await service.request('capture.state')).attempt.status, 'stopped');
  state.video = null;
  await assert.rejects(service.request('capture.liveStart'), /先成功/);
});

for (const [mode, total, expected] of [['correction', 20, 1], ['seed', 40, 3], ['tid', 64, 6]]) {
  test(`${mode} sends ${expected} short L taps during ${total} blinks and ignores duplicate progress`, async t => {
    const taps = [];
    let connected = true;
    const { service, clients } = await captureFixture(t, {
      tapButton: async (key, ms, signal) => { signal.throwIfAborted(); taps.push([key, ms]); },
      isControllerReady: () => connected,
    });
    if (mode === 'correction') await service.request('capture.correct', { ...input, npcMode: 'onePkNpc' });
    else await service.request('capture.start', { mode, configId: 'config_cave' });
    const blink = clients[0];
    const progress = captured => blink.emit('event', { event: 'progress', captured });
    for (let milestone = 10; milestone < total; milestone += 10) {
      progress(milestone);
      await waitFor(() => taps.length === milestone / 10);
      progress(milestone);
    }
    progress(total);
    await service.request('capture.stop');
    assert.deepEqual(taps, Array.from({ length: expected }, () => ['L', 50]));
    connected = false;
    await service.request('capture.start', { mode: 'seed', configId: 'config_cave' });
    clients[1].emit('event', { event: 'progress', captured: 15 });
    await service.request('capture.stop');
    assert.equal(taps.length, expected);
  });
}

test('OCR submits the exact ROI from the requested raw frame and persists regions across restarts', async t => {
  const userData = await userDataFixture(t);
  const frames = createFrameStore();
  frames.setSource('camera-a');
  const { frameId } = frames.add(syntheticFrame('camera-a'));
  const ref = { frameId, sourceId: 'camera-a' };
  frames.pin(ref);
  frames.add(syntheticFrame('camera-a', 100));
  const runtime = new FakeRuntime();
  runtime.respond = () => ({ text: '\n 42 ' });
  let starts = 0;
  const createClient = role => { assert.equal(role, 'ocr'); starts++; return runtime; };
  const service = createOcr({ createClient, frames, userData });
  t.after(() => service.close());
  const regions = await service.request('ocr.regions');
  assert.equal(regions.length, 11);
  assert.deepEqual(regions.find(x => x.id === 'shinyDialog').rect, { x: 0, y: 3, w: 8, h: 3 });
  await assert.rejects(service.request('ocr.test', { id: 'atk', ...ref }), /框选/);
  await assert.rejects(service.request('ocr.setRegion', { id: 'atk', ...ref, rect: { ...roi, x: 8 } }), /超出原始画面/);
  await service.request('ocr.setRegion', { id: 'atk', ...ref, rect: roi });
  assert.equal(starts, 0);
  assert.deepEqual(await service.request('ocr.test', { id: 'atk', ...ref }), { text: '42', ok: true });
  assert.equal(starts, 1);
  const [{ method, params }] = runtime.calls;
  assert.equal(method, 'ocr.inspect');
  assert.equal(params.operation, 'field');
  assert.equal(params.field, 'attack');
  assert.deepEqual(params.regions, { attack: [0, 0, 3, 2] });
  assert.deepEqual(pngPixels(params.imageBase64), {
    width: 3, height: 2,
    pixels: [42, 21, 1, 43, 21, 2, 44, 21, 3, 43, 22, 1, 44, 22, 2, 45, 22, 3],
  });
  const result = (await service.request('ocr.regions')).find(x => x.id === 'atk');
  assert.deepEqual([result.isDefault, result.lastResult], [false, '42']);
  await service.close();
  const reopened = createOcr({ createClient, frames, userData });
  t.after(() => reopened.close());
  const loaded = (await reopened.request('ocr.regions')).find(x => x.id === 'atk');
  assert.deepEqual(loaded.rect, roi);
  assert.equal(loaded.lastResult, undefined);
});

test('OCR rejects evicted and foreign frames and ignores results from a source switched during recognition', async t => {
  const userData = await userDataFixture(t);
  let now = 0;
  const frames = createFrameStore({ now: () => now, maxAgeMs: 100 });
  frames.setSource('camera-a');
  const { frameId } = frames.add(syntheticFrame('camera-a'));
  const runtime = new FakeRuntime();
  const response = deferred();
  runtime.respond = () => response.promise;
  const service = createOcr({ createClient: () => runtime, frames, userData });
  t.after(() => service.close());
  await assert.rejects(service.request('ocr.test', { id: 'shinyDialog', frameId, sourceId: 'old-source' }), { code: 'FRAME_EXPIRED' });
  now += 100;
  await assert.rejects(service.request('ocr.setRegion', { id: 'displayTid', frameId, rect: roi }), { code: 'FRAME_EXPIRED' });
  assert.equal(runtime.calls.length, 0);
  frames.add(syntheticFrame('camera-a'));
  const pending = service.request('ocr.test', { id: 'shinyDialog', sourceId: 'camera-a' });
  const lost = assert.rejects(pending, { code: 'FRAME_EXPIRED' });
  await waitFor(() => runtime.calls.length > 0);
  await assert.rejects(service.request('ocr.test', { id: 'shinyDialog' }), /正在运行/);
  frames.setSource('camera-b');
  frames.add(syntheticFrame('camera-b'));
  response.resolve({ text: 'old source' });
  await lost;
  assert.equal((await service.request('ocr.regions')).find(x => x.id === 'shinyDialog').lastResult, undefined);
});

test('mock EasyCon receives only the six L button reports for a 64-blink manual TID capture', { skip: !nativeAvailable, timeout: 15_000 }, async t => {
  const devices = createDevices({ createClient: role => new RuntimeClient({ executable, role, testMode: true }), emit: () => {} });
  t.after(() => devices.close());
  await devices.request('devices.connectEasyCon', { port: 'mock' });
  const { controller } = devices;
  const neutral = (await controller.call('controller.debug')).report;
  const completed = [];
  const { service, clients } = await captureFixture(t, {
    isControllerReady: () => devices.getState().easycon.status === 'connected',
    async tapButton(key, holdMs, signal) {
      const actions = createAutomationController({ controller, signal });
      try {
        assert.deepEqual([key, holdMs], ['L', 50]);
        await actions.request('keepalive');
        completed.push(key);
      } finally { await actions.close(); }
    },
  });
  await service.request('capture.start', { mode: 'tid', configId: 'config_cave' });
  for (let n = 10; n <= 60; n += 10) {
    clients[0].emit('event', { event: 'progress', captured: n });
    await waitFor(() => completed.length === n / 10);
  }
  clients[0].emit('event', { event: 'progress', captured: 64 });
  await service.request('capture.stop');
  const { history, report } = await controller.call('controller.debug');
  const buttons = history.map(({ bytes }) => ((bytes[0] << 9) | (bytes[1] << 2) | (bytes[2] >> 5)) & 0xffff);
  assert.deepEqual(buttons.filter(mask => mask !== 0), Array(6).fill(16));
  assert.deepEqual(report, neutral);
});

test('packaged native blink consumes a shared synthetic video session and reaps on stop', { skip: !nativeAvailable, timeout: 55_000 }, async t => {
  const videoClient = new RuntimeClient({ executable, role: 'video', testMode: true });
  const blinkClients = [];
  let currentVideo;
  const events = [];
  const saved = { roi: { x: 2, y: 10, w: 20, h: 20 }, threshold: 0.85, npc: 0, templateUrl: await template() };
  const capture = createCapture({
    createClient: role => {
      const worker = new RuntimeClient({ executable, role });
      blinkClients.push({ worker, events: [] });
      worker.on('event', e => blinkClients.at(-1).events.push(e));
      return worker;
    },
    config: { get: () => saved }, getVideo: () => currentVideo, emit: e => events.push(e),
  });
  t.after(async () => { await capture.close(); await videoClient.close(); });
  const connected = await startSyntheticVideo(videoClient, 320, 240, 60);
  currentVideo = { ...connected, sourceId: connected.session };
  for (const mode of ['seed', 'tid']) {
    await capture.request('capture.start', { mode, configId: 'known' });
    const blink = blinkClients.at(-1);
    await waitFor(() => blink.events.find(e => e.event === 'progress'));
    await capture.request('capture.stop');
    assert.equal(blink.worker.child, null);
    assert.equal(events.at(-1).ok, false);
    assert.match(events.at(-1).message, /已停止捕获/);
  }
});

test('packaged native recovery matches fixed Project_Xs states for all manual modes', { skip: !nativeAvailable, timeout: 15_000 }, async t => {
  const worker = new RuntimeClient({ executable, role: 'blink' });
  t.after(() => worker.close());
  // Expected values from the upstream tests/fixtures/blink/reference.json cases
  // recover/0/0, munchlax/0, reidentify/1 and noisy/0/100000.
  const munchlaxState = words.map(word => Number.parseInt(word, 16));
  const munchlaxIntervals = [1];
  for (let i = 0; i < 63; i++) {
    const [first, , , last] = munchlaxState;
    const shifted = first ^ (first << 11);
    const next = (shifted ^ (shifted >>> 8) ^ last ^ (last >>> 19)) >>> 0;
    munchlaxState.shift();
    munchlaxState.push(next);
    const fraction = (next & 0x7fffff) / 8388607;
    munchlaxIntervals.push((fraction * 100 + (1 - fraction) * 370) / 30 - 0.048);
  }
  const calibrationBlinks = [0, 1, 0, 0, 0, 0, 0, 1, 1, 1, 0, 0, 1, 0, 0, 1, 1, 0, 0, 1];
  const calibrationIntervals = [9, 15, 13, 6, 6, 17, 3, 6, 22, 7, 5, 5, 24, 1, 11, 7, 1, 24, 6, 1];
  const cases = [
    {
      config: { mode: 'recover' },
      blinks: [0, 0, 0, 0, 1, 1, 0, 0, 1, 1, 0, 0, 0, 1, 1, 0, 0, 1, 1, 1, 1, 1, 1, 0, 1, 0, 0, 0, 0, 0, 1, 1, 1, 0, 1, 1, 1, 1, 1, 0],
      intervals: [0, 12, 2, 5, 3, 14, 3, 11, 19, 2, 9, 9, 4, 14, 5, 21, 7, 10, 2, 2, 6, 13, 7, 1, 10, 23, 3, 12, 3, 7, 1, 1, 5, 10, 10, 3, 2, 4, 3, 31],
      expected: ['1795FFE2', '09C4C433', '1558ABCB', 'B14E9CD4'],
      adv: null,
    },
    {
      config: { mode: 'munchlax' }, blinks: [], intervals: munchlaxIntervals,
      expected: ['93B8E905', '81BCB1A5', 'E013BEBD', 'B25F0397'], adv: null,
    },
    {
      config: { mode: 'reidentify', searchMin: 1500 },
      blinks: calibrationBlinks.slice(0, 7), intervals: calibrationIntervals.slice(0, 7),
      expected: ['741D94B9', '7EDEA790', 'AC7563F4', 'DA62F869'], adv: 1569,
    },
    {
      config: { mode: 'reidentify', noisy: true, searchMax: 100_000 },
      blinks: calibrationBlinks, intervals: calibrationIntervals,
      expected: ['EC6222D8', '3A682154', '49C92620', 'B2656201'], adv: 1690,
    },
  ];
  for (const { config, blinks, intervals, expected, adv } of cases) {
    const recovered = await worker.call('blink.recover', {
      config: { seed: words, npc: 0, noisy: false, searchMin: 0, searchMax: 10_000, ...config }, blinks, intervals,
    });
    assert.deepEqual(recovered, {
      words: expected, pair: [expected[0] + expected[1], expected[2] + expected[3]], matchedAdvance: adv,
    });
  }
});

test('packaged native OCR reads text from the ROI of an original synthetic video frame', { skip: !nativeAvailable, timeout: 75_000 }, async t => {
  const userData = await userDataFixture(t);
  const videoClient = new RuntimeClient({ executable, role: 'video', testMode: true });
  const frameStore = createFrameStore();
  const service = createOcr({
    createClient: role => new RuntimeClient({ executable, role, startupTimeout: 30_000 }), frames: frameStore, userData,
  });
  t.after(async () => { await service.close(); await videoClient.close(); });
  const connected = await startSyntheticVideo(videoClient, 640, 360, 30);
  const raw = await waitFor(() => readRuntimeFrame(connected));
  frameStore.setSource(connected.session);
  const { frameId } = frameStore.add(raw);
  const ref = { frameId, sourceId: connected.session };
  await service.request('ocr.setRegion', { id: 'shinyDialog', ...ref, rect: { x: 18, y: 235, w: 400, h: 45 } });
  const recognized = await service.request('ocr.test', { id: 'shinyDialog', ...ref });
  assert.equal(recognized.ok, true);
  assert.match(recognized.text, /AUTO\s*POKE\s*RNG/i);
});
