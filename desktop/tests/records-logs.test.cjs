const assert = require('node:assert/strict');
const fs = require('node:fs/promises');
const path = require('node:path');
const { test } = require('node:test');
const { createSession } = require('../session.cjs');
const { createRecordsLogs } = require('../src/records-logs-service.cjs');

const directory = path.join(__dirname, '..', '.test-output');

async function temporaryDirectory(t) {
  await fs.mkdir(directory, { recursive: true });
  const root = await fs.mkdtemp(path.join(directory, 'records-'));
  t.after(() => fs.rm(root, { recursive: true, force: true }));
  return root;
}

function fixture(options = {}) {
  const session = createSession('0.1.0');
  const service = createRecordsLogs({ queryLogs: session.queryLogs, clock: () => 42, ...options });
  return { service, emit(event) { service.onEvent(event); session.publish(event); } };
}

function round(runId = 'hunt:1', number = 1) {
  return { runId, round: number, startedAt: number, kind: 'hunt', outcome: 'running',
    frozen: { delay: 15, strategy: 'fixed' }, candidateCount: 0, warnings: [], researchCount: 0 };
}

function log(emit, text, level = 'info', runId, number, source = 'hunt') {
  emit({ type: 'log', entry: { source, text, level, runId, round: number, ts: 0 } });
}

test('round archives isolate runs, snapshot candidates and resolve an evidence ID outside the current page', async () => {
  const { service, emit } = fixture();
  const first = round();
  const later = round(first.runId, 2);
  const other = round('tid');
  emit({ type: 'round.started', summary: first });
  emit({ type: 'round.started', summary: later });
  emit({ type: 'round.started', summary: other });
  first.frozen.delay = 99;
  const candidates = [
    { id: 'a', adv: 100, shiny: 'no' },
    { id: 'b', adv: 110, shiny: 'star', ivs: [1, 2, 3, 4, 5, 6] },
  ];
  service.setCandidates({ ...later, rows: candidates });
  candidates[1].ivs[0] = 30;
  emit({ type: 'target.locked', ...later, candidate: { ...candidates[0], tags: ['locked'] } });
  const item = { id: 1, ts: 2, ...later, phase: 'reverse', kind: 'warn', text: '唯一闪', data: { adv: 110 } };
  emit({ type: 'timeline', item });
  item.data.adv = 0;
  emit({ type: 'round.updated', summary: { ...later, candidateCount: 2 } });
  const report = { runId: later.runId, round: later.round, phase: 'reverse', code: 'reverseGuard',
    title: '唯一闪保护', detail: '候选为星闪', candidateIds: ['b'], evidence: [], suggestions: [] };
  emit({ type: 'run.stopped', report });
  report.candidateIds.length = 0;

  const all = await service.request('records.rounds', { runId: first.runId });
  assert.deepEqual(all.map(row => row.round), [2, 1]);
  assert.equal(all[0].endedAt, 42);
  assert.equal(all[0].outcome, 'reverseGuard');
  assert.equal(all[0].candidateCount, 2);
  assert.equal(all[1].frozen.delay, 15);
  assert.deepEqual(await service.request('records.candidates', { ...later, limit: 1, offset: 0 }),
    { total: 2, rows: [{ ...candidates[0], tags: ['locked'] }] });
  const proof = await service.request('records.candidates', { ...later, limit: 1, candidateId: 'b' });
  assert.equal(proof.foundIndex, 1);
  assert.equal(proof.rows[0].ivs[0], 1);
  proof.rows[0].ivs[0] = 0;
  assert.equal((await service.request('records.candidates', { ...later, offset: 1 })).rows[0].ivs[0], 1);
  assert.deepEqual(await service.request('records.candidates', { ...later, limit: 0 }), { total: 2, rows: [] });
  assert.deepEqual(await service.request('records.candidates', { ...later, candidateId: 'missing' }), { total: 2, rows: [] });
  assert.deepEqual(await service.request('records.candidates', other), { total: 0, rows: [] });
  assert.equal((await service.request('records.timeline', later))[0].data.adv, 110);
  assert.deepEqual((await service.request('records.stopReport', later)).candidateIds, ['b']);
  assert.equal(await service.request('records.stopReport', first), null);
});

test('the stop report preserves the exact reason and the round records its outcome', async () => {
  const { service, emit } = fixture();
  const cases = [
    ['user', 'running', 'stopped'], ['deviceLost', 'running', 'stopped'], ['scriptError', 'running', 'stopped'],
    ['missedTrigger', 'running', 'missed'], ['reverseGuard', 'running', 'reverseGuard'],
    ['completed', 'named', 'named'], ['shinyFound', 'running', 'shiny'],
  ];
  for (const [index, [code, before, after]] of cases.entries()) {
    const summary = { ...round('many-stops', index + 1), outcome: before };
    const report = { runId: summary.runId, round: summary.round, code };
    emit({ type: 'round.started', summary });
    emit({ type: 'run.stopped', report });
    emit({ type: 'round.updated', summary: { ...summary, outcome: 'running' } });
    assert.equal((await service.request('records.stopReport', summary)).code, code);
    assert.equal((await service.request('records.rounds'))[0].outcome, after);
  }
});

test('clear only deletes round records and later updates for removed rounds stay removed', async () => {
  const { service, emit } = fixture();
  const first = round();
  const other = round('tid');
  emit({ type: 'round.started', summary: first });
  emit({ type: 'round.started', summary: other });
  service.setCandidates({ ...first, rows: [{ id: 'old' }] });
  log(emit, 'retained log', 'warn', first.runId, first.round);
  assert.deepEqual(await service.request('records.clear', { runId: first.runId }), { cleared: 1 });
  emit({ type: 'round.updated', summary: first });
  emit({ type: 'timeline', item: { ...first, text: 'late update' } });
  emit({ type: 'run.stopped', report: { ...first, code: 'user' } });
  emit({ type: 'round.started', summary: round(first.runId, 2) });
  assert.equal((await service.request('records.rounds')).length, 2);
  assert.deepEqual(await service.request('records.candidates', first), { total: 0, rows: [] });
  assert.deepEqual(await service.request('records.timeline', first), []);
  assert.equal(await service.request('records.stopReport', first), null);
  assert.deepEqual(await service.request('records.clear', {}), { cleared: 2 });
  assert.equal((await service.request('logs.query', first)).length, 1);
});

test('clearing retains every round of an active run through stopping until a terminal event', async () => {
  const { service, emit } = fixture();
  const active = round('active');
  const current = round(active.runId, 2);
  const finished = round('finished');
  for (const first of [active, finished]) {
    emit({ type: 'run.started', runId: first.runId });
    emit({ type: 'round.started', summary: first });
  }
  emit({ type: 'round.updated', summary: { ...active, outcome: 'notShiny' } });
  emit({ type: 'round.started', summary: current });
  emit({ type: 'timeline', item: { ...active, text: 'first-round evidence' } });
  service.setCandidates({ ...active, rows: [{ id: 'candidate' }] });
  emit({ type: 'run.stopped', report: { ...finished, code: 'completed' } });
  emit({ type: 'run.stopping', runId: active.runId, by: 'user' });

  assert.deepEqual(await service.request('records.clear', { runId: active.runId }), { cleared: 0 });
  assert.deepEqual(await service.request('records.clear'), { cleared: 1 });
  assert.deepEqual((await service.request('records.rounds')).map(row => [row.runId, row.round, row.outcome]), [
    [active.runId, 2, 'running'], [active.runId, 1, 'notShiny'],
  ]);
  assert.deepEqual(await service.request('records.candidates', active), { total: 1, rows: [{ id: 'candidate' }] });
  assert.equal((await service.request('records.timeline', active))[0].text, 'first-round evidence');

  emit({ type: 'run.stopped', report: { ...current, code: 'user' } });
  assert.equal((await service.request('records.stopReport', current)).code, 'user');
  assert.deepEqual(await service.request('records.clear', { runId: active.runId }), { cleared: 2 });
  assert.deepEqual(await service.request('records.rounds'), []);
});

test('logs query applies source, level, run, round and case-insensitive text filters to the same entries', async () => {
  const { service, emit } = fixture();
  log(emit, 'NEEDLE warning', 'warn', 'hunt', 1);
  log(emit, 'Needle error', 'error', 'hunt', 1);
  log(emit, 'Needle debug', 'debug', 'hunt', 1);
  log(emit, 'unrelated', 'error', 'hunt', 1);
  log(emit, 'Needle round 2', 'warn', 'hunt', 2);
  log(emit, 'Needle other run', 'error', 'other', 1);
  log(emit, 'Needle other source', 'warn', 'hunt', 1, 'app');
  const filters = { runId: 'hunt', round: 1, sources: ['hunt'], minLevel: 'warn', q: 'needle' };
  const query = limit => service.request('logs.query', { ...filters, limit });
  assert.deepEqual((await query(999)).map(row => row.text), ['NEEDLE warning', 'Needle error']);
  assert.deepEqual((await query(1)).map(row => row.id), [2]);
  assert.deepEqual(await query(0), []);
});

test('native export snapshots the filtered scope and atomically replaces a confirmed destination', async t => {
  const root = await temporaryDirectory(t);
  const target = path.join(root, 'existing.txt');
  const defaultFolder = path.join(root, 'logs');
  await fs.writeFile(target, 'old data');
  const parent = {};
  const { service, emit } = fixture({ logDirectory: defaultFolder, showSaveDialog: async (owner, options) => {
    assert.equal(owner, parent);
    assert.equal(options.defaultPath, path.join(defaultFolder, '日志_hunt.txt'));
    log(emit, 'too late', 'warn', 'hunt', 1);
    return { filePath: target, canceled: false };
  } });
  log(emit, '中文警告', 'warn', 'hunt', 1);
  log(emit, 'other round', 'warn', 'hunt', 2);
  log(emit, 'below export threshold', 'info', 'hunt', 1);
  assert.deepEqual(await service.request('logs.export', { runId: 'hunt', round: 1, minLevel: 'warn' }, parent),
    { path: target, rows: 1 });
  assert.equal(await fs.readFile(target, 'utf8'), '1970-01-01T00:00:00.000Z [WARN] [hunt] [hunt #1] 中文警告\r\n');
  assert.deepEqual(await fs.readdir(root), ['existing.txt', 'logs']);
});

test('export cancellation, write failure and replace failure preserve the old file', async t => {
  const root = await temporaryDirectory(t);
  const target = path.join(root, 'existing.txt');
  await fs.writeFile(target, 'old data');
  const cancelled = fixture({ showSaveDialog: async () => ({ canceled: true, filePath: target }) });
  assert.deepEqual(await cancelled.service.request('logs.export', {}), { cancelled: true });
  for (const operation of ['writeFile', 'rename']) {
    const simulated = { ...fs };
    const fail = async () => { throw new Error(`simulated ${operation} fault`); };
    if (operation === 'writeFile') {
      simulated.open = async (...args) => {
        const handle = await fs.open(...args);
        handle.writeFile = fail;
        return handle;
      };
    } else {
      simulated.rename = fail;
    }
    const { service } = fixture({ fileSystem: simulated, showSaveDialog: async () => ({ filePath: target }) });
    await assert.rejects(service.request('logs.export', {}), new RegExp(`simulated ${operation} fault`));
    assert.equal(await fs.readFile(target, 'utf8'), 'old data');
    assert.deepEqual(await fs.readdir(root), ['existing.txt']);
  }
});
