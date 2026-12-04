const { test } = require('node:test');
const assert = require('node:assert/strict');
const path = require('node:path');
const { mkdir, mkdtemp, rm, stat, writeFile } = require('node:fs/promises');
const { createHuntConfig, projectDelay } = require('../src/hunt-config.cjs');
const { createHuntService } = require('../src/hunt-service.cjs');
const { createHuntSearch } = require('../src/hunt-search.cjs');
const { createRecordsLogs } = require('../src/records-logs-service.cjs');
const { createSession } = require('../session.cjs');
const { jsonState } = require('../src/task-state.cjs');
const { createDelaySamples } = require('../src/delay-samples.cjs');

const seed = { pair: ['1234567887654321', '8765432112345678'] };
const profile = { version: 'BD', tid: 12345, sid: 54321 };
const row = { advances: 420, pid: 0x1234, ec: 0x4567, shiny: 0, nature: 0, characteristic: 0, ivs: [31, 0, 1, 2, 3, 4], ability: 0, gender: 0 };
const config = { start: 'capture', loop: { kind: 'infinite' }, target: { species: 387, groups: [{ shiny: 'any' }] }, shinyThresholdSec: 4 };

function deferred() {
  let resolve;
  const promise = new Promise(done => { resolve = done; });
  return { promise, resolve };
}

function harness(workerFactory, { createClient, scripts, ...storage } = {}) {
  const session = createSession('1');
  const records = createRecordsLogs({ queryLogs: session.queryLogs });
  const seen = [];
  const hooks = [];
  let running = false;
  let video = { sourceId: 'mock-video' };
  const service = createHuntService({
    executable: 'fixture', workerFactory, createClient: createClient ?? (() => ({ close() {}, terminate() {} })),
    controller: {}, scripts: scripts ?? { runTaskScript: () => { throw new Error('unexpected controller input'); } },
    configAdapter: { ...createHuntConfig(), async prepare(config) {
      return { video, profile, nativeConfig: { parameters: { max_advances: 500, blink_name: 'eye' } },
        frozen: { delay: config.starterDelaysBySpecies?.[config.target.species]?.base ?? 90 }, scripts: {},
        delayConfig: projectDelay(config.starterDelaysBySpecies?.[config.target.species] ?? config.delay), ocrRegions: {} };
    } },
    getVideo: () => video,
    ...storage,
    setActiveConfig: id => hooks.push(id),
    now: (() => { let value = 100; return () => ++value; })(),
    acquireRun() {
      assert.equal(running, false);
      running = true;
      return () => { running = false; };
    },
    emit: event => { seen.push(event); session.publish(event); records.onEvent(event); },
    setCandidates: records.setCandidates,
  });
  return { service, seen, session, records, hooks, get running() { return running; }, loseVideo: () => { video = undefined; } };
}

for (const shiny of [1, 2]) test(`native reverse result preserves all round evidence for shiny=${shiny}`, async () => {
  const completed = deferred();
  const matched = { ...row, shiny, advances: 421 };
  const h = harness((_config, { event }) => {
    event({ event: 'delay', value: 82 });
    event({ event: 'history', name: 'cycle_start', args: [1] });
    event({ event: 'history', name: 'candidates_found', args: [[row], 0, []] });
    event({ event: 'progress', progress: { loop_index: 1, phase: '等待触发', fixed_delay: 82, locked_target: { state: row } } });
    event({ event: 'history', name: 'target_missed', args: [420, 421] });
    event({ event: 'history', name: 'candidates_refiltered', args: [[matched], 0, []] });
    event({ event: 'shiny', kind: 'result', intervalSeconds: 1.25, status: 'not_shiny' });
    event({ event: 'progress', progress: { loop_index: 1, phase: '反查个体' } });
    event({ event: 'log', message: '反查完成' });
    event({ event: 'history', name: 'reverse_result', args: [[matched], []] });
    event({ event: 'history', name: 'cycle_result', args: [true, 1.25, 338, 82] });
    event({ event: 'progress', progress: { loop_index: 1, phase: '已完成', result_kind: 'shiny', reverse_unique_shiny: matched } });
    return { done: Promise.resolve({ status: 'completed' }) };
  });
  const stop = h.session.attach(({ event }) => { if (event.type === 'run.stopped') completed.resolve(event.report); });
  const { runId } = await h.service.request('hunt.start', { config });
  const report = await completed.promise;
  stop();
  assert.equal(report.runId, runId);
  assert.equal(report.code, 'reverseGuard');
  assert.equal(report.framePreserved, true);
  assert.equal(report.phase, 'reverse');
  assert.deepEqual(report.candidateIds, ['1:421']);
  assert.equal(report.evidence[1].compare.measured, 1.25);
  const [summary] = await h.records.request('records.rounds', { runId });
  assert.equal(summary.frozen.delay, 82);
  assert.equal(summary.actualDelay, undefined);
  assert.equal(summary.researchCount, 1);
  assert.equal(summary.outcome, 'reverseGuard');
  const candidate = await h.records.request('records.candidates', { runId, round: 1, candidateId: '1:421', limit: 1 });
  assert.equal(candidate.rows[0].shiny, shiny === 1 ? 'star' : 'square');
  assert.ok(candidate.rows[0].tags.includes('matched'));
  assert.deepEqual(h.session.queryLogs({ runId, round: 1 }).map(entry => entry.text), ['反查完成']);
  assert.deepEqual(h.hooks, ['eye', null]);
  assert.equal(h.running, false);
});

test('device loss aborts native requests and confirms stop only after script and clients close', async () => {
  const playing = deferred();
  const release = deferred();
  let workerOptions;
  let starts = 0;
  let closes = 0;
  let killed = 0;
  const h = harness((_config, options) => {
    workerOptions = options;
    options.event({ event: 'history', name: 'cycle_start', args: [1] });
    void options.request('script', { name: 'seed.ecs', text: 'WAIT 700', scriptId: 'seed' }, options.signal).catch(() => {});
    return { done: new Promise(resolve => options.signal.addEventListener('abort', () => resolve({ status: 'stopped' }), { once: true })) };
  }, {
    createClient: () => ({ close() { closes++; }, terminate() { killed++; } }),
    scripts: { async runTaskScript(_name, { signal }) {
      starts++;
      playing.resolve();
      await release.promise;
      signal.throwIfAborted();
    } },
  });
  const { runId } = await h.service.request('hunt.start', { config });
  await playing.promise;
  h.loseVideo();
  const stopped = h.service.onDeviceLost('video', new Error('video disconnected'));
  assert.equal(workerOptions.signal.aborted, true);
  assert.equal(h.running, true);
  assert.equal(killed, 1);
  assert.equal(h.seen.at(-1).type, 'run.stopping');
  await assert.rejects(workerOptions.request('script', { name: 'next.ecs', text: 'A 10', scriptId: 'next' }, workerOptions.signal), /video disconnected/);
  assert.equal(starts, 1);
  release.resolve();
  await stopped;
  assert.equal(closes, 1);
  assert.equal(h.running, false);
  assert.equal(h.seen.at(-1).report.code, 'deviceLost');
  assert.equal(h.seen.at(-1).report.runId, runId);
});

test('native search batches inclusive bounds, preserves overlapping groups, and ignores hunt filters during reverse', async () => {
  const calls = [];
  const client = { async call(_method, payload) {
    calls.push(payload);
    return [{ ...row, advances: payload.initialAdvances, ec: '00004567', pid: '00001234' }];
  } };
  const search = createHuntSearch({ client, profile, config: { target: { species: 387, groups: [
    { shiny: 'any' }, { ivMin: [31, 0, 0, 0, 0, 0] }, { shiny: 'star' },
  ] } }, nativeConfig: { parameters: { max_advances: 4097, reverse_lookup_window: 500 } } });
  const signal = new AbortController().signal;
  const matches = await search({ seed }, signal);
  assert.deepEqual(calls.map(call => [call.initialAdvances, call.maxAdvances]), [[0, 4095], [4096, 1]]);
  assert.deepEqual(matches.map(match => match.matchedGroups), [[0, 1], [0, 1]]);
  calls.length = 0;
  const reverse = await search({ seed, reverse: { nature: '勤奋', target: { raw_target_advances: 70 } } }, signal);
  assert.equal(reverse[0].reverseSpecies, 'Turtwig');
  assert.equal(reverse[0].matchedGroups, undefined);
  assert.equal(calls[0].maxAdvances, 570);
  assert.equal(calls[0].filter.natures.filter(Boolean).length, 1);
  assert.equal(calls[0].profile, profile);
});


test('ordinary reverse window accepts zero and includes both endpoints at radius 10000', async () => {
  const calls = [];
  const client = { async call(_method, { initialAdvances, maxAdvances }) {
    calls.push([initialAdvances, initialAdvances + maxAdvances]);
    return [];
  } };
  const reverse = { target: { raw_target_advances: 42_000 } };
  const signal = new AbortController().signal;
  for (const [radius, expected] of [[0, [[42_000, 42_000]]], [10_000, [
    [32_000, 36_095], [36_096, 40_191], [40_192, 44_287], [44_288, 48_383], [48_384, 52_000],
  ]]]) {
    const hunt = createHuntSearch({ client, profile, config: { target: { species: 387, groups: [{}] } },
      nativeConfig: { parameters: { max_advances: 1_000_000_000, reverse_lookup_window: radius } } });
    await hunt({ seed, reverse }, signal);
    assert.deepEqual(calls.splice(0), expected);
  }
});

test('hunt config restores and preserves independent thresholds and lead settings', async () => {
  let saved;
  const { service } = harness(() => assert.fail('configuration should not launch a worker'), {
    loadConfig: () => saved, saveConfig: config => { saved = structuredClone(config); },
  });
  const defaults = await service.request('hunt.getConfig');
  assert.deepEqual([defaults.shinyThresholdSec, defaults.starterShinyThresholdSec, defaults.correction.maxAdv, defaults.correction.onFail],
    [4, 5, 900_000, 'nextRound']);
  const config = { ...defaults, shinyThresholdSec: 0, starterShinyThresholdSec: 6.1, syncMode: 'sync', syncNature: '固执' };
  await service.request('hunt.saveConfig', { config });
  assert.deepEqual(await service.request('hunt.getConfig'), config);
  saved = { shinyThresholdSec: 0, correction: { maxAdv: 4000, onFail: 'reseed' } };
  const restored = await service.request('hunt.getConfig');
  assert.deepEqual([restored.shinyThresholdSec, restored.starterShinyThresholdSec, restored.correction.maxAdv, restored.correction.onFail, restored.correction.attempts],
    [0, 5, 4000, 'reseed', 2]);
});


test('legacy active mode owns its single shiny threshold across resaves and restarts', async () => {
  let saved = { starterAuto: true, shinyThresholdSec: 6.5 };
  const loadConfig = () => saved;
  const saveConfig = config => { saved = structuredClone(config); };
  const restart = () => harness(() => assert.fail('configuration should not launch a worker'), { loadConfig, saveConfig }).service;
  const service = restart();
  const restored = await service.request('hunt.getConfig');
  assert.deepEqual([restored.shinyThresholdSec, restored.starterShinyThresholdSec], [4, 6.5]);
  await service.request('hunt.saveConfig', { config: restored });
  assert.deepEqual([saved.shinyThresholdSec, saved.starterShinyThresholdSec], [4, 6.5]);
  assert.deepEqual(await restart().request('hunt.getConfig'), saved);
  saved = { starterAuto: false, shinyThresholdSec: 3.5 };
  const normal = await service.request('hunt.getConfig');
  assert.deepEqual([normal.shinyThresholdSec, normal.starterShinyThresholdSec], [3.5, 5]);
  saved = { starterAuto: true, shinyThresholdSec: 0, starterShinyThresholdSec: 6.5 };
  const explicit = await service.request('hunt.getConfig');
  assert.deepEqual([explicit.shinyThresholdSec, explicit.starterShinyThresholdSec], [0, 6.5]);
});

const fixed = base => ({ strategy: 'fixed', base, nextEstimate: base, window: 5 });

test('starter delays persist by species and a stale ordinary save preserves the initialized strategy and sample', async () => {
  let saved;
  const samples = new Map();
  const storage = { loadConfig: () => saved, saveConfig: config => { saved = structuredClone(config); },
    loadDelay: species => samples.get(species) ?? [] };
  const restart = () => harness(() => assert.fail('saving should not launch a worker'), storage).service;
  const service = restart();
  const normal = await service.request('hunt.getConfig');
  const turtwig = { ...normal, starterAuto: true };
  assert.equal((await service.request('hunt.saveConfig', { config: turtwig })).starterDelaysBySpecies[387].base, 66);
  samples.set(387, [{ candidates: [65] }]);
  assert.equal((await service.request('hunt.saveConfig', { config: normal })).starterDelaysBySpecies[387].base, 66);
  assert.equal((await service.request('hunt.saveConfig', { config: turtwig })).starterDelaysBySpecies[387].base, 66);
  assert.deepEqual(samples.get(387), [{ candidates: [65] }]);
  await service.request('hunt.saveConfig', { config: turtwig, starterDelayUpdates: { 387: fixed(74) } });
  const chimchar = { ...await service.request('hunt.getConfig'), target: { ...normal.target, species: 390 } };
  assert.deepEqual((await service.request('hunt.saveConfig', { config: chimchar })).starterDelaysBySpecies,
    { 387: fixed(74), 390: fixed(66) });
  await service.request('hunt.saveConfig', { config: turtwig });
  const reloaded = await restart().request('hunt.getConfig');
  assert.deepEqual(reloaded.starterDelaysBySpecies, { 387: fixed(74), 390: fixed(66) });
  assert.equal(reloaded.target.species, 387);
  saved = { ...normal, starterDelay: fixed(74) };
  const legacy = await restart().request('hunt.getConfig');
  assert.equal(legacy.starterDelay, undefined);
  assert.deepEqual(legacy.starterDelaysBySpecies, { 387: fixed(74) });
  saved = undefined;
  assert.equal((await service.request('hunt.saveConfig', { config: turtwig })).starterDelaysBySpecies[387], undefined);
});

test('native delay_profile requests load active-species edits between rounds and retain frozen evidence', async () => {
  let saved;
  const roundOne = deferred(), resume = deferred(), completed = deferred();
  const h = harness((_config, { event, request, signal }) => ({ done: (async () => {
    for (const [index, expected] of [66, 72].entries()) {
      const round = index + 1;
      const { config: delay } = await request('delay_profile', {}, signal);
      assert.equal(delay.baseline_delay, expected);
      event({ event: 'delay', value: delay.baseline_delay });
      event({ event: 'history', name: 'cycle_start', args: [round] });
      if (round === 1) { roundOne.resolve(); await resume.promise; }
      event({ event: 'progress', progress: { loop_index: round, phase: '等待触发', fixed_delay: expected,
        current_advances: 200, raw_target_advances: 420, trigger_advances: 420 - delay.baseline_delay } });
      event({ event: 'history', name: 'cycle_result', args: [false, 1.25, 420 - expected, expected] });
    }
    return { status: 'completed' };
  })() }), { loadConfig: () => saved, saveConfig: config => { saved = structuredClone(config); } });
  const detach = h.session.attach(({ event }) => { if (event.type === 'run.stopped') completed.resolve(event.report); });
  const starter = { ...await h.service.request('hunt.getConfig'), starterAuto: true, loop: { kind: 'count', count: 2 } };
  const { runId } = await h.service.request('hunt.start', { config: starter });
  await roundOne.promise;
  await h.service.request('hunt.saveConfig', { config: { ...starter, target: { ...starter.target, species: 390 } } });
  await assert.rejects(h.service.request('hunt.saveConfig', { delayUpdate: { species: 387, starter: true, delay: fixed(78) } }), /实际 Delay 小于 78/);
  const updated = await h.service.request('hunt.saveConfig', { delayUpdate: { species: 387, starter: true, delay: fixed(72) } });
  assert.equal(updated.target.species, 390);
  assert.deepEqual(updated.starterDelaysBySpecies, { 387: fixed(72), 390: fixed(66) });
  assert.equal((await h.records.request('records.rounds', { runId }))[0].frozen.delay, 66);
  resume.resolve();
  assert.equal((await completed.promise).code, 'completed');
  detach();
  const rounds = await h.records.request('records.rounds', { runId });
  assert.deepEqual(rounds.map(record => [record.round, record.frozen.delay]).sort(), [[1, 66], [2, 72]]);
  assert.deepEqual(h.seen.filter(event => event.type === 'progress').map(event => event.progress.triggerAdv), [354, 348]);
});

test('keeps ordinary and synchronized candidates at the same Adv and links synced reverse evidence', async () => {
  const synced = { ...row, nature: 3 };
  const result = deferred();
  const h = harness((_config, { event }) => {
    event({ event: 'history', name: 'cycle_start', args: [1] });
    event({ event: 'history', name: 'candidates_found', args: [[row, synced], 1, ['no_sync', 'sync']] });
    event({ event: 'progress', progress: { loop_index: 1, phase: '等待触发', locked_target: { state: synced, sync_source: 'sync' } } });
    const matched = { ...synced, shiny: 1 };
    event({ event: 'history', name: 'reverse_result', args: [[matched], []] });
    event({ event: 'progress', progress: { loop_index: 1, phase: '已完成', result_kind: 'shiny', reverse_unique_shiny: matched } });
    return { done: Promise.resolve({ status: 'completed' }) };
  });
  const detach = h.session.attach(({ event }) => { if (event.type === 'run.stopped') result.resolve(event.report); });
  const { runId } = await h.service.request('hunt.start', { config });
  assert.deepEqual((await result.promise).candidateIds, ['1:420:sync']);
  detach();
  const { rows: entries } = await h.records.request('records.candidates', { runId, round: 1, limit: 2 });
  assert.deepEqual(entries.map(candidate => [candidate.id, candidate.nature, candidate.tags]), [
    ['1:420', '勤奋', []], ['1:420:sync', '固执', ['synced', 'locked', 'matched', 'unique']],
  ]);
});

async function storageDirectory(t) {
  const root = path.join(__dirname, '../.test-output');
  await mkdir(root, { recursive: true });
  const directory = await mkdtemp(path.join(root, 'hunt-delay-'));
  t.after(async () => {
    try { await rm(directory, { recursive: true, force: true, maxRetries: 4, retryDelay: 30 }); }
    catch (cause) { throw new Error(`无法清理 Delay 测试目录 ${directory}：${cause.message}`, { cause }); }
    await assert.rejects(stat(directory), { code: 'ENOENT' });
  });
  return directory;
}

test('ordinary profiles survive target switching and restart, and explicit base 100 survives starter activation', async t => {
  const directory = await storageDirectory(t);
  const restart = () => {
    const state = jsonState(directory, 'hunt.json');
    return harness(() => assert.fail('saving should not launch a worker'), {
      loadConfig: state.read, saveConfig: state.write, ...createDelaySamples(directory),
    }).service;
  };
  const service = restart();
  const original = await service.request('hunt.getConfig');
  const choose = (species, starterAuto = false) => ({ ...original, target: { species, groups: [{}] }, starterAuto });
  const save = (species, base) => service.request('hunt.saveConfig', {
    config: choose(species), delayUpdates: [{ species, starter: false, delay: fixed(base) }],
  });
  await save(493, 43);
  await save(491, 57);
  const arceus = await service.request('hunt.saveConfig', { config: choose(493) });
  assert.equal(arceus.delay.base, 43);
  assert.deepEqual(arceus.delaysBySpecies, { 491: fixed(57), 493: fixed(43) });
  assert.equal((await restart().request('hunt.getConfig')).delay.base, 43);
  const stale = await save(393, 72);
  await save(393, 100);
  const piplup = await service.request('hunt.saveConfig', { config: { ...stale, starterAuto: true } });
  assert.equal(piplup.starterDelaysBySpecies[393].base, 100);
  const restored = await restart().request('hunt.getConfig');
  assert.equal(restored.starterDelaysBySpecies[393].base, 100);
  await assert.rejects(service.request('hunt.saveConfig', { delayUpdate: { species: 393, starter: true, delay: fixed(78) } }), /小于 78/);
  assert.equal((await service.request('hunt.delaySamples', { species: 393, starter: true })).delay.base, 100);
});

test('per-species sample archive migrates old records and retains all 201 rounds through exclusion, restart and clear', async t => {
  const directory = await storageDirectory(t);
  await writeFile(path.join(directory, 'delay-samples.json'), JSON.stringify({ 493: [
    { candidates: [43], round_number: 1, observed_at: '2026-12-01T00:00:00Z', excluded: false },
  ] }), 'utf8');
  const storage = createDelaySamples(directory);
  const writes = await Promise.allSettled(Array.from({ length: 200 }, (_, index) => storage.saveDelay(493, [index + 44, index + 44])));
  await storage.drainDelaySamples();
  const failed = writes.find(write => write.status === 'rejected');
  if (failed) throw failed.reason;
  await storage.saveDelay(491, [57]);
  const restart = () => harness(() => assert.fail('sample queries should not launch a worker'), createDelaySamples(directory)).service;
  const service = restart();
  const query = { species: 493, delay: { ...fixed(100), strategy: 'last' } };
  const newest = await service.request('hunt.delaySamples', { ...query, offset: 0, limit: 1 });
  assert.deepEqual([newest.total, newest.rows[0].round, newest.rows[0].status], [201, 201, 'used']);
  const oldest = await service.request('hunt.delaySamples', { ...query, offset: 200, limit: 1 });
  assert.deepEqual(oldest.rows, [{ round: 1, candidates: [43], observedAt: '2026-12-01T00:00:00Z', excluded: false, status: 'outside_window' }]);
  await service.request('hunt.setDelaySampleExcluded', { species: 493, round: 201, excluded: true });
  const excluded = await restart().request('hunt.delaySamples', { ...query, limit: 2 });
  assert.deepEqual(excluded.rows.map(row => row.status), ['excluded', 'used']);
  await service.request('hunt.setDelaySampleExcluded', { species: 493, round: 201, excluded: false });
  assert.equal((await restart().request('hunt.delaySamples', { ...query, limit: 1 })).rows[0].status, 'used');
  await service.request('hunt.clearDelaySamples', { species: 493 });
  assert.equal((await restart().request('hunt.delaySamples', query)).total, 0);
  assert.equal((await service.request('hunt.delaySamples', { species: 491 })).total, 1);
});
