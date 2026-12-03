const assert = require('node:assert/strict');
const { spawnSync } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');
const test = require('node:test');

const replayDirectory = process.env.AUTO_BDSP_REPLAY_DIR
  ?? path.resolve(__dirname, '../.test-output/pinned-runtime-source/runtime/build/Release');
const staticReplay = path.join(replayDirectory, 'bdsp-static-replay.exe');
const reverseReplay = path.join(replayDirectory, 'bdsp-reverse-replay.exe');
const nativeExecutable = process.env.AUTO_BDSP_REPLAY_RUNTIME
  ?? path.resolve(replayDirectory, '../../bin/Release/poke-runtime.exe');

function replay(executable, inputs) {
  const args = inputs.map((params, index) => JSON.stringify({ version: 1, id: index + 1, method: 'replay', params }));
  const child = spawnSync(executable, [], { input: `${args.join('\n')}\n`, encoding: 'utf8', windowsHide: true, timeout: 20_000 });
  assert.ifError(child.error);
  assert.equal(child.status, 0, child.stderr);
  const [ready, ...messages] = child.stdout.trim().split('\n').map(JSON.parse);
  assert.equal(ready.event, 'runtime.ready');
  assert.equal(messages.length, inputs.length);
  return messages.map((message, index) => {
    assert.equal(message.id, index + 1);
    assert.equal(message.ok, true, JSON.stringify(message.error));
    return message.result;
  });
}

const stats = { HP: 150, 攻击: 100, 防御: 90, 特攻: 110, 特防: 80, 速度: 120 };
const sample = {
  advances: 105, pid: 'F1234567', ec: '00000000', ivs: [31, 31, 31, 31, 31, 31],
  stats: Object.values(stats), nature: 3, shiny: 2,
};
const numeric = { ...sample, pid: 0xF1234567, ec: 0 };

function reverseInput(overrides = {}) {
  return {
    script: { path: 'reverse.ecs', text: 'X 50\n' },
    seed: { seed: { words: ['12345678', '87654321', '87654321', '12345678'] } },
    target: { raw_target_advances: 100, used_delay: null },
    fixed_delay: 100,
    notes: { nature: '固执', characteristic: '经常睡午觉' },
    stats: [{ stats }],
    rows: [sample],
    ...overrides,
  };
}

function staticInput(observed, overrides = {}) {
  const config = {
    parameters: { start: 'script', auto_reverse: true, shiny_threshold_seconds: 2.8, loop_mode: 'count', loop_count: 2 },
    scripts: {
      seed: { path: 'seed.ecs', text: 'A 10\n' },
      hit: { path: 'hit.ecs', text: 'B 30\n' },
      reverse: { path: 'reverse.ecs', text: 'X 50\n' },
    },
  };
  return { config, reverse_batches: [observed], ...overrides };
}

const reports = (result, name) => result.events.filter(event => event.event === 'history' && event.name === name);
const scripts = result => result.calls.filter(call => call.method === 'script').map(call => call.name);

function replaySkip(executable) {
  if (process.platform !== 'win32') return 'Windows native replay executable';
  if (process.env.AUTO_BDSP_REPLAY_DIR) return false;
  return !fs.existsSync(executable) && 'Build the fixed-source runtime replay targets';
}

test('native version probe confirms the reverse guard without device configuration', { skip: replaySkip(nativeExecutable) }, () => {
  const child = spawnSync(nativeExecutable, ['--role', 'automation', '--run', '--parent-pid', String(process.pid)], {
    input: `${JSON.stringify({ command: 'bdsp-automation-version' })}\n`,
    encoding: 'utf8', windowsHide: true, timeout: 10_000,
  });
  assert.ifError(child.error);
  assert.equal(child.status, 0, child.stderr);
  assert.deepEqual(child.stdout.trim().split('\n').map(JSON.parse), [
    { event: 'runtime.ready', protocol: 1, role: 'automation' },
    { event: 'result', result: { reverseGuard: 1, pagedSearch: 1 } },
  ]);
});

test('native reverse returns the full evidence even when calculated delays are empty', { skip: replaySkip(reverseReplay) }, () => {
  const [normal, noDelay, stopped] = replay(reverseReplay, [
    reverseInput(),
    reverseInput({ target: { raw_target_advances: 200, used_delay: 2 } }),
    reverseInput({ cancel_method: 'ocr', at: 2 }),
  ]);
  assert.deepEqual(normal.result, { candidates: [numeric], delays: [105] });
  assert.deepEqual(noDelay.result, { candidates: [numeric], delays: [] });
  for (const result of [normal, noDelay]) {
    assert.deepEqual(result.trace.find(event => event.name === 'reverse_result').args,
      [result.result.candidates, result.result.delays]);
  }
  assert.equal(stopped.cancelled, true);
  assert.equal(stopped.error.type, 'Cancelled');
  assert.equal(stopped.trace.some(event => event.name === 'reverse_result'), false);
});

test('native static runner ends the run for a unique star or square shiny', { skip: replaySkip(staticReplay) }, () => {
  const star = { ...numeric, shiny: 1 };
  const square = { ...numeric, shiny: 2 };
  const cases = ['single', 'count', 'infinite'].flatMap(mode => [
    { mode, candidate: star, delays: [103, 101, 101], recorded: [[101, 103]] },
    { mode, candidate: square, delays: [], recorded: [] },
  ]);
  const results = replay(staticReplay, cases.map(({ mode, candidate, delays }) => {
    const input = staticInput({ candidates: [candidate], delays });
    input.config.parameters.loop_mode = mode;
    return input;
  }));
  for (const [index, result] of results.entries()) {
    const { candidate, recorded } = cases[index];
    assert.deepEqual(result.returns[0], { result: result.progress });
    assert.equal(result.progress.phase, '已完成');
    assert.equal(result.progress.result_kind, 'shiny');
    assert.deepEqual(result.progress.reverse_unique_shiny, candidate);
    assert.match(result.progress.log_message, /反查唯一候选为闪光/);
    assert.deepEqual(scripts(result), ['seed.ecs']);
    assert.equal(result.calls.filter(call => call.method === 'reverse').length, 1);
    assert.equal(result.calls.filter(call => call.method === 'zoom').length, 0);
    assert.deepEqual(result.calls.filter(call => call.method === 'record').map(call => call.candidates), recorded);
    const finished = reports(result, 'cycle_result');
    assert.equal(finished.length, 1);
    assert.deepEqual(finished[0].args, [true, 1.25, 3, 100]);
  }
});

test('native static runner keeps looping for ambiguous or ordinary reverse results', { skip: replaySkip(staticReplay) }, () => {
  const results = replay(staticReplay, [
    staticInput({ candidates: [numeric, { ...numeric, shiny: 1, advances: 106 }], delays: [101] }),
    staticInput({ candidates: [{ ...numeric, shiny: 0 }], delays: [] }),
    staticInput([101, 101, 100]),
  ]);
  for (const result of results) {
    assert.equal(result.progress.phase, '已完成');
    assert.equal(result.progress.reverse_unique_shiny, undefined);
    assert.deepEqual(scripts(result), ['seed.ecs', 'seed.ecs']);
    assert.deepEqual(reports(result, 'cycle_result').map(event => event.args[0]), [false, false]);
  }
});

test('stop during reverse or delay recording wins over an otherwise unique shiny', { skip: replaySkip(staticReplay) }, () => {
  const observed = { candidates: [numeric], delays: [101] };
  const results = replay(staticReplay, [
    staticInput(observed, { stop_service: 'reverse' }),
    staticInput(observed, { stop_service: 'reverse', service_errors: { reverse: { message: 'aborted' } } }),
    staticInput(observed, { stop_service: 'record' }),
  ]);
  for (const [index, result] of results.entries()) {
    assert.equal(result.progress.phase, '空闲');
    assert.match(result.progress.log_message, /停止自动流程/);
    assert.equal(result.progress.reverse_unique_shiny, undefined);
    assert.equal(reports(result, 'cycle_result').length, 0);
    assert.deepEqual(scripts(result), ['seed.ecs']);
    assert.equal(result.calls.filter(call => call.method === 'record').length, index === 2 ? 1 : 0);
    assert.equal(result.calls.at(-1).method, 'stop_script');
  }
});
