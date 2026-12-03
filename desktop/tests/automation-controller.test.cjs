const assert = require('node:assert/strict');
const { test } = require('node:test');
const { existsSync } = require('node:fs');
const path = require('node:path');
const { setTimeout: delay } = require('node:timers/promises');
const { createAutomationController } = require('../src/automation-controller.cjs');
const { createDevices } = require('../devices.cjs');
const { RuntimeClient } = require('../runtime-client.cjs');

function deferred() {
  let resolve, reject;
  const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}

function fixture(hooks = {}) {
  const calls = [], diagnostics = [];
  const controller = {
    child: { killed: false },
    async call(method, params) {
      calls.push({ method, params });
      if (hooks[method]) return hooks[method]();
      if (method === 'controller.acquire') return { owner: 'lease-1' };
      if (['controller.release', 'controller.stop'].includes(method)) return {};
      assert.fail(`Unexpected controller method ${method}`);
    },
    async sequence(params) {
      calls.push({ method: 'controller.sequence', params });
      return hooks.sequence?.();
    },
  };
  const make = options => createAutomationController({ controller, onDiagnostic: event => diagnostics.push(event), ...options });
  return { make, controller, calls, diagnostics };
}

function decode(actions) {
  return actions.map(action => action.kind === 'wait' ? action.duration_ms : `${action.key}:${action.down ? 'down' : 'up'}`);
}

const assertAction = (calls, expected) => {
  assert.deepEqual(calls.map(({ method }) => method), ['controller.acquire', 'controller.sequence', 'controller.release']);
  assert.equal(calls[1].params.owner, 'lease-1');
  assert.equal(calls[2].params.owner, 'lease-1');
  assert.deepEqual(decode(calls[1].params.actions), expected);
};

test('fixed BDSP actions and keepalive retain native key timing and release their lease', async () => {
  const { make, calls, diagnostics } = fixture();
  const actions = make();
  for (const [name, expected] of [
    ['reverse_page', ['RIGHT:down', 100, 'RIGHT:up', 2000]],
    ['exit_zoom', [2000, 'HOME:down', 100, 'HOME:up', 50, 'HOME:down', 100, 'HOME:up', 1000]],
    ['record_shiny', ['CAPTURE:down', 5000, 'CAPTURE:up']],
  ]) {
    await actions.request('controller_action', { action: name });
    assertAction(calls.splice(0), expected);
    assert.deepEqual(diagnostics.splice(0).map(({ action, status }) => [action, status]), [[name, 'started'], [name, 'completed']]);
  }
  await actions.request('keepalive');
  assertAction(calls, ['L:down', 50, 'L:up']);
});

test('starter operations preserve slot positioning and selection timing', async () => {
  const { make, calls } = fixture();
  const position = ['RIGHT:down', 100, 'RIGHT:up', 120];
  for (const [speciesId, count] of [[387, 0], [390, 1], [393, 2]]) {
    const actions = make({ speciesId });
    await actions.request('starter_action', { action: 'position' });
    if (!count) assert.deepEqual(calls, []);
    else assertAction(calls.splice(0), Array.from({ length: count }, () => position).flat());
    await actions.request('starter_action', { action: 'select', scriptId: 'select-1' });
    assertAction(calls.splice(0), ['A:down', 50, 'A:up', 800, 'UP:down', 50, 'UP:up', 100, 'A:down', 50, 'A:up']);
    await actions.request('starter_action', { action: 'press', durationMs: 200 });
    assertAction(calls.splice(0), ['A:down', 200, 'A:up']);
  }
});

test('invalid, stale and pre-aborted requests never acquire the controller', async () => {
  const { make, calls } = fixture();
  await assert.rejects(make().request('starter_action', { action: 'select' }), { code: 'INVALID_ARGUMENT' });
  await assert.rejects(make({ speciesId: 393 }).request('starter_action', { action: 'press', durationMs: 201 }), { code: 'INVALID_ARGUMENT' });
  await assert.rejects(make().request('controller_action', { action: 'custom' }), { code: 'INVALID_ARGUMENT' });
  await assert.rejects(make().request('unknown', {}), { code: 'METHOD_NOT_FOUND' });
  await assert.rejects(make().request('keepalive', {}, AbortSignal.abort()), { code: 'ABORT_ERR' });
  await assert.rejects(make({ isCurrent: () => false }).request('keepalive'), { code: 'ABORT_ERR' });
  assert.deepEqual(calls, []);
});

test('abort during acquire releases a granted lease without submitting any input', async () => {
  const acquire = deferred(), entered = deferred();
  const { make, calls, diagnostics } = fixture({ 'controller.acquire': () => { entered.resolve(); return acquire.promise; } });
  const owned = new AbortController();
  const actions = make({ signal: owned.signal });
  const operation = actions.request('controller_action', { action: 'record_shiny' });
  const result = assert.rejects(operation, { code: 'ABORT_ERR' });
  await entered.promise;
  owned.abort('stop requested');
  acquire.resolve({ owner: 'late-lease' });
  await result;
  assert.deepEqual(calls, [
    { method: 'controller.acquire', params: undefined },
    { method: 'controller.release', params: { owner: 'late-lease' } },
  ]);
  assert.equal(diagnostics.at(-1).status, 'cancelled');
  assert.equal(actions.busy, false);
});

test('cancelling an active sequence awaits stop acknowledgment and prevents overlapping input', async () => {
  const entered = deferred(), sequence = deferred(), stopped = deferred(), neutral = deferred();
  const { make, calls } = fixture({
    sequence: () => { entered.resolve(); return sequence.promise; },
    'controller.stop': () => { stopped.resolve(); return neutral.promise; },
  });
  const outer = new AbortController(), request = new AbortController();
  const actions = make({ signal: outer.signal });
  const operation = actions.request('controller_action', { action: 'reverse_page' }, request.signal);
  let settled = false;
  const result = assert.rejects(operation, { code: 'ABORT_ERR' }).then(() => { settled = true; });
  await entered.promise;
  await assert.rejects(actions.request('keepalive'), { code: 'BUSY' });
  request.abort();
  await stopped.promise;
  const closing = actions.close();
  sequence.reject(new Error('sequence cancelled'));
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(settled, false);
  assert.equal(actions.busy, true);
  neutral.resolve();
  await Promise.all([result, closing]);
  assert.deepEqual(calls.map(({ method }) => method), ['controller.acquire', 'controller.sequence', 'controller.stop']);
  await assert.rejects(actions.request('keepalive'), { code: 'ABORT_ERR' });
});

test('stop_script affects only its matching starter selection and waits for release', async () => {
  const entered = deferred(), sequence = deferred();
  const { make, calls, diagnostics } = fixture({
    sequence: () => { entered.resolve(); return sequence.promise; },
    'controller.stop': () => sequence.reject(new Error('sequence cancelled')),
  });
  const actions = make({ speciesId: 387 });
  const operation = actions.request('starter_action', { action: 'select', scriptId: 'select-1' });
  await entered.promise;
  assert.equal(await actions.stopScript('another-script'), false);
  assert.equal(await actions.stopScript('select-1'), true);
  await operation;
  assert.equal(diagnostics.at(-1).status, 'cancelled');
  assert.equal(calls.at(-1).method, 'controller.stop');
  assert.equal(await actions.stopScript('select-1'), false);
});

test('device loss releases no input on the replacement controller', async () => {
  const sequenceError = new Error('device offline');
  const { make, calls, controller } = fixture({ sequence: () => {
    controller.child = { killed: false };
    throw sequenceError;
  } });
  const actions = make();
  await assert.rejects(actions.request('keepalive'), { code: 'CONTROLLER_RELEASE_FAILED' });
  assert.deepEqual(calls.map(({ method }) => method), ['controller.acquire', 'controller.sequence']);
});

test('action failure still releases the lease and reports the original error', async () => {
  const failure = new Error('sequence failed');
  const { make, calls } = fixture({ sequence: () => { throw failure; } });
  const actions = make();
  await assert.rejects(actions.request('keepalive'), failure);
  assert.equal(calls.at(-1).method, 'controller.release');
});

const executable = path.join(__dirname, '..', 'runtime', 'poke-runtime.exe');
const native = process.platform === 'win32' && existsSync(executable) && process.env.AUTO_BDSP_TEST_NATIVE_DEVICES === '1';
test('native mock returns to neutral when a five-second recording action is aborted', { skip: !native, timeout: 10_000 }, async t => {
  const devices = createDevices({ createClient: role => new RuntimeClient({ executable, role, testMode: true }), emit: () => {} });
  t.after(() => devices.close());
  await devices.request('devices.connectEasyCon', { port: 'mock' });
  const { controller } = devices;
  const neutral = (await controller.call('controller.debug')).report;
  const abort = new AbortController();
  const actions = createAutomationController({ controller, signal: abort.signal });
  t.after(() => actions.close());
  const operation = actions.request('controller_action', { action: 'record_shiny' });
  const completion = assert.rejects(operation, { code: 'ABORT_ERR' });
  let observedPressed = false;
  try {
    for (let i = 0; i < 100; i++) {
      const { report } = await controller.call('controller.debug');
      if (Buffer.compare(Buffer.from(report), Buffer.from(neutral)) !== 0) { observedPressed = true; break; }
      await delay(15);
    }
    assert.ok(observedPressed, 'capture button was held');
  } finally { abort.abort(); }
  await completion;
  const state = await controller.call('controller.status');
  assert.equal(state.owned, false);
  assert.equal(state.running, false);
  assert.deepEqual((await controller.call('controller.debug')).report, neutral);
});
