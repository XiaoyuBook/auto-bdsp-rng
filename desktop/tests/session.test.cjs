const { test } = require('node:test');
const assert = require('node:assert/strict');
const { createSession } = require('../session.cjs');

const progress = (jobId, scanned, done = false) => ({
  type: 'static.progress', jobId, scanned, range: 10, matched: scanned, done,
});

test('new windows receive the existing latest job state and then share live events', () => {
  const session = createSession('1.2.3');
  const main = [];
  const preview = [];
  const detachMain = session.attach(message => main.push(message));
  session.publish(progress('current', 2));
  session.publish(progress('current', 4));
  const detachPreview = session.attach(message => preview.push(message));
  const snapshot = session.snapshot();
  assert.equal(snapshot.sequence, 2);
  assert.deepEqual(snapshot.events[0], { type: 'hello', version: '1.2.3', sample: false });
  assert.equal(snapshot.events[1].devices.easycon.status, 'disconnected');
  assert.deepEqual(snapshot.events.slice(2), [progress('current', 4)]);
  const complete = progress('current', 10, true);
  session.publish(complete);
  assert.deepEqual(preview, [{ sequence: 3, event: complete }]);
  assert.deepEqual(preview[0], main.at(-1));
  detachMain();
  detachPreview();
  session.publish(progress('next', 2));
  assert.equal(main.length, 3);
  assert.equal(preview.length, 1);
});

test('new windows replay the current video, overlay and script state and discard old source frames', () => {
  const session = createSession('1.2.3');
  const video = sourceId => ({
    type: 'devices',
    devices: { video: { status: 'connected', sourceId }, easycon: { status: 'connected' }, ports: [], cameras: [] },
  });
  const frame = { type: 'frame', frame: { frameId: 42, sourceId: 'video-a', sourceWidth: 640, sourceHeight: 480 } };
  const overlay = { type: 'overlay', overlay: { matchScore: 0 } };
  const running = { type: 'script.state', state: { status: 'running', file: 'input.ecs', line: 2 } };
  session.publish(video('video-a'));
  session.publish(frame);
  session.publish(overlay);
  session.publish(running);
  assert.deepEqual(session.snapshot().events.slice(1), [video('video-a'), frame, overlay, running]);
  session.publish(video('video-b'));
  assert.deepEqual(session.snapshot().events.slice(1), [video('video-b'), running]);
  session.publish({ type: 'log', entry: { source: 'script', level: 'info', text: 'finished' } });
  const [entry] = session.queryLogs({ q: 'FINISHED', sources: ['script'], limit: 8 });
  assert.equal(entry.id, 1);
  assert.ok(entry.ts > 0);
});

test('runtime startup errors are replayable and are cleared after a successful retry', () => {
  const session = createSession('1.2.3');
  session.setRuntimeError(new Error('找不到 poke-runtime.exe'));
  assert.equal(session.snapshot().events[0].runtimeError, '找不到 poke-runtime.exe');
  session.setRuntimeError(new Error('找不到 poke-runtime.exe'));
  assert.equal(session.snapshot().sequence, 1);
  session.setRuntimeError();
  assert.equal(session.snapshot().events[0].runtimeError, undefined);
  assert.equal(session.snapshot().sequence, 2);
});

const roundEvent = (type, runId, round, values = {}) => ({ type, summary: { runId, round, ...values } });

test('a fresh renderer can restore an active round, previous summaries, and confirmed stop evidence', () => {
  const session = createSession('1.2.3');
  const start = { type: 'run.started', runId: 'hunt', kind: 'hunt' };
  const manual = { type: 'capture.result', seed0: 'manual' };
  const previousRound = roundEvent('round.started', 'hunt', 1);
  const previousDone = roundEvent('round.updated', 'hunt', 1, { outcome: 'notShiny' });
  const currentRound = roundEvent('round.started', 'hunt', 2);
  const phase = { type: 'phase', runId: 'hunt', round: 2, phase: 'capture' };
  const capture = { type: 'capture.progress', runId: 'hunt', round: 2, done: 36, total: 64, mode: 'seed' };
  const olderCapture = { ...capture, round: 1 };
  const progress = { type: 'progress', progress: { runId: 'hunt', round: 2, currentAdv: 128 } };
  const entry = { type: 'timeline', item: { runId: 'hunt', round: 2, text: '候选已锁定' } };
  const stop = { type: 'run.stopping', runId: 'hunt', by: 'user' };
  const done = { type: 'run.stopped', report: { runId: 'hunt', round: 2, code: 'user' } };
  [manual, start, previousRound, previousDone, currentRound, phase, capture, olderCapture, progress, entry].forEach(session.publish);
  assert.deepEqual(session.snapshot().events.slice(2), [
    manual, start, { ...previousDone, type: 'round.started' }, currentRound, phase, capture, progress, entry,
  ]);
  session.publish(stop);
  session.publish(done);
  session.publish(progress);
  assert.deepEqual(session.snapshot().events.slice(2), [
    manual, start, { ...previousDone, type: 'round.started' }, currentRound, phase, capture, entry, stop, done,
  ]);

  const next = { type: 'run.started', runId: 'tid', kind: 'tid' };
  session.publish(next);
  session.publish(capture);
  session.publish(done);
  assert.deepEqual(session.snapshot().events.slice(2), [manual, next]);
});

test('replays TID rows and latest naming outcome after progress is cleared', () => {
  const session = createSession('1.2.3');
  const runId = 'tid';
  const round = 1;
  const start = { type: 'run.started', runId, kind: 'tid' };
  const summary = roundEvent('round.started', runId, round);
  const capture = { type: 'capture.progress', runId, round, done: 64, total: 64, mode: 'tid' };
  const waiting = { type: 'phase', runId, round, phase: 'waitTrigger' };
  const matches = { type: 'tid.rows', runId, round, matches: 1 };
  const progress = { type: 'progress', progress: { runId, round, currentAdv: 100 } };
  const clear = { type: 'progress.clear', runId };
  const result = { type: 'naming.result', result: { runId, round, status: 'missed' } };
  const done = { type: 'run.stopped', report: { runId, round, code: 'missedTrigger' } };
  [start, summary, capture, matches, waiting, progress, clear, result, done].forEach(session.publish);
  assert.deepEqual(session.snapshot().events.slice(2), [start, summary, matches, waiting, result, done]);
});
