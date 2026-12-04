const assert = require('node:assert/strict');
const { test } = require('node:test');
const { createHuntEvents } = require('../src/hunt-events.cjs');
const { createHuntSearch } = require('../src/hunt-search.cjs');
const { createCandidateArchive } = require('../src/candidate-archive.cjs');
const { createRecordsLogs } = require('../src/records-logs-service.cjs');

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

for (const [kind, values, guarded] of [
  ['star', [1], true], ['square', [2], true], ['ordinary', [0], false], ['multiple', [2, 1], false],
]) {
  test(`clearing active history preserves reverse decisions for ${kind}`, async () => {
    const runId = 'run';
    const clipboard = [];
    const records = createRecordsLogs({ writeClipboard: text => clipboard.push(text),
      showSaveDialog: () => assert.fail('removed records opened a save dialog') });
    const handler = createHuntEvents({ runId, kind: 'hunt', config, frozen: { delay: 50 },
      candidateArchive: records.getCandidateArchive(), emit: records.onEvent });
    const history = (name, ...args) => handler.onEvent({ event: 'history', name, args });
    const progress = value => handler.onEvent({ event: 'progress', progress: value });
    const begin = (round, advances, pid) => {
      history('cycle_start', round);
      return search(round, advances, pid, 'initial');
    };
    const search = (round, advances, pid, mode) => {
      history('search.begin', { searchId: advances, seedEpoch: 1, mode });
      const target = row(advances, { pid });
      const { snapshotId, start } = handler.recordSearchBatch([target], 'sync', { searchId: advances });
      return { round, searchId: advances, target, snapshotId, start };
    };
    const lock = ({ round, searchId, target, snapshotId, start }) => {
      const snapshotRowId = `${snapshotId}/${searchId}:387:sync:${target.pid}:${target.ec}:${start}`;
      history('search.batch', { searchId, start, mask: '1' });
      history('search.finish', { searchId, status: 'completed', lockedRowId: snapshotRowId });
      progress({ loop_index: round, locked_target: { state: { ...target, snapshotRowId }, sync_source: 'sync' } });
    };
    records.onEvent({ type: 'run.started', runId });
    const first = begin(1, 100, 'AABBCC11');
    lock(first);
    const current = begin(2, 200, 'AABBCC22');
    // Exercise both a search whose lock is already selected and one still receiving pages.
    const lockedBeforeClear = kind === 'square' || kind === 'star';
    if (lockedBeforeClear) lock(current);
    assert.deepEqual((await records.request('records.rounds')).map(entry => entry.round), [2, 1]);
    assert.equal((await records.request('records.snapshots')).length, 2);
    assert.equal((await records.request('records.candidates', { runId, ...current })).rows[0].pid, 'AABBCC22');
    const matches = values.map((shiny, i) => ({ ...current.target, advances: 200 + i, shiny }));
    if (kind === 'star') history('reverse_result', matches, [50]);
    assert.deepEqual(await records.request('records.clear'), { cleared: 2 });
    assert.deepEqual(await records.request('records.rounds'), []);
    assert.deepEqual(await records.request('records.snapshots'), []);
    for (const { round, snapshotId } of [first, current]) {
      const scope = { runId, round, snapshotId };
      assert.deepEqual(await records.request('records.candidates', scope), { total: 0, rows: [] });
      assert.deepEqual(await records.request('records.copy', scope), { rows: 0 });
      assert.deepEqual(await records.request('records.export', scope), { rows: 0 });
    }
    if (!lockedBeforeClear) lock(current);
    if (kind !== 'star') history('reverse_result', matches, [50]);
    if (guarded) {
      progress({ reverse_unique_shiny: matches[0], result_kind: 'shiny' });
      const report = handler.report({ status: 'completed', inputsStopped: true });
      records.onEvent({ type: 'run.stopped', report });
      assert.equal(report.code, 'reverseGuard');
      assert.equal(report.inputsStopped, true);
      assert.match(report.evidence[0].value, kind === 'star' ? /\u661f\u95ea/ : /\u65b9\u95ea/);
      assert.equal(report.candidateRefs, undefined);
      assert.deepEqual(report.candidateIds, []);
      assert.deepEqual(report.suggestions, []);
      assert.equal(await records.request('records.stopReport', { runId, round: 2 }), null);
    } else {
      const refilter = search(2, 250, 'AABBCC25', 'refilter');
      lock(refilter);
      assert.deepEqual(await records.request('records.snapshots'), []);
      const next = begin(3, 300, 'AABBCC33');
      lock(next);
      const report = handler.report({ status: 'completed' });
      records.onEvent({ type: 'run.stopped', report });
      assert.equal(report.code, 'completed');
      assert.deepEqual((await records.request('records.rounds')).map(entry => entry.round), [3]);
      assert.deepEqual((await records.request('records.snapshots')).map(entry => entry.snapshotId), [next.snapshotId]);
      assert.equal((await records.request('records.candidates', { runId, round: 3 })).rows[0].pid, 'AABBCC33');
      assert.deepEqual(await records.request('records.copy', { runId }), { rows: 1 });
      assert.match(clipboard[0], /AABBCC33/);
      assert.doesNotMatch(clipboard[0], /AABBCC11|AABBCC22|AABBCC25/);
    }
    assert.deepEqual(await records.request('records.reverseEvidence', current), []);
  });
}
