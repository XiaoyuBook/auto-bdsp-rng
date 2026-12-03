const { test } = require('node:test');
const assert = require('node:assert/strict');
const { createHuntService } = require('../src/hunt-service.cjs');
const { createHuntSearch } = require('../src/hunt-search.cjs');
const { createRecordsLogs } = require('../src/records-logs-service.cjs');
const { createSession } = require('../session.cjs');

const seed = { pair: ['1234567887654321', '8765432112345678'] };
const profile = { version: 'BD', tid: 12345, sid: 54321 };
const row = { advances: 420, pid: 0x1234, ec: 0x4567, shiny: 0, nature: 0, characteristic: 0, ivs: [31, 0, 1, 2, 3, 4], ability: 0, gender: 0 };
const config = { start: 'capture', loop: { kind: 'infinite' }, target: { species: 387, groups: [{ shiny: 'any' }] }, shinyThresholdSec: 4 };

function deferred() {
  let resolve;
  const promise = new Promise(done => { resolve = done; });
  return { promise, resolve };
}

function harness(workerFactory, { createClient, scripts } = {}) {
  const session = createSession('1');
  const records = createRecordsLogs({ queryLogs: session.queryLogs });
  const seen = [];
  const hooks = [];
  let running = false;
  let video = { sourceId: 'mock-video' };
  const service = createHuntService({
    executable: 'fixture', workerFactory, createClient: createClient ?? (() => ({ close() {}, terminate() {} })),
    controller: {}, scripts: scripts ?? { runTaskScript: () => { throw new Error('unexpected controller input'); } },
    configAdapter: { async prepare() {
      return { video, profile, nativeConfig: { parameters: { max_advances: 500, blink_name: 'eye' } },
        frozen: { delay: 90 }, scripts: {}, delayConfig: {}, ocrRegions: {} };
    } },
    getVideo: () => video,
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
  assert.equal(killed, 2);
  assert.equal(h.seen.at(-1).type, 'run.stopping');
  await assert.rejects(workerOptions.request('script', { name: 'next.ecs', text: 'A 10', scriptId: 'next' }, workerOptions.signal), /video disconnected/);
  assert.equal(starts, 1);
  release.resolve();
  await stopped;
  assert.equal(closes, 2);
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
