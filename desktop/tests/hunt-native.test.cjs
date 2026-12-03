const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');
const { encodeBgrPng } = require('../frames.cjs');
const { RuntimeClient, runtimeExecutable } = require('../runtime-client.cjs');
const { createHuntSearch } = require('../src/hunt-search.cjs');
const { projectDelay } = require('../src/hunt-config.cjs');
const { startWorker } = require('../src/automation-worker.cjs');
const { createHuntEvents } = require('../src/hunt-events.cjs');
const { createRecordsLogs } = require('../src/records-logs-service.cjs');
const { createDevices } = require('../devices.cjs');
const { createHuntService } = require('../src/hunt-service.cjs');
const { createScripts } = require('../scripts-service.cjs');

const replayDirectory = process.env.AUTO_BDSP_REPLAY_DIR ?? (() => {
  const build = path.resolve(__dirname, '../.runtime-build');
  const metadata = path.resolve(__dirname, '../runtime/runtime-build.json');
  if (!fs.existsSync(metadata) || !fs.existsSync(build)) return undefined;
  const { patch } = JSON.parse(fs.readFileSync(metadata, 'utf8'));
  if (!patch) return undefined;
  const checkout = fs.readdirSync(build).find(name => name.endsWith(`-${patch.sha256.slice(0, 20)}`));
  return checkout ? path.join(build, checkout, 'runtime/build/Release') : undefined;
})();
const replayPath = name => replayDirectory && path.join(replayDirectory, `bdsp-${name}-replay.exe`);
const unavailable = name => !replayPath(name) || !fs.existsSync(replayPath(name));
const words = ['12345678', '87654321', '87654321', '12345678'];

function replay(name, inputs, args = []) {
  const input = inputs.map((params, id) => JSON.stringify({ id, method: 'replay', params })).join('\n') + '\n';
  const child = spawnSync(replayPath(name), args, { input, encoding: 'utf8', windowsHide: true, timeout: 20_000, maxBuffer: 8 * 1024 * 1024 });
  assert.ifError(child.error);
  assert.equal(child.status, 0, child.stderr);
  const [ready, ...responses] = child.stdout.trim().split('\n').map(JSON.parse);
  assert.equal(ready.event, 'runtime.ready');
  assert.equal(responses.length, inputs.length);
  return responses.map((response, id) => {
    assert.equal(response.id, id);
    assert.equal(response.ok, true, JSON.stringify(response.error));
    return response.result;
  });
}

test('automatic correction reuses observations and finds Adv 550070 outside its 100k target scan', { skip: unavailable('capture') }, async t => {
  const root = path.resolve(__dirname, '../.test-output');
  await fs.promises.mkdir(root, { recursive: true });
  const directory = await fs.promises.mkdtemp(path.join(root, 'hunt-capture-'));
  t.after(() => fs.promises.rm(directory, { force: true, recursive: true }));
  const side = 8;
  async function image(name, levels) {
    const pixels = Buffer.alloc(side * side * 3);
    for (let i = 0; i < side * side; i++) pixels.fill(levels[i % levels.length], i * 3, i * 3 + 3);
    const data = await encodeBgrPng({ width: side, height: side, pixels });
    await fs.promises.writeFile(path.join(directory, `${name}.png`), data);
    return data.toString('base64');
  }
  const eye = await image('open-frame', [0, 128, 255, 128]);
  await image('closed-frame', [0, 255, 128, 128]);
  await image('screen', [0, 128, 255, 128]);
  function captureFrames(intervals) {
    let at = 1000;
    const blinkAt = intervals.map(interval => at += 1017 * interval);
    const frames = [];
    // The solver ignores the initial interval. Starting at 1 s clears the detector's warmup.
    for (let time = 0; time <= at + 900; time += 20) {
      const closed = blinkAt.some(blink => blink <= time && time < blink + 20);
      frames.push({ timestamp_ns: time * 1_000_000, now: 100 + time / 1000, image: closed ? 'closed-frame' : 'open-frame' });
    }
    return frames;
  }
  const frames = captureFrames([0, 24, 2, 11, 12, 1, 12]);
  const config = { parameters: { max_advances: 100_000 }, blink: {
    seed: words, npc: 0, noisy: false, eye, threshold: 0.9, sourceWidth: side, sourceHeight: side,
    roi: { x: 0, y: 0, width: side, height: side },
  } };
  const [direct, fallback, hinted] = replay('capture', [null, 10_000, 550_000].map(expected_advances_hint => ({
    config, previous: { expected_advances_hint }, frames, solve_seconds: -1,
  })), [directory]);
  for (const [label, result] of [['hinted', hinted], ['direct', direct], ['fallback', fallback]]) {
    assert.equal(result.error, undefined, `${label}: ${JSON.stringify(result.error)}`);
    assert.equal(result.result.current_advances, 550_070);
    assert.equal(result.events.filter(event => event.stage === 'start').length, 1);
  }
  assert.equal(direct.reads, fallback.reads);
  assert.equal(direct.reads, hinted.reads);
  assert.match(fallback.events.find(event => event.event === 'log').message, /0\.\.30000.*复用观测/);
  assert.ok(!hinted.events.some(event => event.event === 'log'));

  const boundaryFrames = captureFrames([0, 7, 7, 17, 1, 5, 1]);
  const boundarySeeds = [
    ['3F87F0FC', 'EECF6174', '12345678', '87654321'], // Unique match at 1,000,000.
    ['405AB3CC', '3F87F0FC', 'EECF6174', '12345678'], // Same pattern one advance later.
  ];
  const [included, excluded] = replay('capture', boundarySeeds.map(seed => ({
    config: { parameters: { max_advances: 2_000_000 }, blink: { ...config.blink, seed } },
    previous: {}, frames: boundaryFrames, solve_seconds: -1,
  })), [directory]);
  assert.equal(included.result?.current_advances, 1_000_000, JSON.stringify(included.error));
  assert.match(excluded.error?.message ?? '', /搜索范围内未找到匹配状态/);
});

function runnerInput(parameters = {}, more = {}) {
  return { config: {
    parameters: { start: 'capture', loop_mode: 'single', max_wait_frames: 300, fixed_delay: 100, ...parameters },
    scripts: {
      advance: { path: 'advance.ecs', text: '_目标帧数 = 300\n$精灵切换开关 = 0\nWAIT _目标帧数\n' },
      seed: { path: 'seed.ecs', text: 'A 10\n' },
      hit: { path: 'hit.ecs', text: 'B 30\n' },
      reverse: { path: 'reverse.ecs', text: 'X 50\n' },
    },
  }, ...more };
}
const row = advances => ({ advances, pid: 1, ec: 2, nature: 0 });

test('ordinary native runner enters search from each supported start point', { skip: unavailable('static') }, () => {
  const starts = ['script', 'capture', 'reidentify'];
  const traces = replay('static', starts.map(start => runnerInput({ start }, { stop_service: 'search' })));
  assert.deepEqual(traces.map(result => result.calls.filter(call => call.method !== 'stop_script').map(call => call.method)), [
    ['delay', 'script', 'capture', 'search'],
    ['delay', 'capture', 'search'],
    ['delay', 'current', 'reidentify', 'search'],
  ]);
});

test('native starter freezes each round’s trigger, reverse and record Delay before using the next strategy', { skip: unavailable('static') }, () => {
  const input = runnerInput({ loop_mode: 'count', loop_count: 2, starter_automation: true, auto_reverse: true, target_species: 387 }, {
    delay_batches: [66, 72], search_batches: [[row(420)], [row(420)]],
    starter_batches: [{ is_shiny: false, interval_seconds: 1.1 }, { is_shiny: false, interval_seconds: 1.2 }],
    reverse_batches: [{ candidates: [], delays: [65] }, { candidates: [], delays: [71] }],
  });
  const [result, invalid] = replay('static', [input, { ...input, delay_batches: [66, 78] }]);
  assert.equal(result.progress.phase, '已完成');
  assert.deepEqual(result.calls.filter(call => call.method === 'starter').map(call => call.delay), [66, 72]);
  assert.deepEqual(result.calls.filter(call => call.method === 'reverse').map(call => call.target.used_delay), [66, 72]);
  assert.deepEqual(result.calls.filter(call => call.method === 'record').map(call => call.candidates), [[65], [71]]);
  const locks = result.events.filter(event => event.progress?.starter_stage === 'start');
  assert.deepEqual(locks.map(({ progress }) => [progress.loop_index, progress.trigger_advances]), [[1, 354], [2, 348]]);
  assert.deepEqual(result.events.filter(event => event.name === 'cycle_result').map(event => event.args[3]), [66, 72]);
  assert.deepEqual(invalid.calls.filter(call => call.method === 'starter').map(call => call.delay), [66]);
  assert.match(JSON.stringify(invalid), /delay 小于 78/);
});

test('native overrun thresholds, retries, and explicit recovery policy', { skip: unavailable('static') }, () => {
  const cases = [
    { frames: 3000, next: 'reidentify' }, { frames: 900_000, next: 'reidentify' }, { frames: 900_001, next: 'capture' },
    { frames: 3000, next: 'capture', parameters: { reseed_threshold_frames: 2999 } },
  ];
  const output = replay('static', cases.map(({ frames, next, parameters }) => runnerInput(parameters, {
    search_batches: [[row(frames + 100)]], stop_service: next, stop_service_index: next === 'capture' ? 2 : 1,
  })));
  for (const [index, { frames, next }] of cases.entries()) {
    const calls = output[index].calls;
    const advance = calls.findIndex(call => call.name === 'advance.ecs');
    assert.match(calls[advance].text, new RegExp(`_目标帧数 = ${frames}`));
    assert.equal(calls[advance + 1].method, next);
    if (next === 'reidentify') assert.equal(calls[advance + 1].seed.expected_advances_hint, frames);
  }
  const [defaults, explicit] = replay('static', [{}, { reidentify_max_attempts: 1, reidentify_failure_policy: 'recapture_seed' }].map(parameters => runnerInput(parameters, {
    search_batches: [[row(3100)]], service_errors: { reidentify: { message: 'replay miss' } },
    stop_progress: { phase: parameters.reidentify_failure_policy ? '捕获Seed' : '运行测种脚本', index: 6 },
  })));
  assert.equal(defaults.calls.filter(call => call.method === 'reidentify').length, 2);
  assert.ok(defaults.events.some(event => /连续 2 次失败.*进入下一轮测种/.test(event.progress?.log_message)));
  assert.equal(explicit.calls.filter(call => call.method === 'reidentify').length, 1);
  assert.ok(explicit.events.some(event => /开始补救测 Seed/.test(event.progress?.log_message)));
});

test('native zero threshold executes the hit script and optionally reverses without OCR', { skip: unavailable('static') }, () => {
  const output = replay('static', [false, true].map(auto_reverse => runnerInput({ shiny_threshold_seconds: 0, auto_reverse }, {
    search_batches: [[row(103)]], reverse_batches: [{ candidates: [], delays: [] }],
  })));
  for (const [index, result] of output.entries()) {
    assert.equal(result.progress.phase, '已完成');
    assert.equal(result.calls.filter(call => call.method === 'script' && call.name === 'hit.ecs').length, 1);
    assert.ok(!result.calls.some(call => call.method === 'shiny'));
    assert.equal(result.calls.filter(call => call.method === 'reverse').length, index);
  }
});

const executable = runtimeExecutable({ packaged: false });
test('all eight Delay strategies and their parameters reach the bundled estimator', { skip: !fs.existsSync(executable) }, async () => {
  const samples = [[20], [40], [40], [44], [80, 100], [90]].map((candidates, index) => ({
    candidates, round_number: index + 1, excluded: index === 5,
  }));
  const estimate = async (strategy, settings = {}, rows = samples) => {
    const config = projectDelay({ strategy, base: 60, window: 5, multiCandidatePolicy: 'weighted',
      ewmaAlpha: 0.25, denseIntervalWidth: 4, ...settings });
    const result = await startWorker({ command: 'delay-estimate', profile: { config, samples: rows } }, { executable }).done;
    assert.equal(result.status, 'completed', result.message);
    return result.result;
  };
  const expected = [
    ['fixed', 'fixed', 60], ['last', 'last', 44], ['mode', 'mode', 40], ['median', 'median', 40],
    ['rolling', 'mean', 47], ['ema', 'ema', 56], ['trimmed', 'trimmed_mean', 41], ['dense', 'dense_interval', 40],
  ];
  for (const [strategy, effective, value] of expected) {
    const result = await estimate(strategy);
    assert.deepEqual([result.effective_strategy, result.value, result.used_fallback], [effective, value, false], strategy);
  }
  assert.equal((await estimate('rolling', { multiCandidatePolicy: 'ignore' })).value, 36);
  assert.deepEqual((await estimate('rolling', { window: 2 })).used_round_numbers, [4, 5]);
  assert.equal((await estimate('ema', { ewmaAlpha: 1 })).value, 90);
  const clusters = [10, 11, 12, 42, 42].map((value, index) => ({ candidates: [value], round_number: index + 1 }));
  assert.equal((await estimate('dense', { denseIntervalWidth: 0 }, clusters)).value, 42);
  assert.equal((await estimate('dense', { denseIntervalWidth: 2 }, clusters)).value, 11);
});
test('fixed seed retains ordinary and synchronized candidate tables and reverse lead', { skip: !fs.existsSync(executable) }, async t => {
  const client = new RuntimeClient({ executable });
  t.after(() => client.close());
  const config = { target: { species: 493, groups: [{}] } };
  const profile = { version: 'BD', tid: 12345, sid: 54321 };
  const seed = { pair: ['1234567887654321', '8765432112345678'] };
  const signal = new AbortController().signal;
  const searchFor = groups => createHuntSearch({ client, config: { target: { ...config.target, groups } }, profile,
    nativeConfig: { parameters: { max_advances: 16, reverse_lookup_window: 16, lead: 255 } } });
  const search = searchFor([{}]);
  const normal = await search({ seed, lead: 255 }, signal);
  const sync = await search({ seed, lead: 0, nature: 0 }, signal);
  // Frozen b6473dc StaticGenerator8 values: Synchronize changes both the nature and the body rolls.
  const traits = row => [row.advances, row.nature, row.height, row.weight];
  assert.deepEqual(normal.slice(0, 3).map(traits), [[0, 17, 48, 96], [1, 22, 124, 99], [2, 16, 69, 147]]);
  assert.deepEqual(sync.slice(0, 3).map(traits), [[0, 0, 245, 124], [1, 0, 48, 96], [2, 0, 99, 96]]);
  assert.equal(sync.length, normal.length);
  assert.ok(sync.every(row => row.nature === 0));
  assert.deepEqual(await searchFor([{ natures: ['固执'] }])({ seed, lead: 0, nature: 0 }, signal), []);
  const reverse = await search({ seed, reverse: { nature: '勤奋', target: { raw_target_advances: 0, sync_source: 'sync', sync_nature: 0 } } }, signal);
  assert.deepEqual(reverse.map(row => [row.advances, row.ec, row.pid]), sync.map(row => [row.advances, row.ec, row.pid]));
});


test('native runner searches from the configured lead and switches only for an alternate body match', { skip: unavailable('static') }, () => {
  const inputs = [
    runnerInput({ sync_mode: 0 }, { search_batches: [[row(3100)]] }),
    runnerInput({ sync_mode: 1, sync_nature: '勤奋' }, { search_sync_batches: [[row(3100)]] }),
    runnerInput({ sync_mode: 2, sync_nature: '勤奋' }, { search_sync_batches: [[row(3100)]] }),
    runnerInput({ sync_mode: 1, sync_nature: '勤奋', has_body_filters: true }, { search_sync_batches: [[], [row(3100)]] }),
  ].map(input => ({ ...input, stop_service: 'reidentify' }));
  const outputs = replay('static', inputs);
  const leadCalls = output => output.calls.filter(call => ['search', 'search_sync'].includes(call.method))
    .map(call => [call.method, call.lead, call.nature]);
  assert.deepEqual(outputs.map(leadCalls), [[['search', null, null]], [['search_sync', 255, null]],
    [['search_sync', 0, 0]], [['search_sync', 255, null], ['search_sync', 0, 0]]]);
  for (const [index, output] of outputs.entries()) {
    const advance = output.calls.find(call => call.name === 'advance.ecs');
    assert.match(advance.text, new RegExp(`\\$精灵切换开关 = ${index === 3 ? 1 : 0}`));
    const locked = output.events.find(event => event.progress?.locked_target?.sync_source)?.progress.locked_target;
    assert.deepEqual([locked?.sync_source, locked?.sync_nature], index >= 2 ? ['sync', 0] : ['no_sync', null]);
  }
});


test('real RNG pages archive all 200001 ordered candidates and stop during a later page', { skip: !fs.existsSync(executable), timeout: 90_000 }, async t => {
  const client = new RuntimeClient({ executable });
  t.after(() => client.close());
  const profile = { version: 'BD', tid: 12345, sid: 54321 };
  const config = { target: { species: 387, groups: [{}] }, shinyThresholdSec: 0 };
  const search = createHuntSearch({ client, profile, config, nativeConfig: { parameters: { max_advances: 200_000 } } });
  const seed = { pair: ['1234567887654321', '8765432112345678'] };
  for (const stopDuringSearch of [false, true]) {
    const records = createRecordsLogs({ queryLogs: () => [] });
    const runId = stopDuringSearch ? 'stopped-search' : 'inclusive-search';
    const frozen = { delay: 100, strategy: 'fixed', species: 387, scriptWaitFrames: 0 };
    const runEvents = createHuntEvents({ runId, kind: 'hunt', frozen, config, emit: records.onEvent, setCandidates: records.setCandidates });
    runEvents.onEvent({ event: 'history', name: 'cycle_start', args: [1] });
    const abort = new AbortController();
    let batchStart = 0;
    while (batchStart !== null) {
      if (stopDuringSearch && batchStart === 8192) {
        abort.abort(new Error('stop during third page'));
        await assert.rejects(search({ seed, batchStart }, abort.signal, runEvents.recordSearchBatch), /stop during third page/);
        break;
      }
      ({ next: batchStart } = await search({ seed, batchStart }, abort.signal, runEvents.recordSearchBatch));
    }
    const [round] = await records.request('records.rounds', { runId });
    const total = stopDuringSearch ? 8192 : 200001;
    assert.equal(round.candidateCount, total);
    for (const [offset, limit] of [[0, 3], [4094, 5], [total - 3, 3]]) {
      const page = await records.request('records.candidates', { runId, round: 1, offset, limit });
      assert.equal(page.total, total);
      assert.deepEqual(page.rows.map(item => item.adv), Array.from({ length: limit }, (_, i) => offset + i));
      assert.ok(page.rows.every(item => item.matchedGroups[0] === 0));
    }
  }
});

test('native runner chooses the earliest reachable candidate across pages and stops before a partial decision', { skip: unavailable('static') }, () => {
  const input = runnerInput({ fixed_delay: 100 }, {
    search_page_batches: [{ rows: [row(99)], next: 4096 }, { rows: [row(4100), row(4200)], next: null }],
  });
  const [completed, stopped] = replay('static', [
    { ...input, stop_progress: { phase: '决策过帧' } },
    { ...input, stop_service: 'search_page', stop_service_index: 2 },
  ]);
  assert.deepEqual(completed.calls.filter(call => call.method === 'search_page').map(call => call.start), [0, 4096]);
  assert.equal(completed.events.find(event => event.progress?.locked_target?.state).progress.locked_target.state.advances, 4100);
  assert.equal(stopped.events.some(event => event.progress?.locked_target?.state), false);
});

test('unique reverse shiny releases the native mock and rejects subsequent inputs', {
  skip: unavailable('static') || !fs.existsSync(executable) || process.env.AUTO_BDSP_TEST_NATIVE_DEVICES !== '1',
}, async t => {
  const devices = createDevices({ createClient: role => new RuntimeClient({ executable, role, testMode: true }), emit: () => {} });
  t.after(() => devices.close());
  await devices.request('devices.connectEasyCon', { port: 'mock' });
  const { controller } = devices;
  const video = { sourceId: 'reverse-replay' };
  const neutral = (await controller.call('controller.debug')).report;
  const root = path.resolve(__dirname, '../.test-output');
  await fs.promises.mkdir(root, { recursive: true });
  const userData = await fs.promises.mkdtemp(path.join(root, 'hunt-controller-'));
  t.after(() => fs.promises.rm(userData, { recursive: true, force: true }));
  const scripts = createScripts({ executable, controller, userData, existingRoot: userData, emit: () => {} });
  t.after(() => scripts.close());
  for (const shiny of [1, 2]) {
    const native = replay('static', [runnerInput({ start: 'script', loop_mode: 'infinite', auto_reverse: true, shiny_threshold_seconds: 2.8 }, {
      search_batches: [[row(103)]],
      reverse_batches: [{ candidates: [{ ...row(103), shiny }], delays: [] }],
    })])[0];
    assert.equal(native.progress.reverse_unique_shiny.shiny, shiny);
    const commands = native.calls.filter(call => call.method === 'script');
    assert.deepEqual(commands.map(call => call.name), ['seed.ecs']);
    let worker;
    let onStopped;
    const reportReady = new Promise(resolve => { onStopped = resolve; });
    const records = createRecordsLogs({ queryLogs: () => [] });
    const service = createHuntService({
      executable, controller, scripts, getVideo: () => video, acquireRun: () => () => {}, setCandidates: records.setCandidates,
      createClient: role => new RuntimeClient({ executable, role }),
      emit: event => { if (event.type === 'run.stopped') onStopped(event.report); },
      configAdapter: { prepare: async () => ({ video, profile: { version: 'BD' }, frozen: { delay: 100 }, scripts: {},
        nativeConfig: { parameters: { max_advances: 500 } } }) },
      workerFactory: (_input, options) => {
        worker = options;
        return { done: (async () => {
          for (const command of commands) {
            await options.request('script', { name: command.name, text: command.text, scriptId: 'seed' }, options.signal);
          }
          for (const event of native.events) options.event(event);
          return { status: 'completed' };
        })() };
      },
    });
    const before = await controller.call('controller.debug');
    await service.request('hunt.start', { config: { target: { species: 387, groups: [{}] }, loop: { kind: 'infinite' } } });
    const report = await reportReady;
    assert.equal(report.code, 'reverseGuard', report.detail);
    assert.equal(report.inputsStopped, true);
    const state = await controller.call('controller.status');
    assert.equal(state.owned, false);
    assert.equal(state.running, false);
    const stopped = await controller.call('controller.debug');
    assert.deepEqual(stopped.report, neutral);
    await assert.rejects(worker.request('controller_action', { action: 'reverse_page' }, worker.signal), /停止|原视频源|任务|当前/);
    assert.deepEqual((await controller.call('controller.debug')).history, stopped.history);
    const packets = stopped.history.slice(before.history.length).map(({ bytes }) => ((bytes[0] << 9) | (bytes[1] << 2) | (bytes[2] >> 5)) & 0xffff);
    assert.deepEqual(packets.filter(Boolean), [1 << 2]);
    await service.close();
  }
});

test('automated and offline filters accept raw characteristic, non-shiny, hidden ability and genderless', async () => {
  const { characteristics } = require('../static-data/pokefinder-bdsp.json');
  const { prepareFilter } = require('../static-jobs.cjs');
  const id = characteristics.indexOf('有一点点爱慕虚荣');
  assert.ok(id >= 0);
  const matches = { advances: 25, shiny: 0, ability: 2, gender: 2, characteristic: id, nature: 0,
    ec: '00000001', pid: '00000002', ivs: Array(6).fill(31), height: 50, weight: 50 };
  const wrong = { ...matches, advances: 26, characteristic: (id + 1) % 30 };
  const specific = { shiny: 'none', ability: 2, gender: 'genderless' };
  const groups = [{ ...specific, characteristics: ['有一点点爱慕虚荣'] }, { ...specific, characteristicIds: [id] }, {}];
  assert.deepEqual(groups.map(group => [prepareFilter(group).matches(matches), prepareFilter(group).matches(wrong)]), [[true, false], [true, false], [true, true]]);
  const search = createHuntSearch({ client: { call: async () => [matches, wrong] }, profile: { version: 'BD' },
    config: { target: { species: 493, groups } }, nativeConfig: { parameters: { max_advances: 30 } } });
  const rows = await search({ seed: { pair: ['1234567887654321', '8765432112345678'] } }, new AbortController().signal);
  assert.deepEqual(rows.map(row => row.matchedGroups), [[0, 1, 2], [2]]);
});
