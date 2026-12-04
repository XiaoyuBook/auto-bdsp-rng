const assert = require('node:assert/strict');
const test = require('node:test');
const { createActivityCoordinator } = require('../src/activity-coordinator.cjs');

const lease = (id, fields = {}) => ({ id, kind: 'export', label: id, stage: 'preparing', cancellable: true, ...fields });

test('install claims admission atomically and can hand the lock to shutdown', async () => {
  const modes = [];
  const activity = createActivityCoordinator({ onChange: snapshot => modes.push(snapshot.mode) });
  const release = activity.register(lease('preparing'));
  assert.equal(activity.acquireExclusive('install').blockers[0].id, 'preparing');
  release();
  const install = activity.acquireExclusive('install');
  assert.equal(install.ok, true);
  assert.equal(activity.canAccept('staticQuery'), false);
  assert.throws(() => activity.register(lease('late-export')), /暂不接受/);
  assert.equal(activity.acquireExclusive('shutdown').ok, false);
  const shutdown = activity.acquireExclusive('shutdown', { fromInstall: true });
  assert.equal(shutdown.ok, true);
  install.release();
  await shutdown.done;
  assert.equal(activity.getSnapshot().mode, 'shuttingDown');
  assert.deepEqual(modes.slice(-2), ['installing', 'shuttingDown']);
});

test('shutdown cancels pending work and waits for confirmed save and device cleanup', async () => {
  const activity = createActivityCoordinator();
  const saving = Promise.withResolvers();
  const device = Promise.withResolvers();
  let prepareCancelled = false;
  let saveCancelled = false;
  const release = activity.register(lease('preparing', { cancel() { prepareCancelled = true; release(); } }));
  activity.register(lease('writing', { stage: 'saving', done: saving.promise, cancel() { saveCancelled = true; } }));
  assert.equal(activity.getSnapshot().blockers.find(item => item.id === 'writing').cancellable, false);
  const shuttingDown = activity.acquireExclusive('shutdown', { drain: () => device.promise });
  assert.equal(activity.updateStage('preparing', 'saving'), false);
  assert.equal(activity.canAccept('tidBuild'), false);
  let complete = false;
  const done = shuttingDown.done.then(() => { complete = true; });
  await new Promise(setImmediate);
  assert.equal(prepareCancelled, true);
  assert.equal(saveCancelled, false);
  saving.resolve();
  await new Promise(setImmediate);
  assert.equal(complete, false);
  device.resolve();
  await done;
  assert.deepEqual(activity.getSnapshot().blockers, []);
});

test('a timed-out shutdown can return to normal while a confirmed write stays registered', async () => {
  const activity = createActivityCoordinator();
  const release = activity.register(lease('writing', { stage: 'saving' }));
  const shuttingDown = activity.acquireExclusive('shutdown', { timeoutMs: 1 });
  await assert.rejects(shuttingDown.done, /超时/);
  shuttingDown.release();
  assert.equal(activity.getSnapshot().mode, 'normal');
  assert.equal(activity.acquireExclusive('install').ok, false);
  release();
  assert.equal(activity.acquireExclusive('install').ok, true);
});
