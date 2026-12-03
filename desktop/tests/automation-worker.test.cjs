const assert = require('node:assert/strict');
const { EventEmitter } = require('node:events');
const { existsSync } = require('node:fs');
const path = require('node:path');
const { PassThrough } = require('node:stream');
const { setImmediate } = require('node:timers/promises');
const { test } = require('node:test');
const { startWorker } = require('../src/automation-worker.cjs');

const config = { command: 'tid-preview' };
const ready = { event: 'runtime.ready', role: 'automation', protocol: 1 };
const line = message => JSON.stringify(message) + '\n';

function fixture(options = {}) {
  const child = new EventEmitter();
  child.stdout = new PassThrough();
  child.stderr = new PassThrough();
  child.stdin = new PassThrough();
  let input = '';
  let killed = 0;
  const onKill = new Promise(resolve => { child.kill = () => { killed += 1; resolve(); }; });
  child.stdin.on('data', chunk => { input += chunk; });
  const worker = startWorker(config, {
    executable: 'test-runtime.exe',
    startupTimeoutMs: 5_000,
    stopTimeoutMs: 5_000,
    spawnProcess(executable, args) {
      assert.equal(executable, 'test-runtime.exe');
      assert.deepEqual(args, ['--role', 'automation', '--run', '--parent-pid', String(process.pid)]);
      return child;
    },
    ...options,
  });
  return {
    child, worker, onKill,
    get input() { return input.split('\n').filter(Boolean).map(JSON.parse); },
    get killed() { return killed; },
    send: message => child.stdout.write(line(message)),
    close: (code = 0) => child.emit('close', code),
  };
}

test('waits for a valid handshake before sending configuration and waits for child close after result', async () => {
  const events = [];
  const harness = fixture({ event: message => events.push(message) });
  const { child, worker } = harness;
  let settled = false;
  void worker.done.then(() => { settled = true; });
  assert.deepEqual(harness.input, []);
  assert.equal(worker.send({ event: 'battle', scriptId: 'first' }), false);
  const handshake = Buffer.from(line(ready));
  child.stdout.write(handshake.subarray(0, 7));
  assert.deepEqual(harness.input, []);
  child.stdout.write(handshake.subarray(7));
  assert.deepEqual(harness.input, [config]);
  assert.equal(worker.send({ event: 'battle', scriptId: 'first' }), true);
  assert.deepEqual(harness.input.at(-1), { event: 'battle', scriptId: 'first' });
  harness.send({ event: 'ready' });
  const result = { text: '中文😀'.repeat(20_000) };
  const output = Buffer.from(line({ event: 'result', result }));
  for (let i = 0; i < output.length; i += 317) child.stdout.write(output.subarray(i, i + 317));
  await setImmediate();
  assert.equal(settled, false);
  assert.equal(child.stdin.writableEnded, true);
  assert.deepEqual(events, [{ event: 'ready' }]);
  harness.close();
  assert.deepEqual(await worker.done, { status: 'completed', result });
});

test('stop aborts in-flight handlers and drops late requests, replies, progress, and battle', async () => {
  const calls = [];
  const events = [];
  const finish = new Map();
  const harness = fixture({
    event: message => events.push(message),
    request(method, params, signal) {
      calls.push({ method, params, signal });
      return new Promise((resolve, reject) => finish.set(method, { resolve, reject }));
    },
  });
  const { worker } = harness;
  harness.send(ready);
  harness.send({ event: 'request', id: 1, method: 'first', params: { value: 2 } });
  harness.send({ event: 'request', id: 2, method: 'second', params: {} });
  let settled = false;
  void worker.done.then(() => { settled = true; });
  const stopped = worker.stop('重新连接');
  assert.equal(stopped, worker.stop('second reason'));
  assert.deepEqual(harness.input, [config, { command: 'stop', reason: '重新连接' }]);
  assert.equal(calls[0].signal.aborted, true);
  assert.equal(calls[0].signal.reason.message, '重新连接');
  assert.equal(calls[0].signal, calls[1].signal);
  assert.equal(worker.send({ event: 'battle', scriptId: 'obsolete' }), false);
  harness.send({ event: 'request', id: 3, method: 'late' });
  harness.send({ event: 'progress', progress: { advancement: 20 } });
  harness.send({ event: 'log', message: '收尾' });
  finish.get('first').resolve(1);
  finish.get('second').reject(new Error('cancelled task'));
  harness.send({ event: 'result', result: { passed: true } });
  await setImmediate();
  assert.equal(settled, false);
  assert.equal(calls.length, 2);
  assert.deepEqual(events, [{ event: 'log', message: '收尾' }]);
  assert.equal(harness.input.length, 2);
  harness.close();
  assert.deepEqual(await stopped, { status: 'stopped', message: '重新连接' });
});

test('active requests send their results and errors and stop is child-specific', async () => {
  const first = fixture();
  const second = fixture({ request: async (method, params) => {
    if (method === 'failure') throw new Error('相机不可用');
    return params.result;
  } });
  first.send(ready);
  second.send(ready);
  const stopped = first.worker.stop();
  second.send({ event: 'request', method: 'result', id: 1, params: { result: 4 } });
  second.send({ event: 'request', method: 'failure', id: 2 });
  await setImmediate();
  assert.deepEqual(second.input, [config, { id: 1, result: 4 }, { id: 2, error: '相机不可用' }]);
  second.send({ event: 'done', status: 'completed', message: '完成' });
  second.close();
  first.close();
  assert.equal((await second.worker.done).status, 'completed');
  assert.equal((await stopped).status, 'stopped');
});

test('startup and stop timeouts terminate the specific child and still await close', async () => {
  const unready = fixture({ startupTimeoutMs: 15 });
  const stopped = fixture({ stopTimeoutMs: 15 });
  stopped.send(ready);
  const stopping = stopped.worker.stop();
  let done = false;
  void stopping.then(() => { done = true; });
  await Promise.all([unready.onKill, stopped.onKill]);
  assert.equal(unready.killed, 1);
  assert.equal(stopped.killed, 1);
  assert.equal(done, false);
  stopped.close(1);
  unready.close(1);
  assert.equal((await stopping).status, 'stopped');
  assert.match((await unready.worker.done).message, /启动超时/);
});

test('rejects incompatible handshake, oversized fragments and malformed UTF-8', async () => {
  for (const [input, pattern, maxLineBytes] of [
    [line({ ...ready, protocol: 2 }), /版本不匹配/, 128],
    ['z'.repeat(130), /超过限制/, 128],
    [Buffer.from([0xff, 0x0a]), /无效数据/, 128],
  ]) {
    const harness = fixture({ maxLineBytes });
    harness.child.stdout.write(input);
    assert.equal(harness.killed, 1);
    harness.close(1);
    assert.match((await harness.worker.done).message, pattern);
  }
});

test('a pre-aborted signal prevents spawn and abort during startup prevents config delivery', async () => {
  const external = new AbortController();
  const harness = fixture({ signal: external.signal });
  external.abort(new Error('取消启动'));
  const alreadyAborted = startWorker(config, { signal: external.signal, spawnProcess: () => assert.fail('spawned') });
  assert.equal((await alreadyAborted.done).status, 'stopped');
  harness.send(ready);
  assert.deepEqual(harness.input, []);
  assert.equal(harness.child.stdin.writableEnded, true);
  harness.close();
  assert.deepEqual(await harness.worker.done, { status: 'stopped', message: '取消启动' });
});

const executable = process.env.AUTO_POKE_RUNTIME || path.join(__dirname, '..', 'runtime', 'poke-runtime.exe');
test('the bundled native host returns inclusive fixed-seed TID rows and timings', { skip: !existsSync(executable) }, async () => {
  const worker = startWorker({ command: 'tid-preview', seed: ['40000000', '00000000', '40000000', '00000000'], frame_threshold: 4 },
    { executable, startupTimeoutMs: 10_000 });
  const outcome = await worker.done;
  assert.equal(outcome.status, 'completed', outcome.message);
  assert.deepEqual(outcome.result.id_states.map(row => row.advances), [0, 1, 2, 3, 4]);
  assert.equal(outcome.result.id_elapsed_seconds[0], 0);
  assert.ok(outcome.result.id_elapsed_seconds[1] > 3);
});
