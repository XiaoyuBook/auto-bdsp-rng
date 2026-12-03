const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { setTimeout: delay } = require('node:timers/promises');
const { test } = require('node:test');
const { inflateSync } = require('node:zlib');
const { createFrameStore, encodeBgrPng } = require('../frames.cjs');
const { RuntimeClient, runtimeExecutable } = require('../runtime-client.cjs');
const { createSeedConfig } = require('../seed-config.cjs');

const CAVE = 'config_cave.json';
const STARTER = 'config_starter.json';
const exactRoi = { x: 4, y: 4, w: 3, h: 3 };
const searchRoi = { x: 2, y: 2, w: 7, h: 7 };
const pattern = [31, 215, 80, 111, 5, 156, 243, 93, 22];

function rawFrame(sourceId, pixels = []) {
  const width = 14, height = 12, stride = width * 3 + 4;
  const buffer = Buffer.alloc(stride * height, 143);
  for (let y = 0; y < exactRoi.h; y++) {
    for (let x = 0; x < exactRoi.w; x++) {
      const value = pixels[y * exactRoi.w + x];
      if (value === undefined) continue;
      const channels = Array.isArray(value) ? value : [value, value, value];
      buffer.set(channels, (exactRoi.y + y) * stride + (exactRoi.x + x) * 3);
    }
  }
  return { sourceId, sourceWidth: width, sourceHeight: height, stride, format: 'BGR24', pixels: buffer };
}

async function fixture(t, options = {}) {
  const output = path.resolve(__dirname, '../.test-output');
  fs.mkdirSync(output, { recursive: true });
  const root = fs.mkdtempSync(path.join(output, 'seed-config-'));
  const userData = path.join(root, 'user');
  const existingRoot = path.join(root, 'project-xs');
  fs.mkdirSync(path.join(existingRoot, 'configs'), { recursive: true });
  fs.mkdirSync(path.join(existingRoot, 'images'));
  const eye = await encodeBgrPng({ width: 3, height: 3, pixels: Buffer.from(pattern.flatMap(value => [value, value, value])) });
  fs.writeFileSync(path.join(existingRoot, 'images', 'eye.png'), eye);
  const raw = {
    MonitorWindow: true, WindowPrefix: '测试窗口', image: './images/eye.png', view: [2, 2, 7, 7], thresh: 0.75,
    white_delay: 1.5, advance_delay: 13, advance_delay_2: 18, timeline_npc: -1, pokemon_npc: 2, npc: 1, reident_1_pk_npc: true,
  };
  const write = (name, patch = {}) => fs.writeFileSync(path.join(existingRoot, 'configs', name), JSON.stringify({ ...raw, ...patch }));
  write(CAVE);
  write(STARTER);
  write('config_munchlax.json');
  write('config_starter_room.json');
  write('config_phone.json', { view: [1, 2, 6, 7], crop: [3, 4, 10, 12] });
  write('config_missing.json', { image: './images/no-file.png' });
  const outside = path.join(root, 'outside.png');
  fs.writeFileSync(outside, eye);
  write('config_outside.json', { image: outside });
  const frames = createFrameStore(options.frameOptions);
  frames.setSource('video-a');
  const events = [];
  const params = { frames, userData, existingRoot, emit: event => events.push(event), ...options };
  const service = createSeedConfig(params);
  t.after(async () => { await service.close(); fs.rmSync(root, { recursive: true, force: true }); });
  const add = (sourceId, pixels, notify = false) => {
    const { frameId } = frames.add(rawFrame(sourceId, pixels));
    const ref = { frameId, sourceId };
    if (notify) service.onFrame(frames.get(ref));
    return ref;
  };
  return { service, frames, events, add, userData, existingRoot, params, eye, raw };
}

async function eventually(fn) {
  for (let i = 0; i < 250; i++) {
    const result = fn();
    if (result) return result;
    await delay(15);
  }
  assert.fail('Timed out waiting for overlay');
}

function rgbPixels(dataUrl) {
  const bytes = Buffer.from(dataUrl.split(',')[1], 'base64');
  const width = bytes.readUInt32BE(16), height = bytes.readUInt32BE(20), compressed = [];
  for (let offset = 8; offset < bytes.length;) {
    const size = bytes.readUInt32BE(offset);
    if (bytes.toString('ascii', offset + 4, offset + 8) === 'IDAT') compressed.push(bytes.subarray(offset + 8, offset + 8 + size));
    offset += size + 12;
  }
  const filtered = inflateSync(Buffer.concat(compressed)), pixels = [];
  assert.equal(filtered.length, height * (width * 3 + 1));
  for (let y = 0; y < height; y++) {
    const offset = y * (width * 3 + 1);
    assert.equal(filtered[offset], 1);
    let previous = [0, 0, 0];
    for (let x = 0; x < width; x++) {
      previous = previous.map((value, channel) => (value + filtered[offset + 1 + x * 3 + channel]) & 255);
      pixels.push(previous);
    }
  }
  return pixels;
}

test('loads Project_Xs files and resolves crop origins, TID defaults, template sizes and snapshots', async t => {
  const { service, existingRoot } = await fixture(t);
  const configs = await service.request('config.listSeed');
  const cave = service.get(CAVE);
  assert.equal(configs.length, 7);
  assert.equal(cave.templatePath, path.join(existingRoot, 'images', 'eye.png'));
  assert.equal(configs.find(value => value.id === CAVE).templatePath, undefined);
  assert.deepEqual(cave.templateSize, { w: 3, h: 3 });
  assert.deepEqual(cave.advanced, { timeDelay: 1.5, advanceDelay: 13, advanceDelay2: 18, timelineNpc: -1, pokemonNpc: 2 });
  assert.equal(cave.onePkNpc, true);
  assert.equal(service.get('config_munchlax.json').kind, 'tid');
  assert.equal(service.get('config_starter_room.json').kind, 'transition');
  assert.deepEqual(service.get('config_phone.json').roi, { x: 4, y: 6, w: 6, h: 7 });
  assert.equal(service.get('config_missing.json').hasTemplate, false);
  assert.equal(service.get('config_outside.json').hasTemplate, false);
  cave.roi.x = 42;
  assert.deepEqual(service.get(CAVE).roi, searchRoi);
});

test('uses exact frozen source pixels after new frames, and reports expiration and source changes', async t => {
  let now = 100;
  const { service, frames, add } = await fixture(t, { frameOptions: { now: () => now, maxAgeMs: 3000 } });
  const colors = pattern.map(value => [value, value >> 1, 255 - value]);
  const pinned = add('video-a', colors);
  frames.pin(pinned);
  add('video-a', pattern.map(value => 255 - value));
  const draft = await service.request('config.captureTemplate', { configId: CAVE, ...pinned, rect: exactRoi });
  assert.deepEqual(draft.rect, exactRoi);
  assert.deepEqual({ frameId: draft.frameId, sourceId: draft.sourceId }, pinned);
  assert.deepEqual(rgbPixels(draft.url), colors.map(channels => [...channels].reverse()));
  await assert.rejects(service.request('config.captureTemplate', { configId: CAVE, ...pinned, rect: { ...exactRoi, h: 20 } }), { code: 'CONFIG_ROI' });
  await assert.rejects(service.request('config.captureTemplate', { configId: CAVE, ...pinned, sourceId: 'other', rect: exactRoi }), { code: 'FRAME_EXPIRED' });
  now += 3001;
  await assert.rejects(service.request('config.captureTemplate', { configId: CAVE, ...pinned, rect: exactRoi }), { code: 'FRAME_EXPIRED' });
  const previous = add('video-a', colors);
  frames.setSource('video-b');
  add('video-b', colors);
  await assert.rejects(service.request('config.captureTemplate', { configId: CAVE, ...previous, rect: exactRoi }), { code: 'FRAME_EXPIRED' });
});

test('cancels a pending template encoding and rejects a source switched during encoding', async t => {
  const pending = [];
  const { service, frames, add } = await fixture(t, {
    encodeBgrPng: crop => new Promise(resolve => pending.push(async () => resolve(await encodeBgrPng(crop)))),
  });
  let frame = add('video-a', pattern);
  const cancelled = service.request('config.captureTemplate', { configId: CAVE, ...frame, rect: exactRoi });
  await service.request('config.previewRoi', { clear: true });
  await pending.shift()();
  await assert.rejects(cancelled, { code: 'TEMPLATE_DRAFT' });
  const switched = service.request('config.captureTemplate', { configId: CAVE, ...frame, rect: exactRoi });
  frames.setSource('video-b');
  frame = add('video-b', pattern);
  await pending.shift()();
  await assert.rejects(switched, { code: 'FRAME_EXPIRED' });
  const current = service.request('config.captureTemplate', { configId: CAVE, ...frame, rect: exactRoi });
  await pending.shift()();
  assert.equal((await current).sourceId, 'video-b');
});

test('preserves the legacy camera crop when the edited ROI remains inside it', async t => {
  const { service, userData, params } = await fixture(t);
  const id = 'config_phone.json';
  const config = service.get(id);
  const roi = { x: 5, y: 7, w: 6, h: 7 };
  await service.request('config.saveSeed', { mode: 'update', config: { ...config, roi } });
  const file = path.join(userData, 'seed-config', 'configs', id);
  const actual = JSON.parse(fs.readFileSync(file, 'utf8'));
  assert.deepEqual(actual.crop, [3, 4, 10, 12]);
  assert.deepEqual(actual.view, [2, 3, 6, 7]);
  const next = createSeedConfig(params);
  try { assert.deepEqual(next.get(id).roi, roi); }
  finally { await next.close(); }
});

test('isolates draft and preview, persists only requested edits, and prefers draft over copied template', async t => {
  const { service, add, existingRoot, userData, params, events, raw } = await fixture(t);
  const frame = add('video-a', pattern.toReversed().map(value => [value, value >> 1, 255 - value]));
  const base = service.get(CAVE);
  const initial = await service.request('config.captureTemplate', { configId: CAVE, ...frame, rect: exactRoi });
  await service.request('config.previewRoi', { configId: CAVE, roi: exactRoi, threshold: 0.83, templateDraftId: initial.draftId });
  const preview = await eventually(() => events.find(event => event.overlay?.matchPreview)?.overlay);
  assert.deepEqual(preview.matchRoi, exactRoi);
  assert.equal(preview.threshold, 0.83);
  const activeDraft = service.get(CAVE, { useDraft: true });
  assert.deepEqual(activeDraft.roi, preview.matchRoi);
  assert.equal(activeDraft.threshold, preview.threshold);
  assert.equal(activeDraft.templateUrl, initial.url);
  assert.deepEqual(service.get(CAVE), base);
  await service.request('config.previewRoi', { clear: true });
  assert.throws(() => service.get(CAVE, { useDraft: true }), { code: 'CONFIG_DRAFT' });
  assert.deepEqual(service.get(CAVE), base);
  await assert.rejects(service.request('config.saveSeed', { mode: 'update', config: base, templateDraftId: initial.draftId }), { code: 'TEMPLATE_DRAFT' });
  assert.deepEqual(fs.readdirSync(path.join(userData, 'seed-config', 'configs')), []);
  const draft = await service.request('config.captureTemplate', { configId: CAVE, ...frame, rect: exactRoi });
  const id = '测试副本.json';
  const created = await service.request('config.saveSeed', { mode: 'create', config: { ...base, id, threshold: 0.8, onePkNpc: false }, copyTemplateFrom: CAVE, templateDraftId: draft.draftId });
  assert.equal(created.templateUrl, draft.url);
  assert.equal(created.threshold, 0.8);
  assert.equal(created.onePkNpc, false);
  const duplicate = await service.request('config.saveSeed', { mode: 'create', config: { ...base, id: 'copy.json' }, copyTemplateFrom: CAVE });
  assert.equal(duplicate.templateUrl, base.templateUrl);
  const updated = await service.request('config.saveSeed', { mode: 'update', config: { ...created, threshold: 0.85 } });
  assert.equal(updated.templateUrl, draft.url);
  assert.deepEqual(JSON.parse(fs.readFileSync(path.join(existingRoot, 'configs', CAVE), 'utf8')), raw);
  const loaded = createSeedConfig(params);
  try {
    assert.equal(loaded.get(id).templateUrl, draft.url);
    assert.equal(loaded.get(id).threshold, 0.85);
    assert.equal(loaded.get('copy.json').templateUrl, base.templateUrl);
    assert.deepEqual(loaded.get(CAVE), base);
  } finally { await loaded.close(); }
  await assert.rejects(service.request('config.saveSeed', { mode: 'create', config: { ...base, id: 'COPY.JSON' } }), { code: 'CONFIG_EXISTS' });
  await assert.rejects(service.request('config.saveSeed', { mode: 'create', config: { ...base, id: '../escape.json' } }), { code: 'CONFIG_NAME' });
});

test('always shows fixed starter settings and persists only ROI and threshold', async t => {
  const { service, add, userData, params } = await fixture(t);
  const saved = service.get(STARTER);
  assert.deepEqual(saved.locked, ['template', 'npc', 'advanced', 'onePkNpc']);
  assert.match(saved.lockedReason, /御三家/);
  assert.deepEqual(saved.advanced, { timeDelay: 0, advanceDelay: 41, advanceDelay2: 48, timelineNpc: -1, pokemonNpc: 2 });
  assert.equal(saved.onePkNpc, false);
  const frame = add('video-a', pattern);
  await assert.rejects(service.request('config.captureTemplate', { configId: STARTER, ...frame, rect: exactRoi }), { code: 'CONFIG_LOCKED' });
  const updated = await service.request('config.saveSeed', { mode: 'update', config: { ...saved, kind: 'normal', roi: exactRoi, threshold: 0.8, npc: 99, onePkNpc: true, advanced: { timeDelay: 99 } }, templateDraftId: 'ignored' });
  assert.deepEqual(updated.roi, exactRoi);
  assert.equal(updated.threshold, 0.8);
  assert.equal(updated.npc, 1);
  assert.equal(updated.onePkNpc, false);
  assert.deepEqual(updated.advanced, saved.advanced);
  assert.equal(updated.templateUrl, saved.templateUrl);
  const file = path.join(userData, 'seed-config', 'configs', STARTER);
  const patch = JSON.parse(fs.readFileSync(file, 'utf8'));
  assert.deepEqual(patch, { view: [4, 4, 3, 3], thresh: 0.8 });
  fs.writeFileSync(file, JSON.stringify({ ...patch, npc: 999, white_delay: 77, image: '' }));
  const next = createSeedConfig(params);
  try {
    assert.equal(next.get(STARTER).npc, 1);
    assert.equal(next.get(STARTER).templateUrl, saved.templateUrl);
    assert.equal(next.get(STARTER).threshold, 0.8);
  } finally { await next.close(); }
});

test('native OpenCV overlay reports score, source pixel location, absence reasons, and valid zero', async t => {
  const executable = runtimeExecutable({ packaged: false });
  if (!fs.existsSync(executable)) return t.skip('poke-runtime.exe is not prepared');
  const { service, add, events } = await fixture(t, { createClient: role => new RuntimeClient({ role, executable }) });
  add('video-a', pattern, true);
  const score = await eventually(() => events.find(event => event.overlay?.matchScore > 0.999)?.overlay);
  assert.deepEqual(score.matchAt, exactRoi);
  assert.equal(score.matchPreview, false);
  assert.equal(score.threshold, 0.75);
  await service.request('config.previewRoi', { configId: CAVE, roi: exactRoi, threshold: 0.8 });
  add('video-a', pattern.map(value => 255 - value), true);
  const zero = await eventually(() => events.find(event => event.overlay?.matchPreview && event.overlay?.matchScore === 0)?.overlay);
  assert.deepEqual(zero.matchAt, exactRoi);
  await service.request('config.previewRoi', { configId: CAVE, roi: { ...exactRoi, w: 2 }, threshold: 0.9 });
  const small = await eventually(() => events.find(event => event.overlay?.matchReason?.includes('ROI 比眼睛模板小'))?.overlay);
  assert.equal(small.matchScore, undefined);
  assert.equal(small.matchAt, undefined);
  await service.request('config.previewRoi', { configId: 'config_missing.json', roi: exactRoi, threshold: 0.9 });
  const missing = await eventually(() => events.find(event => event.overlay?.matchReason?.includes('模板未就绪'))?.overlay);
  assert.equal(missing.matchScore, undefined);
});

test('ignores in-flight overlay results across video sources and preview cancellation', async t => {
  const calls = [];
  const { service, frames, add, events } = await fixture(t, {
    createClient: () => ({ call: () => new Promise(resolve => calls.push(resolve)), close: () => {} }),
  });
  await service.request('config.previewRoi', { configId: CAVE, roi: exactRoi, threshold: 0.8 });
  add('video-a', pattern, true);
  await eventually(() => calls.length === 1);
  await service.request('config.previewRoi', { clear: true });
  frames.setSource('video-b');
  service.onFrame(null);
  const afterSwitch = events.length;
  add('video-b', pattern, true);
  calls[0]({ score: 88, x: 0, y: 0, width: 3, height: 3 });
  await eventually(() => calls.length === 2);
  calls[1]({ score: 100, x: 2, y: 2, width: 3, height: 3 });
  const next = await eventually(() => events.slice(afterSwitch).find(event => event.overlay?.matchScore === 1)?.overlay);
  assert.equal(next.matchPreview, false);
  assert.deepEqual(next.matchAt, exactRoi);
  assert.ok(events.slice(afterSwitch).every(event => event.overlay.matchScore === undefined || event.overlay.matchScore === 1));
});
