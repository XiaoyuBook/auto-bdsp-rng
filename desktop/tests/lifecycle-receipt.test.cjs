const { test } = require('node:test');
const assert = require('node:assert/strict');
const { createHuntService } = require('../src/hunt-service.cjs');
const { createAutomationController, neutralReceipt } = require('../src/automation-controller.cjs');

function deferred() {
  let resolve;
  const promise = new Promise(done => { resolve = done; });
  return { promise, resolve };
}

function huntFixture() {
  const entered = deferred(), finish = deferred(), events = [];
  let generation = 1;
  let occupied = false;
  const service = createHuntService({
    configAdapter: { async prepare() { entered.resolve(); return finish.promise; } },
    workerFactory: () => assert.fail('stale preparation launched a worker'),
    getVideo: () => ({ sourceId: 'same physical camera' }),
    getDeviceGenerations: () => ({ videoGeneration: 1, controllerGeneration: generation }),
    controller: {}, scripts: {}, emit: event => events.push(event),
    acquireRun() {
      assert.equal(occupied, false);
      occupied = true;
      return () => { occupied = false; };
    },
  });
  const start = (runId, extra) => service.request('hunt.start', { config: { start: 'capture', target: { species: 387 } }, runId, ...extra });
  return { service, start, entered, finish, events, reconnect: () => ++generation, get occupied() { return occupied; } };
}

test('stopping Hunt preparation invalidates its late result and awaits cleanup', async () => {
  const fixture = huntFixture();
  const result = fixture.start('prepare-stop');
  const rejected = assert.rejects(result, /用户停止/);
  assert.equal(fixture.occupied, true);
  assert.equal(fixture.events[0].type, 'run.preparing');
  assert.equal(fixture.service.ownsRun('prepare-stop'), true);
  await fixture.entered.promise;
  const stopped = fixture.service.stop({ runId: 'prepare-stop' });
  assert.equal(fixture.occupied, true);
  fixture.finish.resolve({});
  await Promise.all([stopped, rejected]);
  assert.equal(fixture.occupied, false);
  assert.deepEqual(fixture.events.map(event => event.type), ['run.preparing', 'run.stopping', 'run.stopped']);
  assert.deepEqual(fixture.events.at(-1).report.controllerNeutral, { status: 'notNeeded' });
});

test('same-port reconnect invalidates a prepare request even if its preflight eventually succeeds', async () => {
  const fixture = huntFixture();
  const start = fixture.start('prepare-lost');
  await fixture.entered.promise;
  fixture.reconnect();
  fixture.finish.resolve({});
  await assert.rejects(start, { code: 'DEVICE_CHANGED' });
  assert.equal(fixture.events.at(-1).report.code, 'deviceLost');
  assert.equal(fixture.occupied, false);
});

test('serial-write receipts remain unconfirmed and explicit release failures survive completion', async () => {
  const raw = (ok, evidence, detail = {}) => ({ neutralReceipt: { attempted: true, ok, evidence, ...detail } });
  assert.equal(neutralReceipt(raw(true, 'serialWrite')).status, 'unconfirmed');
  assert.equal(neutralReceipt(raw(true, 'deviceAck')).status, 'confirmed');
  const io = createAutomationController({ controller: {
    call(method) {
      if (method === 'controller.acquire') return { owner: 'owner' };
      assert.equal(method, 'controller.release');
      return raw(false, 'none', { error: 'serial fault', code: 'SERIAL_WRITE' });
    },
    async sequence() { return { operation: 'keepalive-1' }; },
  } });
  await assert.rejects(io.request('keepalive'), { code: 'CONTROLLER_RELEASE_FAILED' });
  await io.close();
  assert.equal(io.neutralReceipt.status, 'failed');
  assert.equal(io.neutralReceipt.errorCode, 'SERIAL_WRITE');
  assert.equal(io.neutralReceipt.operationId, 'keepalive-1');
});

test('automation refuses to use the prior lease after the controller generation changes', async () => {
  let generation = 1;
  const lease = deferred();
  const acquired = deferred();
  const calls = [];
  const io = createAutomationController({ controller: {
    getConnectionGeneration: () => generation,
    async call(method) { calls.push(method); acquired.resolve(); return lease.promise; },
    sequence() { assert.fail('stale lease was used'); },
  } });
  const action = io.request('keepalive');
  await acquired.promise;
  generation++;
  lease.resolve({ owner: 'old-lease' });
  await assert.rejects(action, { code: 'CONTROLLER_RELEASE_FAILED' });
  assert.deepEqual(calls, ['controller.acquire']);
  assert.equal(io.neutralReceipt.errorCode, 'CONTROLLER_LOST');
});
