const assert = require('node:assert/strict');
const { test } = require('node:test');
const { createSession } = require('../session.cjs');

const prepare = { type: 'run.preparing', runId: 'r4', kind: 'hunt', startedAt: 12,
  deviceGeneration: { videoGeneration: 4, controllerGeneration: 5 } };

test('replays preparation or an immediate stop, activities and disk log settings', () => {
  const session = createSession('0.2.0');
  const activity = { type: 'app.activity', activity: { busy: true, mode: 'normal', blockers: [] } };
  const settings = { type: 'logs.settings', settings: { autoSave: true, retentionWarning: '被占用' } };
  session.publish(prepare);
  session.publish(activity);
  session.publish(settings);
  assert.deepEqual(session.snapshot().events.slice(2), [activity, settings, prepare]);
  const report = { type: 'run.stopped', report: { runId: prepare.runId, round: 0, outcome: 'deviceLost',
    controllerNeutral: { status: 'unconfirmed', evidence: 'serialWrite' }, inputsStopped: true,
    candidateRefs: [{ snapshotId: 'first', rowId: 'row' }] } };
  session.publish(report);
  assert.deepEqual(session.snapshot().events.slice(-2), [prepare, report]);
});

test('replay follows the current search and clears the prior lock and locked Adv', () => {
  const session = createSession('0.2.0');
  const runId = prepare.runId;
  session.publish(prepare);
  session.publish({ ...prepare, type: 'run.started' });
  session.publish({ type: 'round.started', summary: { runId, round: 1, lockedAdv: 420, snapshotId: 'first' } });
  session.publish({ type: 'search.snapshot', snapshot: { snapshotId: 'first', runId, round: 1, lockedAdv: 420 } });
  session.publish({ type: 'target.locked', runId, round: 1, candidate: { id: 'first-lock', adv: 420 } });
  const cleared = { type: 'target.cleared', runId, round: 1 };
  session.publish(cleared);
  const current = { type: 'search.snapshot', snapshot: { snapshotId: 'refilter', parentSnapshotId: 'first', runId, round: 1 } };
  session.publish(current);
  const replay = session.snapshot().events;
  assert.ok(replay.includes(cleared));
  assert.ok(replay.includes(current));
  assert.equal(replay.some(entry => entry.type === 'target.locked'), false);
  assert.equal(replay.find(entry => entry.type === 'round.started').summary.lockedAdv, undefined);
});


test('replay preserves current work while dropping cleared history and old timeline entries', () => {
  const session = createSession('0.1.0');
  const runId = 'active';
  const publish = session.publish;
  const round = number => ({ type: 'round.started', summary: { runId, round: number } });
  const timeline = text => ({ type: 'timeline', item: { runId, round: 2, text } });
  const progress = { type: 'progress', progress: { runId, round: 2, currentAdv: 80 } };
  const activeLock = { type: 'target.locked', runId, round: 2, candidate: { id: 'current' } };
  const disabled = { type: 'controller.keyboard', state: { enabled: false, available: true } };
  publish({ type: 'controller.keyboard', state: { enabled: true, available: true } });
  publish(disabled);
  publish({ type: 'run.started', runId, kind: 'hunt' });
  for (const event of [round(1), round(2), timeline('before clear'), activeLock, progress]) publish(event);
  session.clearRecords('another-run');
  assert.equal(session.snapshot().events.filter(event => event.type === 'round.started').length, 2);
  session.clearRecords(runId);
  const marker = { type: 'records.cleared', runId, throughRound: 2 };
  publish(round(2));
  publish(timeline('after clear'));
  assert.deepEqual(session.snapshot().events.slice(2), [disabled, { type: 'run.started', runId, kind: 'hunt' },
    round(2), activeLock, progress, marker, timeline('after clear')]);
  publish(round(3));
  assert.deepEqual(session.snapshot().events.filter(event => event.type === 'round.started' || event.type === 'records.cleared'),
    [round(3), marker]);
});
