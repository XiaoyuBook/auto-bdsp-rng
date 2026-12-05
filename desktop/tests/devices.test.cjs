const assert = require('node:assert/strict');
const { EventEmitter } = require('node:events');
const { existsSync } = require('node:fs');
const http = require('node:http');
const path = require('node:path');
const { setTimeout: delay } = require('node:timers/promises');
const { inflateSync } = require('node:zlib');
const { test } = require('node:test');
const { createDevices } = require('../devices.cjs');
const { createFrameStore, encodeBgrPng, readRuntimeFrame } = require('../frames.cjs');
const { createPreviewStream } = require('../preview-stream.cjs');
const { RuntimeClient } = require('../runtime-client.cjs');
const { createSession } = require('../session.cjs');

const bgr = Buffer.from([255, 0, 0, 0, 0, 255, 0, 255, 0, 10, 20, 30]);
const videoParams = { device: 'Capture A', api: 'mf' };
const mockCameras = [ { id: 'device-a', name: 'Capture A', index: 0 }, { id: 'device-b', name: 'Capture B', index: 1 } ];

function readPng(png) {
  const width = png.readUInt32BE(16), height = png.readUInt32BE(20);
  let compressed = [];
  for (let offset = 8; offset < png.length;) {
    const length = png.readUInt32BE(offset);
    if (png.toString('ascii', offset + 4, offset + 8) === 'IDAT') compressed.push(png.subarray(offset + 8, offset + 8 + length));
    offset += length + 12;
  }
  const lines = inflateSync(Buffer.concat(compressed));
  const rgb = Buffer.alloc(width * height * 3);
  for (let y = 0; y < height; y++) {
    const lineOffset = y * (width * 3 + 1);
    assert.equal(lines[lineOffset], 1);
    for (let x = 0; x < width * 3; x++) rgb[y * width * 3 + x] = lines[lineOffset + 1 + x] + (x < 3 ? 0 : rgb[y * width * 3 + x - 3]);
  }
  return { width, height, rgb: [...rgb] };
}

const readPreview = frame => readPng(Buffer.from(frame.url.split(',')[1], 'base64'));

async function until(predicate) {
  for (let i = 0; i < 300; i++) {
    const result = predicate();
    if (result) return result;
    await delay(10);
  }
  assert.fail('Device state or frame did not arrive.');
}

class MockRuntime extends EventEmitter {
  constructor(role) {
    super();
    this.role = role;
    this.count = 0;
    this.calls = [];
    this.pressed = new Set();
    this.state = { status: 'idle' };
  }

  change(state) {
    this.state = state;
    this.emit('event', { event: `${this.role}.state`, state });
  }

  async call(method, args = {}) {
    this.calls.push({ method, args });
    switch (method) {
      case 'video.list': return mockCameras;
      case 'video.start': {
        this.change({ status: 'idle' });
        this.change({ status: 'connecting' });
        const session = `source-${++this.count}`;
        this.change({ status: 'connected', deviceId: args.deviceId, backend: args.backend, width: 2, height: 2,
          session, sharedMemory: { name: session }, baseUrl: 'http://127.0.0.1:12345', token: 'private', reportedFps: 60 });
        return { accepted: true };
      }
      case 'video.stop': this.change({ status: 'idle' }); return this.state;
      case 'controller.list': return [{ id: 'COM4' }, { id: 'COM8' }];
      case 'controller.connect': {
        ++this.count;
        this.change({ status: 'idle' });
        this.change({ status: 'connected', name: args.port, owned: false, running: false });
        return this.state;
      }
      case 'controller.status': return this.state;
      case 'controller.key': {
        if (args.down) this.pressed.add(args.key);
        else this.pressed.delete(args.key);
        return this.state;
      }
      case 'controller.acquire': {
        this.pressed.clear();
        this.change({ ...this.state, owned: true });
        return { owner: 'lease' };
      }
      case 'controller.sequence': {
        this.emit('event', { event: 'controller.action.done', operation: 'finished', status: 'completed' });
        return { operation: 'finished' };
      }
      case 'controller.release':
      case 'controller.stop':
      case 'controller.reset': {
        this.pressed.clear();
        this.change({ ...this.state, owned: false, running: false });
        return this.state;
      }
      case 'controller.disconnect': {
        assert.equal(this.pressed.size, 0);
        this.change({ status: 'idle' });
        return this.state;
      }
      default: throw new Error(`Unexpected mock RPC ${method}`);
    }
  }

  terminate() { this.emit('offline', new Error(`${this.role} offline`)); }
  async close() { this.state = { status: 'idle' }; }
}

function httpFrame(sourceId, sequence, headers = {}) {
  return new Response(bgr, { headers: {
    'content-length': String(bgr.length), 'x-frame-session': sourceId, 'x-frame-sequence': String(sequence),
    'x-frame-timestamp-ns': String(sequence * 1000), 'x-frame-width': '2', 'x-frame-height': '2',
    'x-frame-stride': '6', 'x-frame-format': 'BGR24', ...headers,
  } });
}

function fixture(t, options = {}) {
  const clients = Object.fromEntries(['video', 'controller'].map(role => [role, new MockRuntime(role)]));
  const session = createSession('test');
  const records = [], losses = [], events = [];
  const devices = createDevices({
    createClient: role => clients[role],
    emit: event => { events.push(event); session.publish(event); },
    onDisconnect: (...args) => losses.push(args), onManualInput: event => records.push(event),
    fetchFrame: async (url, init) => {
      assert.equal(init.headers.Authorization, 'Bearer private');
      const source = url.searchParams.get('session');
      return httpFrame(source, Number(url.searchParams.get('after')) + 1);
    },
    previewIntervalMs: 20, controllerPollMs: 40, ...options,
  });
  t.after(() => devices.close());
  return { devices, clients, records, losses, events, session };
}

test('frame cache isolates raw bytes, honors pin/age/bytes and invalidates on source change', () => {
  let clock = 0;
  const frames = createFrameStore({ maxAgeMs: 30, maxBytes: 24, now: () => clock });
  frames.setSource('camera-1');
  const pixels = Buffer.from(bgr);
  const first = frames.add({ sourceId: 'camera-1', pixels });
  pixels.fill(0);
  const ref = { frameId: first.frameId, sourceId: 'camera-1' };
  frames.get(ref).pixels.fill(99);
  assert.deepEqual(frames.get(ref).pixels, bgr);
  frames.pin(ref);
  clock = 10;
  const old = frames.add({ sourceId: 'camera-1', pixels });
  clock = 20;
  const latest = frames.add({ sourceId: 'camera-1', pixels });
  assert.throws(() => frames.get({ frameId: old.frameId }), { code: 'FRAME_EXPIRED' });
  assert.deepEqual(frames.get(ref).pixels, bgr);
  assert.equal(frames.latest().frameId, latest.frameId);
  assert.throws(() => frames.get({ ...ref, sourceId: 'wrong-camera' }), { code: 'FRAME_EXPIRED' });
  clock = 30;
  assert.throws(() => frames.get(ref), { code: 'FRAME_EXPIRED' });
  frames.hold({ frameId: latest.frameId, sourceId: 'camera-1' });
  clock = 1000;
  assert.equal(frames.get({ frameId: latest.frameId, sourceId: 'camera-1' }).frameId, latest.frameId);
  frames.releaseHold();
  assert.throws(() => frames.get({ frameId: latest.frameId, sourceId: 'camera-1' }), { code: 'FRAME_EXPIRED' });
  frames.setSource('camera-2');
  assert.equal(frames.latest(), null);
  assert.throws(() => frames.get(latest), { code: 'FRAME_EXPIRED' });
  assert.ok(frames.add({ sourceId: 'camera-2', pixels }).frameId > latest.frameId);
});

test('PNG output maps BGR24 to RGB and respects source stride and preview scale', async () => {
  const padded = Buffer.concat([bgr.subarray(0, 6), Buffer.from([88, 99]), bgr.subarray(6)]);
  const Image = { width: 2, height: 2, stride: 8, pixels: padded };
  assert.deepEqual(readPng(await encodeBgrPng(Image)), { width: 2, height: 2, rgb: [0, 0, 255, 255, 0, 0, 0, 255, 0, 30, 20, 10] });
  assert.deepEqual(readPng(await encodeBgrPng(Image, { maxEdge: 1 })), { width: 1, height: 1, rgb: [0, 0, 255] });
});

test('runtime frames validate the current session, dimensions, byte count and sequence', async () => {
  const video = { width: 2, height: 2, session: 'session', baseUrl: 'http://127.0.0.1:12345', token: 'private' };
  const read = (response, after) => readRuntimeFrame(video, { fetchFrame: async () => response, after });
  const raw = await read(httpFrame(video.session, 2), '1');
  assert.equal(raw.sourceTimestampNs, '2000');
  assert.deepEqual(raw.pixels, bgr);
  assert.equal(await read(new Response(null, { status: 204 })), null);
  await assert.rejects(read(new Response(null, { status: 409 })), { code: 'SESSION_CHANGED' });
  await assert.rejects(read(httpFrame('other-session', 1)), { code: 'FRAME_FORMAT' });
  await assert.rejects(read(httpFrame(video.session, 1), '1'), { code: 'FRAME_FORMAT' });
  await assert.rejects(read(httpFrame(video.session, 1, { 'content-length': '1000' })), { code: 'FRAME_FORMAT' });
});

test('windows share one connection and one frame identity across replay, switching and stop', async t => {
  const { devices, clients, losses, session } = fixture(t, { onFrame: frame => frame.pixels.fill(10) });
  const main = [], preview = [];
  session.attach(event => main.push(event));
  const listed = await devices.refresh({ api: 'mf' });
  assert.deepEqual(listed.cameras, ['Capture A', 'Capture B']);
  assert.deepEqual(listed.ports, ['COM4', 'COM8']);
  await Promise.all([devices.request('devices.connectVideo', videoParams), devices.request('devices.connectVideo', videoParams)]);
  const first = await until(() => main.find(({ event }) => event.type === 'frame')?.event.frame);
  assert.equal(clients.video.count, 1);
  assert.deepEqual(readPreview(first), { width: 2, height: 2, rgb: [0, 0, 255, 255, 0, 0, 0, 255, 0, 30, 20, 10] });
  assert.deepEqual(devices.frames.get(first).pixels, bgr);
  assert.equal(devices.getVideo().sourceId, first.sourceId);
  assert.equal(devices.getVideo().index, 0);
  const firstSnapshot = session.snapshot();
  assert.equal(firstSnapshot.events.find(event => event.type === 'frame').frame.sourceId, first.sourceId);
  assert.doesNotMatch(JSON.stringify(firstSnapshot), /private|sharedMemory/);
  session.attach(event => preview.push(event));
  const live = await until(() => preview.find(({ event }) => event.type === 'frame'));
  assert.deepEqual(live, main.find(({ sequence }) => sequence === live.sequence));
  await devices.request('devices.pinFrame', first);
  const still = await devices.request('devices.captureSnapshot', {});
  assert.equal(still.sourceId, first.sourceId);
  assert.deepEqual(readPreview(still), { width: 2, height: 2, rgb: [0, 0, 255, 255, 0, 0, 0, 255, 0, 30, 20, 10] });
  assert.deepEqual(devices.frames.get(still).pixels, bgr);
  await devices.request('devices.releaseSnapshot', {});
  await assert.rejects(devices.request('devices.connectVideo', { ...videoParams, device: 'Capture B' }), { code: 'BUSY' });
  await devices.request('devices.reconnectVideo', { ...videoParams, device: 'Capture B' });
  const switched = await until(() => preview.find(({ event }) => event.type === 'frame' && event.frame.sourceId !== first.sourceId)?.event.frame);
  assert.ok(switched.frameId > first.frameId);
  assert.equal(devices.getVideo().index, 1);
  assert.equal(clients.video.count, 2);
  assert.throws(() => devices.frames.get(first), { code: 'FRAME_EXPIRED' });
  assert.deepEqual(losses.map(([role]) => role), ['video']);
  await devices.request('devices.disconnectVideo');
  assert.throws(() => devices.frames.get(switched), { code: 'FRAME_EXPIRED' });
  assert.equal(devices.getVideo(), null);
  assert.equal(session.snapshot().events.find(event => event.type === 'frame'), undefined);
  assert.equal(main.at(-1).event.type, 'device.status');
  await devices.request('devices.reconnectVideo');
  assert.equal(clients.video.count, 3);
  assert.equal(devices.getVideo().deviceId, 'device-b');
});

test('video preference restores stable identity with explicit connection and persists a successful switch', async t => {
  const saved = { device: 'Capture A', id: 'device-a', api: 'dshow' };
  const updates = [];
  const { devices, clients } = fixture(t, { videoPreference: saved, onVideoPreference: value => updates.push(value) });
  assert.equal(devices.getState().video.status, 'disconnected');
  assert.deepEqual(devices.getState().videoPreference, saved);
  assert.deepEqual(clients.video.calls, []);
  const existing = clients.video.call.bind(clients.video);
  clients.video.call = (method, args) => method === 'video.list'
    ? [{ id: 'device-b', name: 'Capture A', index: 0 }, { id: 'device-a', name: 'Capture Renamed', index: 1 }]
    : existing(method, args);
  await devices.request('devices.reconnectVideo');
  assert.equal(devices.getVideo().deviceId, 'device-a');
  assert.equal(devices.getVideo().backend, 'dshow');
  assert.deepEqual(updates, [{ ...saved, device: 'Capture Renamed' }]);
  await devices.request('devices.reconnectVideo', { device: 'Capture A', api: 'dshow' });
  assert.equal(devices.getVideo().deviceId, 'device-b');
  assert.deepEqual(devices.getState().videoPreference, { ...saved, id: 'device-b' });
  await devices.request('devices.disconnectVideo');
  await assert.rejects(devices.request('devices.connectVideo', { device: 'Unknown', api: 'mf' }), { code: 'DEVICE_MISSING' });
  assert.deepEqual(devices.getState().videoPreference, { ...saved, id: 'device-b' });
  assert.equal(updates.length, 2);
});

test('OBS projects use exclusively WGC while OBS Virtual Camera remains a camera', async t => {
  const { devices, clients } = fixture(t);
  const enumerated = [];
  const existing = clients.video.call.bind(clients.video);
  const projector = { id: 'obs-title:Projector - Switch', name: 'Projector - Switch', index: 0 };
  clients.video.call = (method, args) => {
    if (method !== 'video.list') return existing(method, args);
    enumerated.push(args.backend);
    return args.backend === 'wgc' ? [projector] : [{ id: 'obs-vcam', name: 'OBS Virtual Camera', index: 0 }];
  };
  assert.deepEqual((await devices.refresh({ api: 'obs' })).cameras, [projector.name]);
  assert.deepEqual(enumerated, ['wgc']);
  await assert.rejects(devices.request('devices.connectVideo', { device: 'OBS Virtual Camera', api: 'obs' }), { code: 'DEVICE_MISSING' });
  await devices.request('devices.connectVideo', { device: projector.name, api: 'obs' });
  const projected = await until(() => devices.frames.latest());
  assert.equal(devices.getVideo().backend, 'wgc');
  assert.ok(devices.getVideo().sharedMemory);
  assert.equal(devices.getState().videoPreference.id, projector.id);
  assert.deepEqual((await devices.refresh({ api: 'auto' })).cameras, ['OBS Virtual Camera']);
  assert.deepEqual(enumerated.slice(-2), ['msmf', 'dshow']);
  await devices.request('devices.reconnectVideo', { device: 'OBS Virtual Camera', api: 'auto' });
  assert.equal(devices.getVideo().backend, 'msmf');
  assert.throws(() => devices.frames.get(projected), { code: 'FRAME_EXPIRED' });
});

test('video health detects a stale driver and allows default-target reconnect', async t => {
  let stale = false;
  const { devices, clients, losses } = fixture(t, {
    fetchFrame: async url => stale ? new Response(null, { status: 503 })
      : httpFrame(url.searchParams.get('session'), Number(url.searchParams.get('after')) + 1),
    frameHealthMs: 400,
  });
  await devices.request('devices.connectVideo', videoParams);
  const original = await until(() => devices.frames.latest());
  stale = true;
  await until(() => devices.getState().video.status === 'error');
  assert.match(losses[0][1], /新画面/);
  assert.throws(() => devices.frames.get(original), { code: 'FRAME_EXPIRED' });
  stale = false;
  await devices.request('devices.reconnectVideo');
  assert.equal(clients.video.count, 2);
  assert.notEqual((await until(() => devices.frames.latest())).sourceId, original.sourceId);
});

test('manual inputs are deduplicated, released and never replayed across reconnects', async t => {
  const { devices, clients, records, losses } = fixture(t);
  const { controller } = clients;
  await devices.request('devices.connectEasyCon', { port: 'com4' });
  await devices.request('devices.connectEasyCon', { port: 'COM4' });
  assert.equal(controller.count, 1);
  assert.equal(clients.video.count, 0);
  await Promise.all([
    devices.request('controller.key', { key: 'A', pressed: true }),
    devices.request('controller.key', { key: 'A', pressed: true }),
  ]);
  await devices.request('controller.release');
  assert.equal(controller.pressed.size, 0);
  assert.equal(controller.calls.filter(({ method }) => method === 'controller.key').length, 1);
  const { owner } = await controller.call('controller.acquire');
  await assert.rejects(devices.request('controller.key', { key: 'B', pressed: true }), { code: 'BUSY' });
  await devices.request('controller.release');
  const sequence = await controller.sequence({ owner, actions: [{ kind: 'wait', duration_ms: 0 }] });
  assert.equal(sequence.status, 'completed');
  await controller.call('controller.release', { owner });
  await devices.request('controller.key', { key: 'Y', pressed: true });
  await devices.request('devices.reconnectEasyCon', { port: 'COM8' });
  assert.deepEqual(records.map(({ key, pressed }) => [key, pressed]), [['A', true], ['A', false], ['Y', true], ['Y', false]]);
  assert.deepEqual(losses.map(([role]) => role), ['controller']);
  assert.equal(controller.count, 2);
  assert.equal(controller.pressed.size, 0);
  assert.equal(devices.getState().easycon.port, 'COM8');
  const tail = controller.calls.map(({ method }) => method).filter(method => ['controller.stop', 'controller.disconnect', 'controller.connect'].includes(method));
  assert.deepEqual(tail, ['controller.connect', 'controller.stop', 'controller.disconnect', 'controller.connect']);
});

test('same-port reconnect waits for old input cleanup before opening a new connection', async t => {
  let finishCleanup;
  const cleanup = new Promise(resolve => { finishCleanup = resolve; });
  t.after(finishCleanup);
  const { devices, clients } = fixture(t, { onDisconnect: () => cleanup });
  await devices.request('devices.connectEasyCon', { port: 'COM4' });
  await devices.request('controller.key', { key: 'A', pressed: true });
  const reconnect = devices.request('devices.reconnectEasyCon');
  const oldKey = assert.rejects(devices.request('controller.key', { key: 'Y', pressed: true }), { code: 'DEVICE_CHANGED' });
  try {
    await until(() => clients.controller.calls.some(({ method }) => method === 'controller.disconnect'));
    assert.equal(clients.controller.count, 1);
    assert.equal(clients.controller.pressed.size, 0);
  } finally {
    finishCleanup();
  }
  await Promise.all([reconnect, oldKey]);
  assert.equal(clients.controller.count, 2);
  assert.equal(clients.controller.pressed.size, 0);
  assert.equal(devices.getState().easycon.port, 'COM4');
});

test('device client exits invalidate frames and inputs', async t => {
  const { devices, clients, records, losses } = fixture(t);
  await devices.request('devices.connectVideo', videoParams);
  const frame = await until(() => devices.frames.latest());
  await devices.request('devices.connectEasyCon', { port: 'COM4' });
  await devices.request('controller.key', { key: 'A', pressed: true });
  clients.controller.terminate();
  clients.video.terminate();
  assert.equal(devices.getState().video.status, 'error');
  assert.equal(devices.getState().easycon.status, 'error');
  assert.deepEqual(records.map(({ pressed }) => pressed), [true, false]);
  assert.deepEqual(losses, [['controller', 'controller offline'], ['video', 'video offline']]);
  assert.throws(() => devices.frames.get(frame), { code: 'FRAME_EXPIRED' });
});

const executable = process.env.AUTO_POKE_RUNTIME || path.join(__dirname, '..', 'runtime', 'poke-runtime.exe');
const native = process.platform === 'win32' && existsSync(executable) && process.env.AUTO_BDSP_TEST_NATIVE_DEVICES === '1';
test('native OBS enumeration excludes synthetic cameras and validates projector identity', { skip: !native || process.env.AUTO_BDSP_TEST_NATIVE_WGC !== '1' }, async t => {
  const runtime = new RuntimeClient({ executable, role: 'video', testMode: true });
  t.after(() => runtime.close());
  const projectors = await runtime.call('video.list', { backend: 'wgc' });
  assert.ok(Array.isArray(projectors));
  assert.ok(projectors.every(row => row.backend === 'wgc' && /^obs-(title|window):/.test(row.id)));
  const cameras = await runtime.call('video.list', { backend: 'dshow' });
  assert.ok(cameras.some(row => row.id === 'synthetic'));
  let failure;
  runtime.on('event', event => { if (event.state?.status === 'failed') failure = event.state; });
  await runtime.call('video.start', { backend: 'wgc', deviceId: 'obs-title:fixture-missing' });
  assert.equal((await until(() => failure)).code, 'DEVICE_MISSING');
});

test('native synthetic video and mock controller work through device service', { skip: !native }, async t => {
  const clients = {};
  const devices = createDevices({ createClient: role => (clients[role] = new RuntimeClient({ executable, role, testMode: true })),
    emit: () => {}, videoOptions: { width: 320, height: 240 }, previewIntervalMs: 25 });
  t.after(() => devices.close());
  const listed = await devices.refresh({ api: 'mf' });
  assert.ok(listed.cameras.some(camera => camera.includes('模拟')));
  assert.ok(listed.ports.includes('mock'));
  await devices.request('devices.connectVideo', { device: 'synthetic', api: 'mf' });
  const frame = await until(() => devices.frames.latest());
  assert.equal(frame.pixels.length, 320 * 240 * 3);
  assert.ok(Number(frame.sequence) >= 1);
  await devices.request('devices.connectEasyCon', { port: 'mock' });
  const neutral = (await devices.controller.call('controller.debug')).report;
  await devices.request('controller.key', { key: 'A', pressed: true });
  assert.notDeepEqual((await devices.controller.call('controller.debug')).report, neutral);
  await devices.request('controller.release');
  assert.deepEqual((await devices.controller.call('controller.debug')).report, neutral);
  const { owner } = await devices.controller.call('controller.acquire');
  assert.equal((await devices.controller.sequence({ owner, actions: [
    { kind: 'button', key: 'A', down: true }, { kind: 'wait', duration_ms: 30 },
  ] })).status, 'completed');
  await devices.controller.call('controller.stop');
  assert.deepEqual((await devices.controller.call('controller.debug')).report, neutral);
  await devices.request('devices.reconnectVideo');
  const restored = await until(() => devices.frames.latest());
  assert.notEqual(restored.sourceId, frame.sourceId);
  assert.throws(() => devices.frames.get(frame), { code: 'FRAME_EXPIRED' });
  await devices.request('devices.disconnectVideo');
  assert.throws(() => devices.frames.get(restored), { code: 'FRAME_EXPIRED' });
  assert.ok(clients.video.child);
});


test('native stick output is neutralized before controller takeover', { skip: process.platform !== 'win32' ||
  !existsSync(process.env.AUTO_POKE_RUNTIME || executable) }, async t => {
  const binary = process.env.AUTO_POKE_RUNTIME || executable;
  const events = [], inputs = [];
  const devices = createDevices({ createClient: role => new RuntimeClient({ executable: binary, role, testMode: true }),
    emit: event => events.push(event), onManualInput: input => inputs.push(input) });
  t.after(() => devices.close());
  await devices.request('devices.connectEasyCon', { port: 'mock' });
  await devices.request('controller.key', { key: 'A', pressed: true });
  await devices.request('controller.stick', { side: 'LS', x: 48, y: 61 });
  const latest = () => events.findLast(event => event.type === 'controller.output');
  assert.deepEqual(latest().buttons, ['A']);
  assert.deepEqual(latest().sticks.LS, { x: 48, y: 61 });
  const { owner } = await devices.controller.call('controller.acquire');
  assert.deepEqual(latest().buttons, []);
  assert.deepEqual(latest().sticks.LS, { x: 128, y: 128 });
  assert.deepEqual(inputs.map(({ ts, ...input }) => input), [
    { key: 'A', pressed: true }, { side: 'LS', x: 48, y: 61 },
    { key: 'A', pressed: false }, { side: 'LS', x: 128, y: 128 },
  ]);
  await devices.controller.call('controller.release', { owner });
  await devices.request('controller.stick', { side: 'RS', x: 255, y: 128 });
  assert.deepEqual(latest().sticks.RS, { x: 255, y: 128 });
  await devices.request('controller.release');
  assert.deepEqual(latest().sticks.RS, { x: 128, y: 128 });
});

test('preview stream proxies native multipart MJPEG with private auth and closes upstream on cancel', async t => {
  let upstreamAuth = '';
  let upstreamSession = '';
  let upstreamClosed = false;
  let activeResponse = null;
  const server = http.createServer((req, res) => {
    const parsed = new URL(req.url, 'http://127.0.0.1');
    upstreamAuth = req.headers.authorization || '';
    upstreamSession = parsed.searchParams.get('session') || '';
    if (parsed.pathname !== '/preview' || upstreamAuth !== 'Bearer secret-token' || upstreamSession !== 'sess-1') {
      res.writeHead(401).end();
      return;
    }
    res.writeHead(200, { 'Content-Type': 'multipart/x-mixed-replace; boundary=pokeframe' });
    activeResponse = res;
    res.on('close', () => { upstreamClosed = true; });
    res.write('--pokeframe\r\nContent-Type: image/jpeg\r\nContent-Length: 4\r\n\r\nJPG1\r\n');
  });
  await new Promise(resolve => server.listen(0, '127.0.0.1', resolve));
  t.after(() => new Promise(resolve => { activeResponse?.destroy(); server.close(resolve); }));
  const { port } = server.address();
  let currentVideo = { session: 'sess-1', sourceId: 'sess-1', baseUrl: `http://127.0.0.1:${port}`, token: 'secret-token' };
  const stream = createPreviewStream({ getVideo: () => currentVideo });
  const previewUrl = stream.urlFor(currentVideo);
  assert.equal(previewUrl, 'bdsp-preview://live/sess-1');
  assert.doesNotMatch(previewUrl, /secret-token/);

  const wrongSession = await stream.handle(new Request('bdsp-preview://live/other'));
  assert.equal(wrongSession.status, 409);

  const response = await stream.handle(new Request(`${previewUrl}?v=1`));
  assert.equal(response.status, 200);
  assert.match(response.headers.get('content-type'), /^multipart\/x-mixed-replace/);
  assert.equal(upstreamAuth, 'Bearer secret-token');
  assert.equal(upstreamSession, 'sess-1');
  assert.equal(stream.activeCount(), 1);

  const reader = response.body.getReader();
  const firstChunk = await reader.read();
  assert.equal(firstChunk.done, false);
  assert.match(Buffer.from(firstChunk.value).toString('utf8'), /JPG1/);

  activeResponse.write('--pokeframe\r\nContent-Type: image/jpeg\r\nContent-Length: 4\r\n\r\nJPG2\r\n');
  const secondChunk = await reader.read();
  assert.equal(secondChunk.done, false);
  assert.match(Buffer.from(secondChunk.value).toString('utf8'), /JPG2/);

  await reader.cancel();
  await until(() => upstreamClosed && stream.activeCount() === 0);

  currentVideo = null;
  const disconnected = await stream.handle(new Request(previewUrl));
  assert.equal(disconnected.status, 404);
});

test('devices exposes previewUrl without leaking token and throttles still PNG emission while keeping raw frames flowing', async t => {
  let rawCount = 0;
  const { devices, events, session } = fixture(t, {
    previewUrlFor: info => `bdsp-preview://live/${encodeURIComponent(info.sourceId)}`,
    previewIntervalMs: 15,
    stillIntervalMs: 120,
    onFrame: () => { rawCount++; },
  });
  await devices.refresh({ api: 'mf' });
  await devices.request('devices.connectVideo', videoParams);
  const first = await until(() => events.find(e => e.type === 'frame')?.frame);
  assert.equal(devices.getState().video.previewUrl, `bdsp-preview://live/${first.sourceId}`);
  assert.doesNotMatch(JSON.stringify(session.snapshot()), /private|sharedMemory/);
  await delay(100);
  const frameEmits = events.filter(e => e.type === 'frame').length;
  assert.ok(rawCount >= 3, `expected raw frames to flow quickly, got ${rawCount}`);
  assert.ok(frameEmits < rawCount, `expected PNG emits (${frameEmits}) < raw frames (${rawCount})`);
});
