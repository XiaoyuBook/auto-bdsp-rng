const assert = require('node:assert/strict');
const { mkdir, mkdtemp, rm } = require('node:fs/promises');
const path = require('node:path');
const { test } = require('node:test');
const { setTimeout: wait } = require('node:timers/promises');
const { inflateSync } = require('node:zlib');
const { createFrameStore } = require('../frames.cjs');
const { createOcr } = require('../ocr-service.cjs');
const { createHuntConfig } = require('../src/hunt-config.cjs');
const { createHuntService } = require('../src/hunt-service.cjs');

const expectedRegions = {
  nature: [112, 203, 230, 64], characteristic: [103, 569, 432, 64], hp: [517, 197, 54, 42],
  attack: [735, 315, 85, 64], defense: [717, 478, 115, 54], sp_attack: [224, 306, 63, 67],
  sp_defense: [218, 487, 85, 42], speed: [475, 596, 85, 39],
};

async function fixture(t, options = {}) {
  const output = path.join(__dirname, '..', '.test-output');
  await mkdir(output, { recursive: true });
  const userData = await mkdtemp(path.join(output, 'ocr-regions-'));
  const frames = createFrameStore();
  const calls = [];
  const ocr = createOcr({ frames, userData, createClient: () => ({
    async call(method, params) { calls.push({ method, params }); return { text: '42' }; },
    terminate() {}, close() {},
  }), ...options });
  t.after(async () => {
    await ocr.close();
    await rm(userData, { recursive: true, force: true });
  });
  return { ocr, frames, calls };
}

function makeFrame(width, height, sourceId = 'camera-a') {
  return { sourceId, width, height, sourceWidth: width, sourceHeight: height, stride: width * 3,
    format: 'BGR24', pixels: Buffer.alloc(width * height * 3) };
}

function firstPixel(base64) {
  const png = Buffer.from(base64, 'base64');
  const size = png.readUInt32BE(33);
  assert.equal(png.toString('ascii', 37, 41), 'IDAT');
  return [...inflateSync(png.subarray(41, 41 + size)).subarray(1, 4)];
}

const config = {
  target: { species: 493, groups: [{ shiny: 'star' }] }, seedConfigId: 'config_cave.json',
  start: 'capture', loop: { kind: 'once' }, delay: { strategy: 'rolling', base: 75, nextEstimate: 79, window: 10 },
  range: 10000, maxWait: 300, shinyThresholdSec: 4, scripts: { advance: 'advance.txt', shiny: 'hit.txt', reverse: 'reverse.txt' },
};

function huntConfig(ocr, getVideo) {
  return createHuntConfig({
    ocr, getVideo,
    getDevices: () => ({ video: { device: 'mock' }, easycon: { status: 'connected', port: 'mock' } }),
    seedConfig: { get: id => ({ id, kind: 'normal', hasTemplate: true, templateUrl: 'data:image/png;base64,aGk=',
      templateSize: { w: 10, h: 14 }, roi: { x: 10, y: 20, w: 50, h: 60 }, threshold: 0.85,
      npc: 2, advanced: { timelineNpc: -1, pokemonNpc: 2 }, onePkNpc: true }) },
    scripts: { request: async (_method, { path: name }) => ({
      text: name === 'advance.txt' ? '_目标帧数 = 300\nWAIT _目标帧数\n' : 'WAIT 100\n',
    }) },
  });
}

test('fresh hunt preflight uses the eight calibrated ROIs and honors a custom ROI in recognition', async t => {
  const { ocr, frames, calls } = await fixture(t);
  const frame = makeFrame(1920, 1080);
  const resolver = huntConfig(ocr, () => ({ ...frame, sharedMemory: 'mock-video' }));
  const ready = await resolver.prepare(config);
  assert.deepEqual(ready.missing, []);
  for (const [field, rect] of Object.entries(expectedRegions)) assert.deepEqual(ready.ocrRegions[field], rect, field);
  const changed = { x: 120, y: 90, w: 7, h: 5 };
  frame.pixels.set([8, 16, 32], changed.y * frame.stride + changed.x * 3);
  frames.setSource(frame.sourceId);
  const { frameId } = frames.add(frame);
  await ocr.request('ocr.setRegion', { id: 'atk', frameId, rect: changed });
  const next = await resolver.prepare(config);
  assert.deepEqual(next.missing, []);
  assert.deepEqual(next.ocrRegions.attack, [120, 90, 7, 5]);
  assert.deepEqual(next.ocrRegions.defense, expectedRegions.defense);
  assert.deepEqual(await ocr.request('ocr.test', { id: 'atk', frameId }), { ok: true, text: '42' });
  assert.deepEqual(calls[0].params.regions, { attack: [0, 0, 7, 5] });
  assert.deepEqual(firstPixel(calls[0].params.imageBase64), [32, 16, 8]);
});

test('reverse ROIs clip in absolute pixels and a fully out-of-frame override stays invalid', async t => {
  const { ocr, frames } = await fixture(t);
  const large = makeFrame(1920, 1080);
  frames.setSource(large.sourceId);
  const { frameId } = frames.add(large);
  await ocr.request('ocr.setRegion', { id: 'hp', frameId, rect: { x: 1700, y: 400, w: 20, h: 20 } });
  const smaller = makeFrame(800, 360, 'camera-b');
  frames.setSource(smaller.sourceId);
  frames.add(smaller);
  const byId = Object.fromEntries((await ocr.request('ocr.regions')).map(item => [item.id, item]));
  assert.deepEqual(byId.atk.rect, { x: 735, y: 315, w: 65, h: 45 });
  assert.equal(byId.atk.isDefault, true);
  assert.equal(byId.characteristic.invalid, true);
  assert.equal(byId.hp.invalid, true);
  await assert.rejects(ocr.request('ocr.test', { id: 'hp' }), /框选/);
});

for (const [width, height, expected] of [
  [1920, 1080, { x: 6, y: 895, w: 1914, h: 175 }],
  [1280, 720, { x: 0, y: 360, w: 1280, h: 360 }],
  [1600, 900, { x: 6, y: 895, w: 1594, h: 5 }],
]) {
  test(`fresh ${width}×${height} hunt and OCR use the same shiny dialog crop`, async t => {
    const { ocr, frames, calls } = await fixture(t);
    const frame = makeFrame(width, height);
    frame.pixels.set([8, 16, 32], expected.y * frame.stride + expected.x * 3);
    frames.setSource(frame.sourceId);
    const { frameId } = frames.add(frame);

    const regions = await ocr.request('ocr.regions');
    const dialog = regions.find(item => item.id === 'shinyDialog');
    assert.deepEqual(dialog.rect, expected);
    assert.equal(dialog.isDefault, true);

    const resolver = huntConfig(ocr, () => ({ ...frame, sharedMemory: 'mock-video' }));
    const ready = await resolver.prepare(config);
    assert.deepEqual(ready.ocrRegions.shiny_dialog, [expected.x, expected.y, expected.w, expected.h]);

    await ocr.request('ocr.test', { id: 'shinyDialog', frameId });
    assert.deepEqual(firstPixel(calls[0].params.imageBase64), [32, 16, 8]);
    const png = Buffer.from(calls[0].params.imageBase64, 'base64');
    assert.deepEqual([png.readUInt32BE(16), png.readUInt32BE(20)], [expected.w, expected.h]);
  });
}

test('a saved shiny dialog override is used by preflight, manual OCR and the automatic OCR request', { timeout: 5000 }, async t => {
  const { ocr, frames, calls } = await fixture(t);
  const frame = makeFrame(1920, 1080);
  const rect = { x: 120, y: 90, w: 7, h: 5 };
  const getVideo = () => ({ ...frame, sharedMemory: 'mock-video' });
  const resolver = huntConfig(ocr, getVideo);
  frame.pixels.set([13, 23, 33], rect.y * frame.stride + rect.x * 3);
  frames.setSource(frame.sourceId);
  const { frameId } = frames.add(frame);
  await ocr.request('ocr.setRegion', { id: 'shinyDialog', frameId, rect });

  const dialog = (await ocr.request('ocr.regions')).find(item => item.id === 'shinyDialog');
  assert.deepEqual(dialog.rect, rect);
  assert.equal(dialog.isDefault, false);
  const preflight = (await resolver.preflight(config)).find(item => item.id === 'ocr.shinyDialog');
  assert.equal(preflight.status, 'ok');
  assert.equal(preflight.detail, '7 × 5');

  await ocr.request('ocr.test', { id: 'shinyDialog', frameId });
  const { imageBase64 } = calls[0].params;
  assert.deepEqual(firstPixel(imageBase64), [33, 23, 13]);
  const png = Buffer.from(imageBase64, 'base64');
  assert.deepEqual([png.readUInt32BE(16), png.readUInt32BE(20)], [rect.w, rect.h]);

  const stopped = Promise.withResolvers();
  const automaticCalls = [];
  const params = { operation: 'text', field: 'shiny_dialog',
    sharedImage: { version: 1, mapping: 'mock-image', width: frame.width, height: frame.height } };
  const service = createHuntService({
    configAdapter: resolver, getVideo, controller: {}, acquireRun: () => () => {},
    createClient: kind => ({
      async call(method, params) { automaticCalls.push({ kind, method, params }); return { text: '42' }; },
      close() {}, terminate() {},
    }),
    workerFactory: (_native, { request, signal }) => ({
      done: request('ocr', params, signal).then(() => ({ status: 'completed' })),
    }),
    emit: event => { if (event.type === 'run.stopped') stopped.resolve(event.report); },
  });
  t.after(() => service.close());
  await service.request('hunt.start', { config });
  assert.equal((await stopped.promise).code, 'completed');
  assert.equal(automaticCalls.length, 1);
  assert.equal(automaticCalls[0].kind, 'ocr');
  assert.equal(automaticCalls[0].method, 'ocr.inspect');
  const { regions, ...forwarded } = automaticCalls[0].params;
  assert.deepEqual(forwarded, params);
  assert.deepEqual(regions.shiny_dialog, [rect.x, rect.y, rect.w, rect.h]);
});

test('a 4K shiny ROI falls back to lower half at 1080p, partial ROI clips, and reset restores profile', async t => {
  const { ocr, frames } = await fixture(t);
  const frame = makeFrame(3840, 2160);
  frames.setSource(frame.sourceId);
  const { frameId } = frames.add(frame);
  const region = async (id, width, height) => (await ocr.request('ocr.regions', { width, height })).find(row => row.id === id);
  await ocr.request('ocr.setRegion', { id: 'shinyDialog', frameId, rect: { x: 2500, y: 1200, w: 220, h: 75 } });
  assert.deepEqual((await region('shinyDialog', 3840, 2160)).rect, { x: 2500, y: 1200, w: 220, h: 75 });
  const fallback = await region('shinyDialog', 1920, 1080);
  assert.deepEqual(fallback.rect, { x: 0, y: 540, w: 1920, h: 540 });
  assert.equal(fallback.isDefault, true);
  const partial = { x: 1850, y: 1010, w: 100, h: 85 };
  await ocr.request('ocr.setRegion', { id: 'shinyDialog', frameId, rect: partial });
  assert.deepEqual((await region('shinyDialog', 1920, 1080)).rect, { ...partial, w: 70, h: 70 });
  assert.equal((await region('shinyDialog', 1920, 1080)).isDefault, false);
  const starterDefault = (await region('starterBattle', 1280, 720)).rect;
  assert.deepEqual(starterDefault, { x: 1027, y: 413, w: 113, h: 64 });
  await ocr.request('ocr.setRegion', { id: 'starterBattle', frameId, rect: { x: 2800, y: 1500, w: 40, h: 40 } });
  assert.deepEqual((await region('starterBattle', 1280, 720)).rect, starterDefault);
  await ocr.request('ocr.resetRegion', { id: 'shinyDialog' });
  assert.deepEqual((await region('shinyDialog', 1920, 1080)).rect, { x: 6, y: 895, w: 1914, h: 175 });
  assert.deepEqual((await region('starterBattle', 3840, 2160)).rect, { x: 2800, y: 1500, w: 40, h: 40 });
});

test('test all uses one page per field group and requires a controller only for the page flip', async t => {
  const reads = [], order = [];
  let connected = false, frameStore;
  const { ocr, frames } = await fixture(t, {
    pageSettleMs: 0,
    isControllerReady: () => connected,
    tapButton: async (button, ms) => {
      order.push([button, ms]);
      const frame = makeFrame(900, 720);
      frame.pixels.fill(55);
      frameStore.add(frame);
    },
    createClient: () => ({ async call(_, params) {
      order.push(params.field);
      reads.push(firstPixel(params.imageBase64));
      return { text: params.field };
    }, terminate() {}, close() {} }),
  });
  frameStore = frames;
  const first = makeFrame(900, 720);
  first.pixels.fill(7);
  frames.setSource(first.sourceId);
  frames.add(first);
  await assert.rejects(ocr.request('ocr.testAll'), /连接伊机控/);
  assert.deepEqual(await ocr.request('ocr.test', { id: 'nature' }), { text: 'nature', ok: true });
  reads.length = order.length = 0;
  connected = true;
  assert.deepEqual(Object.keys((await ocr.request('ocr.testAll')).results), ['nature', 'characteristic', 'hp', 'atk', 'def', 'spa', 'spd', 'spe']);
  assert.deepEqual(order, ['nature', 'characteristic', ['RIGHT', 100], 'hp', 'attack', 'defense', 'sp_attack', 'sp_defense', 'speed']);
  assert.deepEqual(reads, [...Array.from({ length: 2 }, () => [7, 7, 7]), ...Array.from({ length: 6 }, () => [55, 55, 55])]);
});

test('closes a cancelled Display TID OCR and ignores the late result', async t => {
  const entered = Promise.withResolvers(), reply = Promise.withResolvers();
  let starts = 0, terminations = 0;
  const { ocr, frames } = await fixture(t, {
    createClient: () => {
      starts++;
      return { call() { entered.resolve(); return starts === 1 ? reply.promise : { text: '123456' }; },
        terminate() { terminations++; }, close() {} };
    },
  });
  const frame = makeFrame(640, 480);
  frames.setSource(frame.sourceId);
  const ref = frames.add(frame);
  await ocr.request('ocr.setRegion', { id: 'displayTid', ...ref, rect: { x: 20, y: 20, w: 50, h: 20 } });
  const pending = ocr.request('ocr.test', { id: 'displayTid' });
  const cancelled = assert.rejects(pending, { code: 'OCR_CANCELLED' });
  await entered.promise;
  await ocr.request('ocr.cancel');
  await cancelled;
  reply.resolve({ text: 'old value' });
  assert.equal(terminations, 1);
  assert.equal((await ocr.request('ocr.regions')).find(row => row.id === 'displayTid').lastResult, undefined);
  assert.deepEqual(await ocr.request('ocr.test', { id: 'displayTid' }), { text: '123456', ok: true });
});

test('standalone starter calibration advances to the battle ROI on a new frame without controller input', async t => {
  const calls = [], phase = Promise.withResolvers();
  const { ocr, frames } = await fixture(t, {
    createClient: () => ({ call(method, params) {
      assert.equal(method, 'ocr.inspect');
      calls.push(firstPixel(params.imageBase64));
      if (calls.length === 1) { phase.resolve(); return { text: '去 吧！' }; }
      return { text: '戰 鬥' };
    }, terminate() {}, close() {} }),
  });
  const frame = makeFrame(640, 480);
  frame.pixels.set([1, 2, 3], 240 * frame.stride);
  frames.setSource(frame.sourceId);
  frames.add(frame);
  const answer = ocr.request('ocr.calibrateShiny', { starter: true, timeoutMs: 500 });
  await phase.promise;
  await wait(20);
  const next = makeFrame(640, 480);
  next.pixels.set([5, 6, 7], 276 * next.stride + 513 * 3);
  frames.add(next);
  assert.ok((await answer).intervalMs > 0);
  assert.deepEqual(calls, [[3, 2, 1], [7, 6, 5]]);
});
