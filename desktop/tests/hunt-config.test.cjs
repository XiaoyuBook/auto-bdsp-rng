const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { test } = require('node:test');
const { createHuntConfig, projectBlink, STARTER_DELAY_LIMIT } = require('../src/hunt-config.cjs');
const { createSeedConfig } = require('../seed-config.cjs');
const { createScripts } = require('../scripts-service.cjs');
const { startWorker } = require('../src/automation-worker.cjs');
const { runtimeExecutable } = require('../runtime-client.cjs');

const ocrIds = ['shinyDialog', 'starterBattle', 'nature', 'characteristic', 'hp', 'atk', 'def', 'spa', 'spd', 'spe'];
const video = { sourceId: 'video-1', session: 'video-1', width: 1920, height: 1080, sharedMemory: 'test-only', token: 'not-for-worker' };
const seed = {
  id: 'config_cave.json', kind: 'normal', hasTemplate: true, templateUrl: 'data:image/png;base64,aGk=',
  templateSize: { w: 10, h: 14 }, roi: { x: 300, y: 200, w: 50, h: 60 }, threshold: 0.85, npc: 2,
  advanced: { timeDelay: 1, advanceDelay: 2, advanceDelay2: 3, timelineNpc: -1, pokemonNpc: 2 }, onePkNpc: true,
};
const scripts = {
  'seed.txt': 'A 100\n', 'advance.txt': '_目标帧数 = 300\nWAIT _目标帧数\n',
  'hit.txt': '_闪帧 = 45 # Example\nWAIT 100\n', 'reverse.txt': 'A 100\n',
  'transition.txt': 'B 100\n', 'escape.txt': 'A 100\n', 'record.txt': 'CAPTURE 2000\n',
};
const starterRoot = path.resolve(__dirname, '../../src/auto_bdsp_rng/automation/auto_rng/starter_assets');

function initial(patch = {}) {
  return {
    target: { species: 493, groups: [{ shiny: 'star', natures: ['固执'] }, { shiny: 'square' }] },
    seedConfigId: seed.id, transitionConfigId: 'config_starter_room.json', range: 100_000, maxWait: 300,
    start: 'capture', loop: { kind: 'once' }, delay: { strategy: 'rolling', base: 75, nextEstimate: 79, window: 10 },
    scripts: { advance: 'advance.txt', shiny: 'hit.txt' }, starterAuto: false, shinyThresholdSec: 3.2, escapeContinue: false,
    correction: { maxAdv: 900_000, attempts: 3, onFail: 'reseed', reseedAttempts: 4 }, transitionReserve: 500_000, ...patch,
  };
}

function fixture(overrides = {}) {
  const read = [], validated = [], checkedSeeds = [];
  const resolver = createHuntConfig({
    seedConfig: { get(id) { checkedSeeds.push(id); return { ...seed, id, ...(id === 'config_starter.json' && { threshold: 0.82, npc: 123, advanced: {}, onePkNpc: true }) }; } },
    getVideo: () => video,
    getDevices: () => ({ video: { device: 'synthetic' }, easycon: { status: 'connected', port: 'mock' } }),
    scripts: {
      async request(method, { path }) { assert.equal(method, 'scripts.read'); read.push(path); return { text: scripts[path] }; },
      async validateTaskScript(relative, { text }) { validated.push({ relative, text }); },
    },
    ocr: { async request() { return ocrIds.map(id => ({ id, label: id, rect: { x: 10, y: 20, w: 30, h: 40 } })); } },
    starterRoot,
    ...overrides,
  });
  return { resolver, read, validated, checkedSeeds };
}

const requiredFailures = items => items.filter(item => item.required && item.status === 'missing').map(item => item.id);

test('converts normal selector and freezes round-facing fields', async () => {
  const { resolver, validated } = fixture();
  const config = initial({
    target: { species: 493, groups: [
      { shiny: 'star', natures: ['固执'], ability: 2, gender: 'female', characteristics: ['喜欢跑步'],
        statMin: [101, null, null, null, null, null], height: [40, 88] },
      { shiny: 'square', ivMin: [31, 0, 0, 0, 0, 0] },
    ] },
  });
  const prepared = await resolver.prepare(config);
  const { nativeConfig, profile, frozen, delayConfig, ocrRegions } = prepared;
  assert.equal(nativeConfig.kind, 'static');
  assert.equal(nativeConfig.parameters.target, 'Arceus');
  assert.equal(nativeConfig.species, 493);
  assert.deepEqual(nativeConfig.video, { sharedMemory: 'test-only' });
  assert.equal(nativeConfig.parameters.loop_mode, 'single');
  assert.equal(nativeConfig.parameters.reidentify_failure_policy, 'recapture_seed');
  assert.equal(nativeConfig.parameters.reidentify_seed_max_attempts, 4);
  assert.equal(nativeConfig.parameters.auto_reverse, false);
  assert.deepEqual(nativeConfig.parameters.filters.map(item => item.shiny), [1, 2]);
  const group = nativeConfig.parameters.filters[0];
  assert.equal(group.natures.filter(Boolean).length, 1);
  assert.equal(group.natures[3], true);
  assert.equal(group.gender, 1);
  assert.equal(group.ability, 2);
  assert.deepEqual(group.characteristics, ['喜欢跑步']);
  assert.equal(group.statMin[0], 101);
  assert.equal(group.heightMax, 88);
  assert.deepEqual(delayConfig, { strategy: 'mean', baseline_delay: 75, window_size: 10, multi_candidate_policy: 'ignore', ewma_alpha: 0.5, dense_interval_width: 2 });
  assert.deepEqual(ocrRegions, { shiny_dialog: [10, 20, 30, 40] });
  assert.deepEqual(profile, { version: 'BD', tid: 12345, sid: 54321 });
  assert.deepEqual(frozen, { delay: 75, strategy: 'rolling', species: 493, target: config.target, scriptWaitFrames: 45, shinyThresholdSec: 3.2 });
  assert.equal(nativeConfig.blink.noisy, true);
  assert.equal(nativeConfig.blink.threshold, 0.85);
  assert.deepEqual(nativeConfig.blink.roi, { x: 300, y: 200, width: 50, height: 60 });
  assert.deepEqual(validated.map(script => script.relative), ['advance.txt', 'hit.txt']);
  config.target.groups[0].natures.push('胆小');
  assert.deepEqual(frozen.target.groups[0].natures, ['固执']);
});

test('requires seed, escape and transition only for relevant starts and options', async () => {
  const { resolver, checkedSeeds } = fixture();
  const config = initial({ start: 'correction', loop: { kind: 'count', count: 3 }, escapeContinue: true,
    existingSeed: { seed0: '0123456789abcdef', seed1: 'fedcba9876543210', adv: 12345 },
    scripts: { advance: 'advance.txt', shiny: 'hit.txt', reverse: 'reverse.txt', transition: 'transition.txt', record: 'record.txt' },
  });
  assert.deepEqual(requiredFailures(await resolver.preflight(config)), ['seed', 'escape']);
  config.scripts.seed = 'seed.txt';
  config.scripts.escape = 'escape.txt';
  const prepared = await resolver.prepare(config);
  assert.deepEqual(checkedSeeds.slice(-2), [seed.id, 'config_starter_room.json']);
  const { parameters, blink, exitBlink, scripts: workerScripts } = prepared.nativeConfig;
  assert.equal(parameters.start, 'reidentify');
  assert.equal(parameters.initial_advances, 12345);
  assert.equal(parameters.loop_count, 3);
  assert.equal(parameters.reseeding_threshold, 500_000);
  assert.equal(parameters.auto_reverse, true);
  assert.equal(parameters.escape_continue, true);
  assert.equal(parameters.record_shiny, true);
  assert.deepEqual(blink.seed, ['01234567', '89ABCDEF', 'FEDCBA98', '76543210']);
  assert.equal(exitBlink.noisy, true);
  assert.equal(workerScripts.exit.path, 'transition.txt');
  assert.equal(workerScripts.record, undefined);
  assert.equal(prepared.scripts.record.path, 'record.txt');
  assert.deepEqual(prepared.ocrRegions.sp_defense, [10, 20, 30, 40]);
  assert.equal(prepared.ocrRegions.starter_battle, undefined);
});

test('reports invalid source, controls, target filters, scripts, and OCR using matching fix actions', async () => {
  const { resolver } = fixture({
    getVideo: () => ({ ...video, width: 4 }),
    getDevices: () => ({ easycon: { status: 'disconnected' } }),
    ocr: { request: async () => [] },
  });
  const config = initial({ start: 'correction', existingSeed: { seed0: '0', seed1: '0000', adv: 0 },
    target: { species: 493, groups: [{ height: [2, 1] }] }, scripts: { advance: '../outside.txt', shiny: 'hit.txt' },
  });
  const items = await resolver.preflight(config);
  assert.deepEqual(requiredFailures(items), ['target', 'easycon', 'existingSeed', 'seedConfig', 'advance', 'ocr.shinyDialog']);
  assert.deepEqual(items.find(item => item.id === 'seedConfig').fix, { kind: 'editSeedConfig', configId: seed.id });
  assert.deepEqual(items.find(item => item.id === 'advance').fix, { kind: 'pickScript', slot: 'advance' });
  assert.deepEqual(items.find(item => item.id === 'ocr.shinyDialog').fix, { kind: 'openOcr', region: 'shinyDialog' });
  await assert.rejects(resolver.prepare(config), { code: 'HUNT_PREFLIGHT' });
});

test('binds trusted starter scripts, locks dialogue timing and retains calibrated ROI/threshold', async () => {
  const { resolver, read, validated, checkedSeeds } = fixture();
  const config = initial({ starterAuto: true, target: { species: 390, groups: [{ shiny: 'either' }] },
    scripts: { seed: '../injected.txt', advance: '../injected.txt', escape: '../injected.txt' }, escapeContinue: true,
  });
  const { nativeConfig, frozen, ocrRegions } = await resolver.prepare(config);
  assert.deepEqual(read, []);
  assert.deepEqual(checkedSeeds, ['config_starter.json']);
  assert.deepEqual(Object.keys(nativeConfig.scripts), ['seed', 'reverse']);
  assert.deepEqual(validated.map(script => script.relative), ['__builtin__/bdsp-starter/seed.ecs', '__builtin__/bdsp-starter/reverse.ecs']);
  assert.equal(nativeConfig.parameters.auto_reverse, true);
  assert.equal(nativeConfig.parameters.escape_continue, false);
  assert.equal(nativeConfig.blink.threshold, 0.82);
  assert.equal(nativeConfig.blink.npc, 1);
  assert.equal(nativeConfig.blink.noisy, false);
  assert.equal(nativeConfig.blink.menuClose, true);
  assert.equal(nativeConfig.blink.advanceDelay, 41);
  assert.equal(nativeConfig.blink.advanceDelay2, 48);
  assert.equal(nativeConfig.blink.timelineNpc, -1);
  assert.equal(nativeConfig.blink.pokemonNpc, 2);
  assert.equal(frozen.scriptWaitFrames, 0);
  assert.deepEqual(ocrRegions.starter_battle, [10, 20, 30, 40]);
  config.delay.base = STARTER_DELAY_LIMIT;
  assert.ok(requiredFailures(await resolver.preflight(config)).includes('delay'));
  config.start = 'correction';
  assert.ok(requiredFailures(await resolver.preflight(config)).includes('parameters'));
  config.target.species = 493;
  assert.ok(requiredFailures(await resolver.preflight(config)).includes('target'));
});

test('validates scripts before launch and rejects a switched source during validation', async () => {
  let source = video;
  const { resolver } = fixture({
    getVideo: () => source,
    scripts: {
      async request(method, { path }) { return { text: scripts[path] }; },
      async validateTaskScript(name) { if (name === 'hit.txt') source = { ...source, sourceId: 'new-session' }; },
    },
  });
  assert.deepEqual(requiredFailures(await resolver.preflight(initial())), []);
  await assert.rejects(resolver.prepare(initial()), /视频来源已变化/);
  const errorCase = fixture({ scripts: {
    async request(method, { path }) { return { text: scripts[path] }; },
    async validateTaskScript(name) { if (name === 'hit.txt') throw new Error('第 3 行语法错误'); },
  } });
  await assert.rejects(errorCase.resolver.prepare(initial()), /撞闪脚本：第 3 行语法错误/);
});

test('uses legacy BD/SP defaults and optional test-profile injection', async () => {
  const spTarget = initial({ target: { species: 484, groups: [{}] } });
  assert.deepEqual((await fixture().resolver.prepare(spTarget)).profile, { version: 'SP', tid: 12345, sid: 54321 });
  const override = fixture({ getProfile: () => ({ version: 'SP', tid: 1, sid: 2 }) });
  assert.deepEqual((await override.resolver.prepare(spTarget)).profile, { version: 'SP', tid: 1, sid: 2 });
  const mismatch = fixture({ getProfile: () => ({ version: 'BD', tid: 1, sid: 2 }) });
  assert.ok(requiredFailures(await mismatch.resolver.preflight(spTarget)).includes('target'));
  assert.ok(!(await fixture().resolver.preflight(spTarget)).some(item => item.id === 'profile'));
});

test('requires the battle-button OCR region for scripted starter encounters', async () => {
  const { resolver } = fixture({
    ocr: { request: async () => [{ id: 'shinyDialog', rect: { x: 0, y: 1, w: 10, h: 10 } }] },
  });
  const config = initial({ target: { species: 387, groups: [{}] } });
  assert.deepEqual(requiredFailures(await resolver.preflight(config)), ['ocr.starterBattle']);
});

test('shares blink conversion with native TID capture and enforces the TID threshold', () => {
  const options = { start: 'munchlax' };
  const blink = projectBlink(seed, video, options);
  assert.equal(blink.mode, 'munchlax');
  assert.deepEqual(blink.roi, { x: 300, y: 200, width: 50, height: 60 });
  assert.equal(blink.sourceWidth, 1920);
  assert.equal(blink.sourceHeight, 1080);
  assert.throws(() => projectBlink({ ...seed, threshold: 0.4 }, video, options), /大于 0\.4/);
});

test('passes packaged starter scripts and converted seed data to real Windows runtime', async t => {
  const executable = runtimeExecutable({ packaged: false });
  if (!fs.existsSync(executable)) return t.skip('poke-runtime.exe not prepared');
  const existingRoot = path.resolve(__dirname, '../..');
  const output = path.resolve(__dirname, '../.test-output');
  fs.mkdirSync(output, { recursive: true });
  const userData = fs.mkdtempSync(path.join(output, 'hunt-config-'));
  const realSeed = createSeedConfig({ userData, existingRoot });
  const realScripts = createScripts({ executable, userData, existingRoot: path.join(existingRoot, 'script'),
    starterRoot, controller: {}, getVideo: () => video, emit: () => {} });
  t.after(async () => {
    await Promise.allSettled([realSeed.close(), realScripts.close()]);
    fs.rmSync(userData, { recursive: true, force: true });
  });
  const { resolver } = fixture({ seedConfig: realSeed, scripts: realScripts });
  const config = initial({ starterAuto: true, target: { species: 387, groups: [{ shiny: 'either' }] }, delay: { strategy: 'fixed', base: 50, window: 5 } });
  const { nativeConfig } = await resolver.prepare(config);
  assert.equal(nativeConfig.blink.eye, realSeed.get('config_starter.json').templateUrl);
  const events = [];
  const worker = startWorker(nativeConfig, { executable, event: event => {
    events.push(event);
    if (event.event === 'ready') void worker.stop('test ready');
  } });
  const result = await worker.done;
  assert.equal(result.status, 'stopped');
  assert.ok(events.some(event => event.event === 'ready'));
});


test('defaults ordinary and starter thresholds independently and projects all sync modes', async () => {
  const { resolver } = fixture();
  const config = initial({ shinyThresholdSec: undefined, correction: undefined });
  const normal = (await resolver.prepare(config)).nativeConfig.parameters;
  assert.equal(normal.shiny_threshold_seconds, 4);
  assert.deepEqual([normal.reseed_threshold_frames, normal.reidentify_max_attempts, normal.reidentify_failure_policy],
    [900_000, 2, 'next_round']);
  for (const [syncMode, expected] of [['off', 0], ['noSync', 1], ['sync', 2]]) {
    const { nativeConfig } = await resolver.prepare({ ...config, syncMode, syncNature: '勤奋' });
    assert.equal(nativeConfig.parameters.sync_mode, expected);
    assert.equal(nativeConfig.parameters.sync_nature, expected ? '勤奋' : '');
    assert.equal(nativeConfig.parameters.filters[0].natures.filter(Boolean).length, 1);
  }
  const starter = { ...config, starterAuto: true, target: { species: 387, groups: [{}] }, shinyThresholdSec: 2.7 };
  assert.equal((await resolver.prepare({ ...starter, shinyThresholdSec: undefined })).nativeConfig.parameters.shiny_threshold_seconds, 5);
  assert.equal((await resolver.prepare(starter)).nativeConfig.parameters.shiny_threshold_seconds, 2.7);
  starter.starterShinyThresholdSec = 6.5;
  assert.equal((await resolver.prepare(starter)).nativeConfig.parameters.shiny_threshold_seconds, 6.5);
  assert.equal((await resolver.prepare({ ...starter, starterAuto: false })).nativeConfig.parameters.shiny_threshold_seconds, 2.7);
});

test('resolves and checks the actual starter Delay using configured strategy and species samples', async () => {
  const config = initial({ starterAuto: true, target: { species: 387, groups: [{}] }, delay: undefined });
  const { resolver } = fixture();
  assert.equal((await resolver.prepare(config)).nativeConfig.parameters.fixed_delay, 66);
  assert.deepEqual((await resolver.preflight(config)).find(item => item.id === 'delay').delay,
    { strategy: 'fixed', base: 66, window: 5, nextEstimate: 66 });
  const starterDelay = { strategy: 'fixed', base: 68, window: 7, nextEstimate: 66 };
  assert.equal((await resolver.prepare({ ...config, starterDelay })).nativeConfig.parameters.fixed_delay, 68);
  assert.equal((await resolver.prepare({ ...config, delay: starterDelay })).nativeConfig.parameters.fixed_delay, 68);
  let candidate = 77;
  const sampled = fixture({ loadDelay(species) { assert.equal(species, 387); return [{ candidates: [candidate] }]; },
    estimateDelay({ samples }) { return samples[0].candidates[0]; } }).resolver;
  const dynamic = { ...config, delay: { strategy: 'last', base: 100, window: 5 } };
  assert.equal((await sampled.preflight(dynamic)).find(item => item.id === 'delay').delay.nextEstimate, 77);
  candidate = 78;
  await assert.rejects(sampled.prepare(dynamic), /实际 Delay 小于 78/);
});

test('zero disables shiny OCR and preserves reverse OCR and escape restrictions', async () => {
  const config = initial({ shinyThresholdSec: 0, target: { species: 387, groups: [{}] } });
  const { resolver } = fixture({ ocr: { request: () => assert.fail('unneeded OCR request') }, ensureOcr: () => assert.fail('unneeded OCR initialization') });
  const prepared = await resolver.prepare(config);
  assert.equal(prepared.nativeConfig.parameters.shiny_threshold_seconds, 0);
  assert.ok(prepared.nativeConfig.scripts.hit);
  assert.deepEqual(prepared.ocrRegions, {});
  const withReverse = { ...config, scripts: { ...config.scripts, reverse: 'reverse.txt' } };
  const reverseOnly = fixture({ ocr: { request: () => ocrIds.slice(2).map(id => ({ id, rect: { x: 10, y: 20, w: 30, h: 40 } })) } }).resolver;
  assert.equal(Object.keys((await reverseOnly.prepare(withReverse)).ocrRegions).length, 8);
  const empty = fixture({ ocr: { request: () => [] } }).resolver;
  assert.deepEqual(requiredFailures(await empty.preflight(withReverse)), ocrIds.slice(2).map(id => `ocr.${id}`));
  await assert.rejects(resolver.prepare({ ...config, escapeContinue: true }), /逃跑续搜后必须将判闪阈值设为大于 0/);
});
