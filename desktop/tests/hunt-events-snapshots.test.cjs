const assert = require('node:assert/strict');
const { test } = require('node:test');
const { createHuntEvents } = require('../src/hunt-events.cjs');
const { createHuntSearch } = require('../src/hunt-search.cjs');
const { createCandidateArchive } = require('../src/candidate-archive.cjs');

const config = { target: { species: 387, groups: [{}] }, shinyThresholdSec: 0 };
const row = (advances, changes = {}) => ({ advances, ec: 'ABCDEF00', pid: 'AABBCCDD',
  shiny: 0, nature: 0, gender: 0, ability: 0, characteristic: 0, ivs: [1, 2, 3, 4, 5, 6], ...changes });
const seed1 = { pair: ['1111111111111111', '2222222222222222'] };
const seed2 = { pair: ['3333333333333333', '4444444444444444'] };

function setup() {
  const archive = createCandidateArchive();
  const events = [];
  const handler = createHuntEvents({ runId: 'run', kind: 'hunt', config, frozen: { delay: 50 }, candidateArchive: archive,
    emit: event => events.push(event), setCandidates: () => assert.fail('archive must own all candidate rows') });
  const history = (name, ...args) => handler.onEvent({ event: 'history', name, args });
  const progress = value => handler.onEvent({ event: 'progress', progress: { loop_index: 1, ...value } });
  const search = createHuntSearch({ config, profile: { version: 'BD', tid: 123, sid: 456 },
    nativeConfig: { parameters: { max_advances: 8195 } },
    client: { call: async (_method, { initialAdvances, lead, seed0 }) => [row(initialAdvances + 1,
      { nature: lead === 255 ? 0 : lead, pid: seed0 === seed1.pair[0] ? 'AABBCCDD' : 'DEADBEEF' })] } });
  const batch = (searchId, seed, batchStart, lead) => search({ searchId, seed, batchStart, lead }, new AbortController().signal, handler.recordSearchBatch);
  history('cycle_start', 1);
  return { archive, events, handler, history, progress, batch };
}

test('same-search pages, refilter and captured seed have separate archival scope and locks', async () => {
  const { archive, events, handler, history, progress, batch } = setup();
  history('seed_captured', seed1.pair.join(' '), 0, 0);
  history('search.begin', { searchId: 1, seedEpoch: 1, mode: 'initial' });
  const first = await batch(1, seed1, 0, 255);
  const later = await batch(1, seed1, 4096, 255);
  const synced = await batch(1, seed1, 0, 1);
  assert.deepEqual([first.archiveStart, later.archiveStart, synced.archiveStart], [0, 1, 2]);
  for (const [start, mask] of [[0, '0'], [1, '1'], [2, '1']]) history('search.batch', { searchId: 1, start, mask });
  history('search.finish', { searchId: 1, status: 'completed', lockedRowId: synced.rows[0].snapshotRowId });
  progress({ locked_target: { state: synced.rows[0], sync_source: 'sync' } });
  const [old] = archive.list({ runId: 'run', round: 1 });
  assert.deepEqual([old.rawCount, old.reachableCount, old.lockedAdv], [3, 2, 1]);
  history('target_missed', 1, 20);
  assert.equal(events.at(-1).type, 'target.cleared');
  history('search.begin', { searchId: 2, seedEpoch: 1, mode: 'refilter', parentSearchId: 1 });
  const stale = await batch(1, seed1, 0, 255);
  assert.equal(stale.archiveStart, undefined);
  await batch(2, seed1, 0, 255);
  history('search.finish', { searchId: 2, status: 'noCandidate' });
  history('seed_captured', seed2.pair.join(' '), 100, 0);
  history('search.begin', { searchId: 3, seedEpoch: 2, mode: 'reseed', parentSearchId: 2 });
  await batch(3, seed2, 0, 255);
  handler.report({ status: 'stopped' });
  const snapshots = archive.list({ runId: 'run', round: 1 });
  assert.deepEqual(snapshots.map(item => [item.kind, item.status, item.rawCount, item.seed.seed0]), [
    ['initial', 'completed', 3, seed1.pair[0]], ['refilter', 'noCandidate', 1, seed1.pair[0]], ['reseed', 'cancelled', 1, seed2.pair[0]],
  ]);
  assert.equal(snapshots[1].parentSnapshotId, old.snapshotId);
  assert.equal(snapshots[2].parentSnapshotId, snapshots[1].snapshotId);
  const initialRows = await archive.page({ snapshotId: old.snapshotId });
  const newRows = await archive.page({ snapshotId: snapshots[2].snapshotId });
  assert.equal(initialRows.rows[0].pid, 'AABBCCDD');
  assert.equal(newRows.rows[0].pid, 'DEADBEEF');
});

test('unique shiny reverse report points at evidence and preserves the raw hit', async () => {
  const { archive, handler, history, progress, batch } = setup();
  history('search.begin', { searchId: 1, seedEpoch: 1, mode: 'initial' });
  const page = await batch(1, seed1, 0, 255);
  const original = page.rows[0];
  history('search.batch', { searchId: 1, start: 0, mask: '1' });
  history('search.finish', { searchId: 1, status: 'completed', lockedRowId: original.snapshotRowId });
  progress({ locked_target: { state: original, sync_source: 'no_sync' } });
  const shiny = { ...original, shiny: 2, reverseSpecies: 'Chimchar' };
  history('reverse_result', [shiny], [50]);
  progress({ reverse_unique_shiny: shiny, result_kind: 'shiny' });
  const report = handler.report({ status: 'completed' });
  assert.equal(report.code, 'reverseGuard');
  const [ref] = report.candidateRefs;
  const records = archive.evidence({ snapshotId: ref.snapshotId });
  assert.equal(records.length, 1);
  assert.deepEqual(records[0].delays, [50]);
  assert.equal(records[0].shinyGuardTriggered, true);
  assert.equal((await archive.page(ref)).rows[0].shiny, 'square');
  assert.equal((await archive.page({ snapshotId: ref.snapshotId })).rows[0].shiny, 'none');
});
