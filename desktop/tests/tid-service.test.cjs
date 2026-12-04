const assert = require('node:assert/strict');
const { test } = require('node:test');
const { mkdtemp, readFile, writeFile, readdir, rm } = require('node:fs/promises');
const { tmpdir } = require('node:os');
const path = require('node:path');
const { createTidService, formatDisplayTid, generateRows } = require('../src/tid-service.cjs');
const { createActivityCoordinator } = require('../src/activity-coordinator.cjs');
const { createRecordsLogs } = require('../src/records-logs-service.cjs');
const { createSession } = require('../session.cjs');

const seed = { seed0: '1111111122222222', seed1: '3333333344444444', adv: 0 };
// Fixed oracle from Python generate_ids and predict_tid_elapsed_seconds for this Seed.
const earlier = { adv: 4, tid: 3684, sid: 23965, tsv: 1343, display: 573924, elapsedMs: 29932.06809903003 };
const leadingZero = { adv: 13, tid: 43253, sid: 53223, tsv: 1649, display: 65781 };
const frame2At = 14962.660903055777;

function deferred() {
  let resolve;
  const promise = new Promise(ok => { resolve = ok; });
  return { promise, resolve };
}

function end(service, extra) {
  return service.request('tid.start', { config: config(extra) });
}

function config(extra = {}) {
  return {
    targets: [leadingZero.display, earlier.display], seedConfigId: 'config_munchlax.json', range: 13, delay: 2,
    start: 'capture', loop: { kind: 'once' }, scripts: { seed: 'seed.ecs', naming: 'name.ecs' }, ...extra,
  };
}

function makeHarness(options = {}) {
  let now = 100;
  let locked = false;
  let captureCount = 0;
  const events = [];
  const calls = [];
  const stopped = deferred();
  const sleeping = deferred();
  const firstAction = deferred();
  const clock = {
    now: () => now,
    wallNow: () => 1_700_000_000_000 + now,
    sleep(ms, signal) {
      sleeping.resolve();
      if (options.holdSleep) return new Promise((_resolve, reject) => {
        signal.addEventListener('abort', () => reject(signal.reason), { once: true });
      });
      signal.throwIfAborted();
      now += ms + (options.sleepLag ?? 0);
    },
  };
  const advance = ms => { now += ms; };
  const adapter = {
    emit: event => {
      if (event.type === 'run.stopped') {
        assert.equal(locked, false);
        stopped.resolve(event.report);
      }
      events.push(event);
      options.onEvent?.(event);
    },
    clock,
    acquireRun: (id, kind) => {
      assert.equal(locked, false);
      assert.equal(kind, 'tid');
      assert.equal(typeof id, 'string');
      locked = true;
      return () => { locked = false; };
    },
    checkVideo: () => true,
    checkEasyCon: () => true,
    getSeedConfig: async () => ({ kind: 'tid', templateUrl: 'data:image/png;base64,AA', roi: { w: 64, h: 64 }, threshold: 0.7 }),
    getScript: async () => ({ text: 'A 100\n' }),
    async runScript(path, args) {
      if (args.kind === 'naming') {
        advance(options.prepareLag ?? 0);
        args.beforeStart();
        advance(options.firstInputLag ?? 0);
      }
      args.beforeStart();
      args.signal.throwIfAborted();
      calls.push({ path, kind: args.kind, runId: args.runId, round: args.round, at: now });
      if (args.kind === 'naming') {
        firstAction.resolve();
        if (options.holdNaming) await options.holdNaming(args);
      }
    },
    captureSeed: async (id, args) => {
      calls.push({ id, kind: 'capture', runId: args.runId, round: args.round, at: now });
      args.onProgress(64);
      if (options.capture) return options.capture(++captureCount, args, now, advance);
      return { ...seed, measuredAt: now };
    },
    searchRows: async (seed, config, args) => {
      const rows = await generateRows(seed, config, args);
      advance(options.searchLag ?? 0);
      return rows;
    },
    ...options.adapter,
  };
  const service = createTidService(adapter);
  return { service, events, calls, advance, sleeping, firstAction, stopped: stopped.promise };
}

function eventList(events, type, container = undefined) {
  return events.filter(event => event.type === type).map(event => container ? event[container] : event);
}

function closeTo(actual, expected) {
  assert.ok(Math.abs(actual - expected) < 0.00001, `${actual} should equal ${expected}`);
}

test('target pool accepts six-digit strings, removes duplicates, and displays leading zeros', async () => {
  let persisted;
  const { service } = makeHarness({ adapter: {
    loadConfig: () => config({ targets: ['000001', '999999'] }),
    persistConfig: saved => { persisted = saved; },
  } });
  assert.deepEqual((await service.request('tid.getConfig')).targets, [1, 999999]);
  await service.request('tid.saveConfig', { config: config({ targets: [65781, '065781', 0, '000001'] }) });
  const saved = await service.request('tid.getConfig');
  assert.deepEqual(saved.targets, [65781, 0, 1]);
  assert.deepEqual(persisted.targets.map(formatDisplayTid), ['065781', '000000', '000001']);
  saved.targets.push(2);
  assert.deepEqual((await service.request('tid.getConfig')).targets, [65781, 0, 1]);
  await assert.rejects(service.request('tid.saveConfig', { config: config({ targets: ['1234567'] }) }), /Display TID/);
});

test('preflight requires seed script only when the first or a retry round uses it', async () => {
  const { service, events } = makeHarness({ adapter: { checkVideo: () => false } });
  const base = config({ scripts: { seed: null, naming: 'name.ecs' } });
  const once = await service.request('tid.preflight', { config: base });
  for (const [id, required, status] of [['tidSeed', false, 'warn'], ['tidNaming', true, 'ok'], ['video', true, 'missing']]) {
    const item = once.find(check => check.id === id);
    assert.equal(item.required, required);
    assert.equal(item.status, status);
  }
  for (const extra of [{ start: 'script' }, { loop: { kind: 'count', count: 2 } }, { loop: { kind: 'infinite' } }]) {
    const checks = await service.request('tid.preflight', { config: { ...base, ...extra } });
    assert.equal(checks.find(check => check.id === 'tidSeed').status, 'missing');
  }
  await assert.rejects(service.request('tid.start', { config: base }), /视频源/);
  assert.equal(eventList(events, 'run.started').length, 0);
});

test('BDSP ID rows and Munchlax timing match the original Python vector', async () => {
  const rows = await generateRows({ ...seed, measuredAt: 0 }, config(), { signal: new AbortController().signal });
  assert.equal(rows.total, 14);
  assert.deepEqual(rows.matches.map(match => match.adv), [4, 13]);
  const [first, second] = rows.read(0, 2, true);
  assert.deepEqual({ ...first, elapsedMs: earlier.elapsedMs }, earlier);
  closeTo(first.elapsedMs, earlier.elapsedMs);
  assert.deepEqual({ ...second, elapsedMs: undefined }, { ...leadingZero, elapsedMs: undefined });
  assert.equal(formatDisplayTid(second.display), '065781');
  closeTo(rows.read(2, 1, false)[0].elapsedMs, frame2At);
  assert.equal(rows.read(13, 10, false).length, 1);
});

test('earliest matching advance wins and naming starts exactly at target minus delay', async () => {
  const { service, events, calls, stopped } = makeHarness();
  const { runId } = await end(service);
  assert.equal((await stopped).code, 'completed');
  assert.deepEqual(calls.map(call => call.kind), ['capture', 'naming']);
  closeTo(calls[1].at - calls[0].at, frame2At);
  const [result] = eventList(events, 'naming.result', 'result');
  assert.deepEqual({ ...result, waitedMs: 0 }, {
    runId, round: 1, status: 'done', targetTid: earlier.display, targetAdv: 4, triggerAdv: 2, actualAdv: 2, waitedMs: 0,
  });
  closeTo(result.waitedMs, frame2At);
  const [firstSample, lastSample] = [eventList(events, 'progress', 'progress')[0], eventList(events, 'progress', 'progress').at(-1)];
  assert.equal(firstSample.currentAdv, 0);
  assert.equal(firstSample.baseAdv, 0);
  closeTo(firstSample.etaMs, frame2At);
  assert.equal(lastSample.currentAdv, 2);
  closeTo(lastSample.etaMs, 0);
  const hits = await service.request('tid.rows', { runId, round: 1, offset: 0, limit: 2, onlyTargets: true });
  assert.deepEqual(hits.rows.map(row => row.adv), [4, 13]);
  assert.equal(hits.total, 2);
  assert.deepEqual(eventList(events, 'run.stopping').map(event => event.by), ['system']);
});

for (const [scenario, options] of [
  ['search finishing after the trigger', { searchLag: 60_000 }],
  ['timer firing late', { sleepLag: 60_000 }],
  ['script setup finishing late', { prepareLag: 60_000 }],
  ['the first input finishing preparation late', { firstInputLag: 60_000 }],
]) {
  test(`missed trigger does not send naming actions when ${scenario}`, async () => {
    const { service, events, calls, stopped } = makeHarness(options);
    const { runId } = await end(service);
    const report = await stopped;
    assert.equal(report.code, 'missedTrigger');
    assert.deepEqual(calls.map(call => call.kind), ['capture']);
    const [result] = eventList(events, 'naming.result', 'result');
    assert.equal(result.status, 'skippedLate');
    assert.equal(result.triggerAdv, 2);
    assert.ok(result.actualAdv > result.triggerAdv);
    assert.equal(report.runId, runId);
    assert.equal(report.round, 1);
  });
}

test('missed and retried rounds retain associated rows, results, logs and timelines', async () => {
  const { service, events, calls, stopped } = makeHarness({ capture: (_attempt, args, now, advance) => {
    if (args.round === 1) advance(60_000);
    return { ...seed, measuredAt: now };
  } });
  const { runId } = await end(service, { loop: { kind: 'count', count: 2 } });
  assert.equal((await stopped).round, 2);
  assert.deepEqual(calls.map(call => [call.kind, call.round]), [['capture', 1], ['seed', 2], ['capture', 2], ['naming', 2]]);
  assert.ok(calls.every(call => call.runId === runId));
  assert.deepEqual(eventList(events, 'round.started', 'summary').map(summary => summary.round), [1, 2]);
  const ended = eventList(events, 'round.updated', 'summary').filter(summary => summary.endedAt);
  assert.deepEqual(ended.map(summary => [summary.round, summary.outcome, summary.lockedAdv, summary.frozen.delay]), [[1, 'missedTrigger', 4, 2], [2, 'named', 4, 2]]);
  assert.deepEqual(eventList(events, 'naming.result', 'result').map(result => [result.round, result.status]), [[1, 'skippedLate'], [2, 'done']]);
  for (const [type, container] of [['timeline', 'item'], ['log', 'entry'], ['phase'], ['progress', 'progress'], ['tid.rows'], ['round.updated', 'summary'], ['naming.result', 'result'], ['run.stopped', 'report']]) {
    const payloads = eventList(events, type, container);
    assert.ok(payloads.length > 0);
    assert.ok(payloads.every(payload => payload.runId === runId && [1, 2].includes(payload.round)));
  }
  for (const round of [1, 2]) {
    const hits = await service.request('tid.rows', { runId, round, offset: 1, limit: 1, onlyTargets: true });
    assert.equal(formatDisplayTid(hits.rows[0].display), '065781');
  }
  assert.equal(service.clearRows(runId), true);
  assert.equal(service.clearRows(runId), false);
  assert.deepEqual(await service.request('tid.rows', { runId, round: 1, offset: 0, limit: 1, onlyTargets: true }), {
    total: 0, rows: [], viewTotal: 0, nonAdvSortLimit: 2_000_000, canSortNonAdv: true,
  });
});

test('clearing records during a retry removes old TID rows and keeps a saving CSV intact', { timeout: 15_000 }, async t => {
  const directory = await mkdtemp(path.join(tmpdir(), 'bdsp-tid-clear-'));
  const session = createSession('0.1.0');
  const records = createRecordsLogs({ queryLogs: session.queryLogs });
  const captureStarted = deferred(), finishCapture = deferred();
  const openStarted = deferred(), finishOpen = deferred();
  const disk = require('node:fs/promises');
  let blockNextOpen = false;
  let destination;
  let dialogCalls = 0;
  let clipboard;
  const { service, events, stopped } = makeHarness({
    onEvent(event) { records.onEvent(event); session.publish(event); },
    async capture(_count, args, now) {
      if (args.round === 1) return { ...seed, adv: 3, measuredAt: now };
      captureStarted.resolve();
      await finishCapture.promise;
      return { ...seed, measuredAt: now };
    },
    adapter: {
      writeClipboard(text) { clipboard = text; },
      async showSaveDialog() { dialogCalls++; return { filePath: destination }; },
      fileSystem: { ...disk, async open(...args) {
        if (blockNextOpen) {
          blockNextOpen = false;
          openStarted.resolve();
          await finishOpen.promise;
        }
        return disk.open(...args);
      } },
    },
  });
  t.after(async () => {
    finishCapture.resolve();
    finishOpen.resolve();
    await service.shutdown();
    await records.close();
    await rm(directory, { recursive: true, force: true, maxRetries: 4, retryDelay: 30 });
  });

  const page = scope => service.request('tid.rows', { ...scope, offset: 0, limit: 100, sort: { key: 'tid', dir: 1 } });
  const dataLines = text => text.trimEnd().split('\r\n').slice(1);
  async function assertTable(scope, count, fileName) {
    const result = await page(scope);
    assert.equal(result.total, count);
    assert.equal(result.rows.length, count);
    assert.deepEqual(await service.request('tid.table.copy', scope), { rows: count });
    assert.equal(dataLines(clipboard).length, count);
    destination = path.join(directory, fileName);
    assert.deepEqual(await service.request('tid.table.export', scope), { path: destination, rows: count });
    const csv = await readFile(destination, 'utf8');
    assert.deepEqual(dataLines(csv).map(line => Number(line.split(',')[0])), Array.from({ length: count }, (_, index) => index));
    return csv;
  }
  async function assertEmpty(scope, tid = service) {
    const clipboardBefore = clipboard;
    const dialogCallsBefore = dialogCalls;
    const result = await tid.request('tid.rows', { ...scope, offset: 0, limit: 100 });
    assert.deepEqual([result.total, result.rows], [0, []]);
    assert.deepEqual(await tid.request('tid.table.copy', { ...scope, adv: 4 }), { rows: 0 });
    assert.deepEqual(await tid.request('tid.table.copy', scope), { rows: 0 });
    assert.deepEqual(await tid.request('tid.table.export', scope), { rows: 0 });
    assert.equal(clipboard, clipboardBefore);
    assert.equal(dialogCalls, dialogCallsBefore);
  }

  const manual = await service.request('tid.table.generate', { ...seed, range: 6 });
  const { runId } = await end(service, { loop: { kind: 'count', count: 2 } });
  await captureStarted.promise;
  const first = { runId, round: 1 };
  const second = { runId, round: 2 };
  assert.equal(eventList(events, 'round.updated', 'summary').find(summary => summary.endedAt).outcome, 'missedTrigger');
  const capture = eventList(events, 'phase').at(-1);
  assert.deepEqual([capture.runId, capture.round, capture.phase], [runId, 2, 'capture']);
  const firstCsv = await assertTable(first, 14, 'before-clear.csv');

  const savingPath = path.join(directory, 'already-saving.csv');
  destination = savingPath;
  blockNextOpen = true;
  const saving = service.request('tid.table.export', { ...first, operationId: 'already-saving' });
  await openStarted.promise;
  assert.deepEqual(service.getBusyActivities().find(item => item.id === 'already-saving')?.stage, 'saving');
  await assert.rejects(readFile(savingPath), { code: 'ENOENT' });

  // Same dispatch order as the desktop records.clear command.
  const cleared = await records.request('records.clear', {});
  service.clearRows();
  if (cleared.cleared > 0) session.clearRecords();
  assert.deepEqual(cleared, { cleared: 2 });
  await assertEmpty(first);
  assert.equal(session.snapshot().events.some(event => event.type === 'tid.rows'), false);
  finishOpen.resolve();
  assert.deepEqual(await saving, { path: savingPath, rows: 14 });
  assert.equal(await readFile(savingPath, 'utf8'), firstCsv);

  finishCapture.resolve();
  const report = await stopped;
  assert.deepEqual([report.round, report.outcome], [2, 'named']);
  assert.deepEqual(eventList(events, 'naming.result', 'result').map(result => [result.round, result.status]), [[1, 'skippedLate'], [2, 'done']]);
  await assertTable(second, 14, 'round-two.csv');
  await assertEmpty(first);
  await assertTable({ tableId: manual.tableId }, 7, 'manual.csv');
  assert.deepEqual(eventList(session.snapshot().events, 'tid.rows').map(event => event.round), [2]);
  assert.deepEqual(await records.request('records.rounds'), []);
  assert.deepEqual((await readdir(directory)).sort(), ['already-saving.csv', 'before-clear.csv', 'manual.csv', 'round-two.csv']);

  const restarted = makeHarness({ adapter: { fileSystem: disk, showSaveDialog() { assert.fail('empty exports need no destination'); },
    writeClipboard() { assert.fail('empty copies leave the clipboard alone'); } } }).service;
  t.after(() => restarted.shutdown());
  await assertEmpty(first, restarted);
});

test('manual stop wakes a pending wait, suppresses all retries, and confirms stopping before stopped', async () => {
  const { service, events, calls, sleeping, stopped } = makeHarness({ holdSleep: true });
  const { runId } = await end(service, { loop: { kind: 'infinite' } });
  await sleeping.promise;
  await service.request('task.stop', { runId });
  assert.equal((await stopped).code, 'user');
  assert.equal(service.ownsRun(runId), false);
  assert.deepEqual(calls.map(call => call.kind), ['capture']);
  assert.equal(eventList(events, 'naming.result').length, 0);
  const i = events.findIndex(event => event.type === 'run.stopping');
  const j = events.findIndex(event => event.type === 'run.stopped');
  assert.ok(i > 0 && j > i);
  assert.equal(events[i].by, 'user');
  assert.equal(events[j].report.phase, 'waitTrigger');
});

test('a round with no match retries the seed script and stops at the configured count', async () => {
  const { service, events, calls, stopped } = makeHarness();
  const { runId } = await end(service, { targets: [0], loop: { kind: 'count', count: 2 } });
  const report = await stopped;
  assert.deepEqual([report.runId, report.round, report.code], [runId, 2, 'completed']);
  assert.deepEqual(calls.map(call => [call.kind, call.round]), [['capture', 1], ['seed', 2], ['capture', 2]]);
  assert.deepEqual(eventList(events, 'round.updated', 'summary').filter(summary => summary.endedAt)
    .map(summary => summary.outcome), ['noCandidate', 'noCandidate']);
  assert.equal(eventList(events, 'naming.result').length, 0);
});

test('stop during capture suppresses a late result and waits for the capture to close', async () => {
  const started = deferred();
  const release = deferred();
  const { service, events, calls, stopped } = makeHarness({ capture: async (_attempt, args, now) => {
    started.resolve();
    await release.promise;
    args.onProgress(64);
    return { ...seed, measuredAt: now };
  } });
  const { runId } = await end(service, { loop: { kind: 'infinite' } });
  await started.promise;
  const stopping = service.stop(runId);
  assert.ok(service.ownsRun(runId));
  assert.equal(eventList(events, 'run.stopped').length, 0);
  const stopIndex = events.findIndex(event => event.type === 'run.stopping');
  release.resolve();
  await stopping;
  assert.equal((await stopped).phase, 'capture');
  assert.deepEqual(calls.map(call => call.kind), ['capture']);
  assert.equal(eventList(events.slice(stopIndex + 1), 'capture.progress').length, 0);
  assert.equal(eventList(events, 'tid.rows').length, 0);
});

test('stop during naming waits for controller cleanup and never reports success', async () => {
  const release = deferred();
  const signalled = deferred();
  const { service, events, calls, firstAction, stopped } = makeHarness({ holdNaming: async ({ signal }) => {
    await new Promise(resolve => signal.addEventListener('abort', resolve, { once: true }));
    signalled.resolve();
    await release.promise;
    signal.throwIfAborted();
  } });
  const { runId } = await end(service, { loop: { kind: 'infinite' } });
  await firstAction.promise;
  const stopping = service.stop(runId);
  await signalled.promise;
  assert.equal(eventList(events, 'run.stopped').length, 0);
  assert.equal(service.ownsRun(runId), true);
  release.resolve();
  await stopping;
  assert.equal((await stopped).code, 'user');
  assert.deepEqual(calls.map(call => call.kind), ['capture', 'naming']);
  assert.equal(eventList(events, 'naming.result').length, 0);
});


test('offline configuration survives restart and freezes values and script text at start', async () => {
  let saved;
  let text = 'A 100\n';
  let executed;
  const caught = deferred();
  const resume = deferred();
  const adapter = {
    loadConfig: () => saved,
    persistConfig: value => { saved = value; },
    checkVideo: () => false,
  };
  const offline = makeHarness({ adapter }).service;
  await offline.request('tid.saveConfig', { config: config({ range: 1_000_000_000, delay: 1_000_000_000 }) });
  await offline.close();
  const offlineRestart = makeHarness({ adapter }).service;
  assert.deepEqual(await offlineRestart.request('tid.getConfig'), saved);
  for (const field of ['range', 'delay']) {
    await assert.rejects(offlineRestart.request('tid.saveConfig', { config: config({ [field]: 1_000_000_001 }) }), /1,000,000,000/);
  }
  const harness = makeHarness({ capture: async (_count, _args, now) => {
    caught.resolve();
    await resume.promise;
    return { ...seed, measuredAt: now };
  }, adapter: {
    ...adapter,
    checkVideo: () => true,
    getScript: async () => ({ text }),
    async runScript(script, options) {
      options.beforeStart();
      executed = { script, text: options.text };
    },
  } });
  const starting = config({ delay: 0 });
  await harness.service.request('tid.start', { config: starting });
  await caught.promise;
  text = 'B 100\n';
  starting.scripts.naming = 'mutated.ecs';
  await harness.service.request('tid.saveConfig', { config: config({ targets: [], range: 0, scripts: { seed: null, naming: 'later.ecs' } }) });
  resume.resolve();
  const report = await harness.stopped;
  assert.deepEqual(executed, { script: 'name.ecs', text: 'A 100\n' });
  assert.equal(report.inputsStopped, true);
  assert.equal(report.framePreserved, false);
  assert.equal((await harness.service.request('tid.getConfig')).scripts.naming, 'later.ecs');
});

test('independent 205-row table searches across pages and transfers original rows even with only targets', async t => {
  const directory = await mkdtemp(path.join(tmpdir(), 'bdsp-tid-test-'));
  t.after(() => rm(directory, { recursive: true, force: true, maxRetries: 4, retryDelay: 30 }));
  const destination = path.join(directory, 'existing.csv');
  await writeFile(destination, 'original');
  let clipboard = 'prior';
  let save = false;
  const { service } = makeHarness({ adapter: {
    checkVideo: () => false,
    checkEasyCon: () => false,
    writeClipboard(text) { clipboard = text; },
    showSaveDialog: async () => ({ canceled: !save, filePath: destination }),
  } });
  t.after(() => service.close());
  const generated = await service.request('tid.table.generate', { ...seed, range: 204, targets: [leadingZero.display] });
  const input = { tableId: generated.tableId };
  const page = (offset, extra = {}) => service.request('tid.rows', { ...input, offset, limit: 100, ...extra });
  assert.equal(generated.total, 205);
  assert.equal(generated.targetAdv, 13);
  assert.equal(generated.matchCount, 1);
  assert.deepEqual((await page(200)).rows.map(row => row.adv), [200, 201, 202, 203, 204]);
  const sort = { key: 'tid', dir: -1 };
  const originals = (await page(0, { limit: 205 })).rows;
  const expected = originals.slice().sort((a, b) => b.tid - a.tid || a.adv - b.adv);
  assert.deepEqual((await page(0, { sort })).rows, expected.slice(0, 100));
  assert.deepEqual((await page(200, { sort })).rows, expected.slice(200));
  assert.equal((await page(0, { sort, findPrefix: '065781' })).foundIndex, expected.findIndex(row => row.adv === 13));
  assert.equal((await page(0, { sort, targetAdv: 204 })).foundIndex, expected.findIndex(row => row.adv === 204));
  assert.equal((await page(0, { onlyTargets: true, targetAdv: 13 })).foundIndex, 0);
  assert.equal(originals[0].elapsedMs, 0);
  assert.equal(originals[2].arrivalAt, undefined);
  closeTo(originals[2].elapsedMs, frame2At);

  const copying = service.request('tid.table.copy', input);
  await service.request('tid.table.cancelTransfer');
  assert.deepEqual(await copying, { cancelled: true });
  assert.equal(clipboard, 'prior');
  assert.deepEqual(await service.request('tid.table.copy', { ...input, adv: 204 }), { rows: 1 });
  assert.match(clipboard, /\r\n204\t/);
  assert.deepEqual(await service.request('tid.table.copy', { ...input, onlyTargets: true }), { rows: 205 });
  assert.equal(clipboard.trimEnd().split('\r\n').length, 206);

  assert.deepEqual(await service.request('tid.table.export', { ...input, onlyTargets: true }), { cancelled: true });
  assert.equal(await readFile(destination, 'utf8'), 'original');
  save = true;
  assert.deepEqual(await service.request('tid.table.export', { ...input, onlyTargets: true }), { path: destination, rows: 205 });
  const csv = (await readFile(destination, 'utf8')).trimEnd().split('\r\n').map(line => line.split(','));
  assert.equal(csv.length, 206);
  assert.ok(csv.every(row => row.length === 7));
  assert.deepEqual(csv.slice(1).map(row => Number(row[0])), originals.map(row => row.adv));
  assert.equal(csv[14][4], '065781');
  assert.equal(csv[14][6], '—');
  assert.deepEqual(await readdir(directory), ['existing.csv']);

  const measuredAt = new Date(2023, 10, 14, 11, 12, 1).getTime();
  const small = await service.request('tid.table.generate', { ...seed, adv: 2, range: 4, measuredAt });
  const observed = (await service.request('tid.rows', { tableId: small.tableId, offset: 0, limit: 5 })).rows;
  assert.equal(observed[1].elapsedMs, null);
  assert.equal(observed[1].arrivalAt, undefined);
  assert.equal(observed[2].arrivalAt, measuredAt);
  closeTo(observed[4].elapsedMs, frame2At);
  assert.deepEqual(await service.request('tid.table.copy', { tableId: small.tableId }), { rows: 5 });
  assert.match(clipboard, /2023\.11\.14 11:12:01/);
  const zero = await service.request('tid.table.generate', { ...seed, range: 0 });
  assert.equal(zero.total, 1);
});

test('a cancelled large table build keeps the completed table available', async () => {
  const { service } = makeHarness();
  const small = await service.request('tid.table.generate', { ...seed, range: 2 });
  const building = service.request('tid.table.generate', { ...seed, range: 10_000_000 });
  await service.request('tid.table.cancelGeneration');
  await assert.rejects(building, { name: 'AbortError' });
  assert.equal((await service.request('tid.rows', { tableId: small.tableId, offset: 0, limit: 3 })).total, 3);
});


test('TID captures keep the original eyes and ROI across rounds and a new run reads the saved values', async () => {
  const oldEye = 'data:image/png;base64,b2xk';
  const newEye = 'data:image/png;base64,bmV3';
  const saved = { kind: 'tid', templateUrl: oldEye, roi: { x: 1, y: 5, w: 64, h: 64 }, threshold: 0.7 };
  let reads = 0;
  const blinks = [];
  const adapter = {
    getSeedConfig: () => { reads++; return saved; },
    prepareBlink: ({ roi, templateUrl, threshold }) => ({ roi, eye: templateUrl, threshold }),
  };
  const make = () => makeHarness({ adapter, capture: (count, args, now) => {
    blinks.push({ ...args.blink });
    if (count === 1) Object.assign(saved, { threshold: 0.9, templateUrl: newEye, roi: { ...saved.roi, x: 6 } });
    return { ...seed, measuredAt: now };
  } });
  const beforeEdit = make();
  await end(beforeEdit.service, { targets: [999999], range: 1, loop: { kind: 'count', count: 2 } });
  assert.equal((await beforeEdit.stopped).outcome, 'noCandidate');
  const afterEdit = make();
  await end(afterEdit.service, { targets: [999999], range: 1 });
  await afterEdit.stopped;
  assert.equal(reads, 2);
  assert.deepEqual(blinks.map(({ threshold, eye, roi }) => [threshold, eye, roi.x]), [[0.7, oldEye, 1], [0.7, oldEye, 1], [0.9, newEye, 6]]);
});

test('TID preparation can stop or lose a same-port generation before capture starts', async () => {
  for (const reason of ['stop', 'reconnect']) {
    const reading = deferred();
    const finish = deferred();
    const activity = createActivityCoordinator();
    let controllerGeneration = 4;
    const { service, events, calls, stopped } = makeHarness({ adapter: {
      activity,
      getDeviceGenerations: () => ({ videoGeneration: 5, controllerGeneration }),
      async getSeedConfig() { reading.resolve(); return finish.promise; },
    } });
    const runId = `tid-preparing-${reason}`;
    const result = service.request('tid.start', { runId, config: config() });
    const rejected = assert.rejects(result);
    assert.equal(service.ownsRun(runId), true);
    assert.equal(activity.getSnapshot().blockers[0].kind, 'prepare');
    await reading.promise;
    let stopDone;
    if (reason === 'stop') stopDone = service.stop({ runId });
    else controllerGeneration++;
    finish.resolve({ kind: 'tid', templateUrl: 'data:image/png;base64,YQ==', roi: { w: 64, h: 64 }, threshold: 0.7 });
    await Promise.all([rejected, stopDone]);
    assert.equal((await stopped).outcome, reason === 'stop' ? 'userStopped' : 'deviceLost');
    assert.equal(calls.length, 0);
    assert.equal(events.some(event => event.type === 'round.started'), false);
    assert.equal(activity.getSnapshot().busy, false);
  }
});

test('the capture retry budget is counted within the round and has an abnormal terminal outcome', async () => {
  const attempts = [];
  const { service, events, stopped } = makeHarness({ capture: async (_count, args) => {
    attempts.push([args.round, args.captureAttempt]);
    throw new Error('unstable template');
  } });
  await end(service, { captureRetries: 2 });
  const report = await stopped;
  assert.deepEqual(attempts, [[1, 1], [1, 2], [1, 3]]);
  assert.equal(report.code, 'captureExhausted');
  assert.equal(report.outcome, 'captureExhausted');
  assert.equal(events.filter(event => event.type === 'round.updated').at(-1).summary.captureAttempts, 3);
});

test('naming retains controller cleanup results and records disconnect with failed release details', async () => {
  const confirmed = { status: 'confirmed', evidence: 'deviceAck', connectionGeneration: 7 };
  const failed = { status: 'failed', evidence: 'none', reason: '串口断开', errorCode: 'SERIAL_WRITE', guidance: '请检查伊机控连接。' };
  const successful = makeHarness({ holdNaming: async args => { args.onNeutral(confirmed); } });
  await end(successful.service);
  assert.deepEqual((await successful.stopped).controllerNeutral, confirmed);
  const cleanup = deferred();
  const broken = makeHarness({ holdNaming: async args => {
    await cleanup.promise;
    args.onNeutral(failed);
    throw Object.assign(new Error(failed.reason), { code: 'CONTROLLER_RELEASE_FAILED', controllerNeutral: failed });
  } });
  await end(broken.service);
  await broken.firstAction.promise;
  const stopping = broken.service.onDeviceLost('controller', '伊机控已断开');
  cleanup.resolve();
  await stopping;
  const report = await broken.stopped;
  assert.equal(report.outcome, 'deviceLost');
  assert.equal(report.inputsStopped, true);
  assert.equal(report.controllerNeutral.status, 'failed');
  assert.equal(report.controllerNeutral.cleanupError, failed.reason);
  assert.ok(report.controllerNeutral.guidance);
  assert.equal(eventList(broken.events, 'round.updated', 'summary').at(-1).outcome, 'deviceLost');
  assert.equal(eventList(broken.events, 'naming.result').length, 0);
});

test('TID sort limit exposes view metadata and keeps the completed Adv view usable', async () => {
  const { service } = makeHarness();
  const { tableId, canSortNonAdv, nonAdvSortLimit, viewTotal } = await service.request('tid.table.generate', {
    ...seed, range: 2_000_000, targets: [leadingZero.display],
  });
  assert.deepEqual([canSortNonAdv, nonAdvSortLimit, viewTotal], [false, 2_000_000, 2_000_001]);
  const page = { tableId, offset: 0, limit: 1 };
  await assert.rejects(service.request('tid.rows', { ...page, sort: { key: 'tid', dir: 1 } }), {
    code: 'TID_NON_ADV_SORT_CAP_EXCEEDED', limit: 2_000_000, viewTotal: 2_000_001,
  });
  assert.equal((await service.request('tid.rows', page)).rows[0].adv, 0);
  assert.equal((await service.request('tid.rows', { ...page, onlyTargets: true })).canSortNonAdv, true);
  await service.shutdown();
});

test('a committed TID CSV survives table replacement, cancellation and shutdown', async t => {
  const directory = await mkdtemp(path.join(tmpdir(), 'bdsp-tid-export-'));
  t.after(() => rm(directory, { recursive: true, force: true, maxRetries: 4, retryDelay: 30 }));
  const destination = path.join(directory, 'export.csv');
  const writing = deferred(), write = deferred();
  const disk = require('node:fs/promises');
  const activity = createActivityCoordinator();
  const { service } = makeHarness({ adapter: {
    activity,
    showSaveDialog: async () => ({ filePath: destination }),
    fileSystem: { ...disk, async rename(from, to) {
      writing.resolve();
      await write.promise;
      return disk.rename(from, to);
    } },
  } });
  const { tableId } = await service.request('tid.table.generate', { ...seed, range: 12 });
  const operationId = 'tid-saving';
  const exported = service.request('tid.table.export', { tableId, operationId });
  await writing.promise;
  assert.deepEqual(service.getBusyActivities().map(({ id, stage, cancellable }) => [id, stage, cancellable]), [[operationId, 'saving', false]]);
  assert.equal(activity.acquireExclusive('install').ok, false);
  await service.request('tid.table.generate', { ...seed, range: 1 });
  await service.request('tid.table.cancelTransfer', { operationId });
  let closed = false;
  const closing = service.shutdown().then(() => { closed = true; });
  await Promise.resolve();
  assert.equal(closed, false);
  write.resolve();
  assert.deepEqual(await exported, { path: destination, rows: 13 });
  await closing;
  assert.equal(activity.getSnapshot().busy, false);
  assert.equal((await readFile(destination, 'utf8')).trimEnd().split('\r\n').length, 14);
});
