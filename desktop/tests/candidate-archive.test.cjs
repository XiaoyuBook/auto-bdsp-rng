const { test } = require('node:test');
const assert = require('node:assert/strict');
const { performance } = require('node:perf_hooks');
const { createCandidateArchive } = require('../src/candidate-archive.cjs');

function begin(archive, snapshotId, runId = 'started', patch = {}) {
  archive.begin({ runId, round: 1, snapshotId, searchId: snapshotId, seedEpoch: 1, kind: 'initial', createdAt: 123, ...patch });
}

function row(adv, changes = {}) {
  return { adv, species: 387, pid: 'DEADBEEF', ec: '00ABCD00', ivs: [31, 2, 3, 4, 5, 6],
    matchedGroups: [0, 2], nature: '勤奋', shiny: 'none', gender: 'genderless', ability: 1, ...changes };
}

test('pages and locates stable raw candidates with marks, locks and separate reverse evidence', async () => {
  const archive = createCandidateArchive();
  begin(archive, 'first');
  assert.equal(archive.append('first', [row(4), row(12, { pid: '12345678' })]), 0);
  assert.equal(archive.append('first', [row(4, { syncSource: 'sync' }), row(4, { species: 390 })]), 2);
  archive.markReachable('first', 0, '01');
  archive.markReachable('first', 2, '11');
  const result = await archive.page({ snapshotId: 'first', offset: 1, limit: 2 });
  assert.equal(result.total, 4);
  assert.deepEqual(result.rows.map(item => [item.adv, item.species, item.source]), [[4, 387, 'sync'], [4, 390, 'normal']]);
  const locked = result.rows[0];
  archive.finish('first', { lockedRowId: locked.rowId });
  const page = await archive.page({ snapshotId: 'first', q: '0xdeadbeef', offset: 1, limit: 1 });
  assert.equal(page.total, 3);
  assert.deepEqual(page.rows[0].tags, ['synced', 'locked']);
  assert.equal((await archive.page({ snapshotId: 'first', rowId: locked.rowId })).foundIndex, 1);
  const evidence = archive.addEvidence('first', { matchKind: 'unique', shinyGuardTriggered: true, rows: [row(4, { shiny: 'star' })] });
  assert.notEqual(evidence.rows[0].rowId, locked.rowId);
  const located = await archive.page({ snapshotId: 'first', rowId: evidence.rows[0].rowId });
  assert.equal(located.evidenceId, evidence.evidenceId);
  assert.deepEqual(located.rows[0].tags, ['matched', 'unique']);
  assert.equal((await archive.page({ snapshotId: 'first', rowId: locked.rowId })).rows[0].shiny, 'none');
  begin(archive, 'retry', 'started', { kind: 'reseed', parentSnapshotId: 'first', seedEpoch: 2 });
  archive.append('retry', [row(4)]);
  assert.notEqual((await archive.page({ snapshotId: 'retry' })).rows[0].rowId,
    (await archive.page({ snapshotId: 'first' })).rows[0].rowId);
});

test('clearing aborts preparing transfers while saving keeps a fixed generation pinned', async () => {
  const archive = createCandidateArchive();
  begin(archive, 'earlier', 'stopped');
  archive.append('earlier', [row(1), row(2)]);
  const prep = archive.pin({ snapshotId: 'earlier' });
  const saving = archive.pin({ snapshotId: 'earlier' });
  saving.startSaving();
  archive.markReachable('earlier', 0, '11');
  archive.append('earlier', [row(3)]);
  archive.finish('earlier');
  const active = archive.beginActive({ runId: 'started', round: 2, snapshotId: 'active' });
  active.append([row(4)]);
  const rowId = (await archive.page({ snapshotId: 'active' })).rows[0].rowId;
  begin(archive, 'active-old-search');
  archive.finish('active-old-search');
  assert.equal(archive.clear(), 3);
  assert.equal(active.append([row(5)]), 1);
  assert.equal(active.markReachable(0, '11').reachableCount, 2);
  assert.equal(active.finish({ lockedRowId: rowId }).lockedAdv, 4);
  assert.equal(active.addEvidence({ matchKind: 'unique', rows: [row(4, { shiny: 'star' })] }).rows[0].shiny, 'star');
  assert.deepEqual(await archive.page({ snapshotId: 'active' }), { total: 0, rows: [] });
  assert.deepEqual(archive.evidence({ snapshotId: 'active' }), []);
  assert.equal(archive.get('earlier'), undefined);
  assert.equal(prep.signal.aborted, true);
  assert.equal(saving.signal.aborted, false);
  assert.throws(() => prep.startSaving(), { name: 'AbortError' });
  assert.deepEqual([...saving.snapshots[0].rows()].map(item => [item.adv, item.reachable]), [[1, false], [2, false]]);
  assert.deepEqual(archive.list(), []);
  prep.release();
  saving.release();
});

test('benchmark stores more than 200,000 rows in packed blocks and yields during full search', async t => {
  const archive = createCandidateArchive();
  begin(archive, 'wide');
  global.gc?.();
  const before = process.memoryUsage();
  const total = 200_001;
  for (let start = 0; start < total; start += 4096) {
    const count = Math.min(4096, total - start);
    archive.append('wide', Array.from({ length: count }, (_, index) => row(start + index)));
    archive.markReachable('wide', start, '1'.repeat(count));
  }
  archive.finish('wide');
  global.gc?.();
  const after = process.memoryUsage();
  const page = await archive.page({ snapshotId: 'wide', offset: 199_999, limit: 5 });
  assert.deepEqual(page.rows.map(item => item.adv), [199_999, 200_000]);
  assert.equal(page.meta.reachableCount, total);
  assert.ok(after.arrayBuffers - before.arrayBuffers < 8 * 1024 * 1024);
  const controller = new AbortController();
  const stoppingAt = performance.now();
  const cancelled = archive.page({ snapshotId: 'wide', q: 'deadbeef', signal: controller.signal });
  controller.abort();
  await assert.rejects(cancelled, { name: 'AbortError' });
  const stopMs = (performance.now() - stoppingAt).toFixed(2);
  const startedAt = performance.now();
  const searching = archive.page({ snapshotId: 'wide', q: 'deadbeef' });
  assert.equal(archive.clear(), 1);
  assert.equal((await searching).total, 0);
  const mb = x => (x / 1024 ** 2).toFixed(2);
  t.diagnostic(`rows=${total} RSS delta ${mb(after.rss - before.rss)} MiB, heap delta ${mb(after.heapUsed - before.heapUsed)} MiB, packed delta ${mb(after.arrayBuffers - before.arrayBuffers)} MiB, search stop ${stopMs} ms, clear/search response ${(performance.now() - startedAt).toFixed(2)} ms`);
});
