const assert = require('node:assert/strict');
const fs = require('node:fs/promises');
const path = require('node:path');
const { test } = require('node:test');
const { createActivityCoordinator } = require('../src/activity-coordinator.cjs');
const { createSession } = require('../session.cjs');
const { createRecordsLogs } = require('../src/records-logs-service.cjs');

const directory = path.join(__dirname, '..', '.test-output');

async function temporaryDirectory(t) {
  await fs.mkdir(directory, { recursive: true });
  const root = await fs.mkdtemp(path.join(directory, 'records-'));
  t.after(() => fs.rm(root, { recursive: true, force: true, maxRetries: 5, retryDelay: 25 }));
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

test('clearing a selected active run removes its full history without restoring late events', async () => {
  const { service, emit } = fixture();
  const first = round('active');
  const current = round(first.runId, 2);
  const other = round('other');
  emit({ type: 'run.started', runId: first.runId });
  for (const summary of [first, current, other]) emit({ type: 'round.started', summary });
  emit({ type: 'timeline', item: { ...first, text: 'first-round evidence' } });
  service.setCandidates({ ...first, rows: [{ id: 'candidate' }] });
  emit({ type: 'run.stopping', runId: first.runId, by: 'user' });

  assert.deepEqual(await service.request('records.clear', { runId: first.runId }), { cleared: 2 });
  emit({ type: 'round.started', summary: current });
  emit({ type: 'run.stopped', report: { ...current, code: 'user' } });
  assert.deepEqual((await service.request('records.rounds')).map(row => row.runId), [other.runId]);
  assert.deepEqual(await service.request('records.candidates', first), { total: 0, rows: [] });
  assert.deepEqual(await service.request('records.timeline', first), []);
  assert.equal(await service.request('records.stopReport', current), null);
});

test('clearing a completed TID round drops old ID table metadata from session replay', async () => {
  const session = createSession('0.1.0');
  const records = createRecordsLogs({ queryLogs: session.queryLogs });
  const summary = { ...round('finished-tid'), kind: 'tid' };
  const { runId } = summary;
  const rows = { type: 'tid.rows', runId, round: 1, total: 14, matches: [4, 13] };
  for (const event of [{ type: 'run.started', runId, kind: 'tid' }, { type: 'round.started', summary }, rows,
    { type: 'run.stopped', report: { runId, round: 1, outcome: 'named' } }]) {
    records.onEvent(event);
    session.publish(event);
  }
  assert.ok(session.snapshot().events.includes(rows));
  assert.deepEqual(await records.request('records.clear', { runId }), { cleared: 1 });
  session.clearRecords(runId);
  const replay = session.snapshot().events;
  assert.equal(replay.some(event => event.type === 'tid.rows'), false);
  assert.ok(replay.some(event => event.type === 'records.cleared' && event.throughRound === 1));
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
  await service.flush();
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


test('cross-page search and round transfers cover late candidates and preserve evidence', async t => {
  const root = await temporaryDirectory(t);
  const target = path.join(root, 'records.csv');
  const clipboard = [];
  const { service, emit } = fixture({ showSaveDialog: async () => ({ filePath: target }), writeClipboard: text => clipboard.push(text) });
  const targetConfig = { species: 387, groups: [{ nature: '勤奋' }, { shiny: 'star' }] };
  const selected = { ...round('hunt-205', 2), seed0: '1234567887654321', seed1: '8765432112345678',
    lockedAdv: 203, candidateCount: 205, frozen: { ...round().frozen, target: targetConfig } };
  const empty = { ...round(selected.runId), outcome: 'noCandidate' };
  const other = { ...round('another-run'), outcome: 'stopped' };
  for (const summary of [selected, empty, other]) emit({ type: 'round.started', summary });
  const rows = Array.from({ length: 205 }, (_, adv) => ({
    id: `2:${adv}`, adv, pid: adv === 203 ? '0xFEDCBD00' : `ABCDE${adv}`, nature: adv === 203 ? '勤奋' : '怕寂寞',
  }));
  service.setCandidates({ ...selected, rows: rows.slice(200), append: true });
  service.setCandidates({ ...selected, rows: rows.slice(0, 100), append: true });
  service.setCandidates({ ...selected, rows: rows.slice(100, 200), append: true });
  const matched = { ...rows[203], tags: ['locked', 'matched', 'synced'], matchedGroups: [0, 1], syncSource: 'sync' };
  const secondMatch = { ...rows[204], tags: ['matched'], syncSource: 'no_sync' };
  service.setCandidates({ ...selected, rows: [matched, secondMatch], append: true });
  assert.equal((await service.request('records.candidates', { ...selected, offset: 200 })).rows.length, 5);
  const multiple = await service.request('records.candidates', { ...selected, offset: 203 });
  assert.deepEqual(multiple.rows.map(row => row.tags.includes('matched') && !row.tags.includes('unique')), [true, true]);
  for (const q of ['fedcbd00', ' 0xFEDCBD00 ', '203', '勤奋']) {
    const candidates = await service.request('records.candidates', { ...selected, q, offset: 0, limit: 100 });
    assert.equal(candidates.total, 1);
    assert.deepEqual(candidates.rows, [matched]);
  }
  const lookup = await service.request('records.candidates', { ...selected, candidateId: matched.id, q: 'irrelevant' });
  assert.equal(lookup.foundIndex, 203);
  assert.equal(lookup.total, 205);
  // Authoritative upserts remove stale reverse tags as well as adding a unique tag.
  const unique = { ...matched, tags: [...matched.tags, 'unique'] };
  service.setCandidates({ ...selected, rows: [unique, { ...secondMatch, tags: [] }], append: true });
  const report = { runId: selected.runId, round: selected.round, code: 'reverseGuard', inputsStopped: true, framePreserved: false,
    candidateIds: [matched.id], detail: '控制器已停止输入，未保存画面' };
  emit({ type: 'run.stopped', report });
  assert.deepEqual(await service.request('records.stopReport', selected), report);

  assert.deepEqual(await service.request('records.copy', { ...selected, candidateId: matched.id }), { rows: 1 });
  assert.deepEqual(await service.request('records.copy', selected), { rows: 205 });
  assert.deepEqual(await service.request('records.copy', { runId: selected.runId }), { rows: 206 });
  assert.deepEqual(await service.request('records.copy'), { rows: 207 });
  assert.match(clipboard[0], /FEDCBD00.*sync\tunique/);
  assert.match(clipboard[3], /another-run/);
  assert.deepEqual(await service.request('records.export'), { path: target, rows: 207 });
  const csv = await fs.readFile(target, 'utf8');
  const lines = csv.trimEnd().split('\r\n');
  assert.equal(lines.length, 208);
  assert.match(lines[0], /^\uFEFFrunId,round,/);
  assert.match(lines[1], /1234567887654321,8765432112345678,.*387/);
  assert.match(lines[204], /FEDCBD00.*"\[0,1\]",sync,unique.*reverseGuard,控制器已停止输入，未保存画面,true,false,/);
  assert.match(lines[205], /2:204,204,/);
  assert.match(lines[206], /^hunt-205,1,.*noCandidate/);
  assert.match(lines[207], /^another-run,1,/);
});

test('canceling transfer or clearing while the save dialog is open keeps existing output', async t => {
  const root = await temporaryDirectory(t);
  const target = path.join(root, 'records.csv');
  await fs.writeFile(target, 'existing');
  let clipboard = 'old clipboard';
  let canSave = false;
  const { service, emit } = fixture({ writeClipboard: text => { clipboard = text; }, showSaveDialog: async () => {
    if (!canSave) return { canceled: true, filePath: target };
    await service.request('records.clear');
    return { filePath: target };
  } });
  const summary = round();
  emit({ type: 'round.started', summary });
  assert.deepEqual(await service.request('records.export', summary), { rows: 0, cancelled: true });
  canSave = true;
  assert.deepEqual(await service.request('records.export', summary), { rows: 0, cancelled: true });
  assert.equal(await fs.readFile(target, 'utf8'), 'existing');
  emit({ type: 'round.started', summary: round(summary.runId, 2) });
  const pending = service.request('records.copy');
  await service.request('records.clear');
  assert.deepEqual(await pending, { rows: 0, cancelled: true });
  assert.equal(clipboard, 'old clipboard');
});

test('the session retains 10,000 logs and afterId only limits the requested view', async () => {
  const { service, emit } = fixture();
  for (let id = 1; id <= 1001; id++) log(emit, `line ${id}`, id === 1 ? 'warn' : 'info', 'hunt', 1);
  assert.equal((await service.request('logs.query', { minLevel: 'warn', level: 'warn' }))[0].id, 1);
  assert.equal((await service.request('logs.query', { limit: 10_000 })).length, 1001);
  assert.deepEqual((await service.request('logs.query', { afterId: 1000 })).map(row => row.id), [1001]);
  for (let id = 1002; id <= 10002; id++) log(emit, `line ${id}`);
  const retained = await service.request('logs.query', { limit: 20_000 });
  assert.equal(retained.length, 10_000);
  assert.equal(retained[0].id, 3);
  assert.equal(retained.at(-1).id, 10002);
  assert.deepEqual(await service.request('logs.query', { afterId: 10002 }), []);
  assert.equal((await service.request('logs.query', { limit: 10_000 })).length, 10_000);
});

test('daily files use local dates, append across app restarts, and retain seven calendar days', async t => {
  const logDirectory = await temporaryDirectory(t);
  let now = new Date(2026, 5, 11, 23, 59, 59, 900).getTime();
  const seenFolders = [];
  const settingsFile = path.join(logDirectory, 'settings.json');
  const [firstPrune, secondPrune] = [Promise.withResolvers(), Promise.withResolvers()];
  const options = {
    fileSystem: { ...fs, async unlink(file) {
      try { return await fs.unlink(file); }
      finally {
        const name = path.basename(file);
        if (name === 'run_2026-06-04.log') firstPrune.resolve();
        if (name === 'run_2026-06-05.log') secondPrune.resolve();
      }
    } },
    clock: () => now, logDirectory, openFolder: async directory => { seenFolders.push(directory); return ''; },
    async loadSettings() {
      try { return JSON.parse(await fs.readFile(settingsFile, 'utf8')); }
      catch (error) { if (error.code !== 'ENOENT') throw error; }
    },
    saveSettings: value => fs.writeFile(settingsFile, JSON.stringify(value), 'utf8'),
  };
  for (const name of ['run_2026-06-04.log', 'run_2026-06-05.log', 'run_2026-06-06.log', 'run_2026-06-13.log',
    'run_2026-02-31.log', 'notes.log']) await fs.writeFile(path.join(logDirectory, name), 'keep contents');
  await fs.mkdir(path.join(logDirectory, 'run_2026-05-01.log'));
  const first = fixture(options);
  assert.deepEqual(await first.service.request('logs.settings'), { autoSave: true, logDirectory });
  first.emit({ type: 'log', entry: { source: 'hunt', level: 'warn', text: '午夜前\n完整多行', runId: 'hunt', round: 2 } });
  await first.service.flush();
  await firstPrune.promise;
  assert.ok(!(await fs.readdir(logDirectory)).includes('run_2026-06-04.log'));
  assert.ok((await fs.readdir(logDirectory)).includes('run_2026-06-05.log'));
  now = new Date(2026, 5, 12, 0, 0, 0, 100).getTime();
  const second = fixture(options);
  for (const [instance, text] of [[first, 'after midnight'], [second, 'same day, next launch']]) {
    instance.emit({ type: 'log', entry: { source: 'app', level: 'info', text } });
    await instance.service.flush();
  }
  await secondPrune.promise;
  const firstDay = await fs.readFile(path.join(logDirectory, 'run_2026-06-11.log'), 'utf8');
  assert.equal(firstDay, '2026-06-11 23:59:59.900 [WARN] [hunt] [hunt #2] 午夜前\n2026-06-11 23:59:59.900 [WARN] [hunt] [hunt #2] 完整多行\n');
  const secondDay = path.join(logDirectory, 'run_2026-06-12.log');
  const dayText = await fs.readFile(secondDay, 'utf8');
  assert.match(dayText, /2026-06-12 00:00:00.100 \[INFO\] \[app\] after midnight\n.*same day, next launch\n/);
  assert.deepEqual(await fs.readdir(logDirectory), ['notes.log', 'run_2026-02-31.log', 'run_2026-05-01.log',
    'run_2026-06-06.log', 'run_2026-06-11.log', 'run_2026-06-12.log', 'run_2026-06-13.log']);
  assert.deepEqual(await second.service.request('logs.openFolder'), { path: logDirectory });
  assert.deepEqual(seenFolders, [logDirectory]);
  await second.service.request('logs.saveSettings', { autoSave: false });
  const disabled = fixture(options);
  assert.deepEqual(await disabled.service.request('logs.settings'), { autoSave: false, logDirectory });
  log(disabled.emit, 'retained in session only');
  await disabled.service.flush();
  assert.equal((await disabled.service.request('logs.query'))[0].text, 'retained in session only');
  assert.equal(await fs.readFile(secondDay, 'utf8'), dayText);
  await disabled.service.request('logs.saveSettings', { autoSave: true });
  disabled.emit({ type: 'log', entry: { source: 'app', level: 'info', text: 'enabled again' } });
  await disabled.service.flush();
  assert.match(await fs.readFile(secondDay, 'utf8'), /enabled again/);
});

test('daily append failure pauses disk saving while session logging continues and can be enabled again', async t => {
  const logDirectory = await temporaryDirectory(t);
  let fail = true;
  const fileSystem = { ...fs, async appendFile(...args) {
    if (fail) throw new Error('mock disk full');
    return fs.appendFile(...args);
  } };
  const { service, emit } = fixture({ fileSystem, logDirectory, clock: () => new Date(2026, 5, 12).getTime() });
  log(emit, 'survives disk failure');
  await service.flush();
  const stopped = await service.request('logs.settings');
  assert.equal(stopped.autoSave, false);
  assert.match(stopped.error, /mock disk full/);
  assert.equal((await service.request('logs.query'))[0].text, 'survives disk failure');
  fail = false;
  assert.deepEqual(await service.request('logs.saveSettings', { autoSave: true }), { autoSave: true, logDirectory });
  log(emit, 'after retry');
  await service.flush();
  assert.match(await fs.readFile(path.join(logDirectory, 'run_2026-06-12.log'), 'utf8'), /after retry/);
});


test('new windows replay current capture and controller output without retaining disconnected hardware state', () => {
  const session = createSession('0.1.0');
  const connected = { video: { status: 'connected', sourceId: 'camera-1' },
    easycon: { status: 'connected', port: 'COM1' }, ports: [], cameras: [] };
  const live = { type: 'capture.live', active: true, mode: 'seed', seed0: '1234', seed1: '5678', adv: 10, measuredAt: 0 };
  const controls = { type: 'controller.output', buttons: ['A'], sticks: { LS: { x: 128, y: 128 }, RS: { x: 128, y: 128 } } };
  session.publish({ type: 'devices', devices: connected });
  session.publish(live);
  session.publish(controls);
  session.publish({ type: 'device.status', devices: { ...connected, easycon: { ...connected.easycon, busyBy: 'editor' } } });
  assert.deepEqual(session.snapshot().events.slice(-2), [controls, live]);
  const paused = { ...live, active: false };
  session.publish(paused);
  assert.deepEqual(session.snapshot().events.at(-1), paused);
  session.publish({ type: 'device.status', devices: { ...connected,
    video: { ...connected.video, sourceId: 'camera-2' }, easycon: { status: 'disconnected' } } });
  assert.deepEqual(session.snapshot().events.map(event => event.type), ['hello', 'devices']);
});


test('records archive keeps initial, refilter and replacement Seed scopes independent', async t => {
  const root = await temporaryDirectory(t);
  const destination = path.join(root, 'snapshots.csv');
  const { service, emit } = fixture({ showSaveDialog: async () => ({ filePath: destination }) });
  const summary = round('hunt-snapshots');
  const archive = service.getCandidateArchive();
  emit({ type: 'run.started', runId: summary.runId });
  emit({ type: 'round.started', summary });
  const base = { ...summary, createdAt: 4, seedEpoch: 1, seed: { seed0: 'OLD-SEED', seed1: 'OLD-PAIR' } };
  const row = (adv, syncSource = 'no_sync') => ({ adv, species: 387, pid: '01234567', ec: '89ABCDEF', syncSource });
  archive.begin({ ...base, snapshotId: 'initial', searchId: 1, kind: 'initial' });
  archive.append('initial', [row(420), row(900)]);
  archive.markReachable('initial', 0, '11');
  const lock = (await archive.page({ snapshotId: 'initial', limit: 1 })).rows[0].rowId;
  emit({ type: 'search.snapshot', snapshot: archive.finish('initial', { lockedRowId: lock }) });
  archive.begin({ ...base, snapshotId: 'refilter', parentSnapshotId: 'initial', searchId: 2, kind: 'refilter' });
  archive.append('refilter', [row(900, 'sync')]);
  emit({ type: 'search.snapshot', snapshot: archive.finish('refilter') });
  archive.begin({ ...base, seedEpoch: 2, seed: { seed0: 'NEW-SEED', seed1: 'NEW-PAIR' },
    snapshotId: 'new-seed', parentSnapshotId: 'refilter', searchId: 3, kind: 'reseed' });
  archive.append('new-seed', [row(1500), row(1500, 'sync')]);
  emit({ type: 'search.snapshot', snapshot: archive.finish('new-seed') });
  const evidence = archive.addEvidence('refilter', { matchKind: 'unique', shinyGuardTriggered: true, rows: [row(900, 'sync')] });
  const lockedReport = { ...summary, snapshotId: 'new-seed', seed0: 'NEW-SEED', seed1: 'NEW-PAIR' };
  emit({ type: 'round.updated', summary: lockedReport });
  const snapshots = await service.request('records.snapshots', summary);
  assert.deepEqual(snapshots.map(meta => [meta.kind, meta.seedEpoch, meta.rawCount, meta.lockedAdv]), [
    ['initial', 1, 2, 420], ['refilter', 1, 1, undefined], ['reseed', 2, 2, undefined],
  ]);
  const read = (snapshotId, query = {}) => service.request('records.candidates', { ...summary, snapshotId, ...query });
  assert.deepEqual((await read()).rows.map(item => [item.adv, item.source]), [[1500, 'normal'], [1500, 'sync']]);
  assert.deepEqual((await read('initial')).rows.map(item => item.adv), [420, 900]);
  assert.deepEqual((await read('refilter')).rows.map(item => item.adv), [900]);
  assert.equal((await read('refilter', { rowId: evidence.rows[0].rowId })).evidenceId, evidence.evidenceId);
  assert.equal((await service.request('records.reverseEvidence', { snapshotId: 'refilter' }))[0].shinyGuardTriggered, true);
  assert.deepEqual(await service.request('records.export', { ...summary, scope: 'snapshot', snapshotId: 'initial' }), { path: destination, rows: 2 });
  const initialOnly = await fs.readFile(destination, 'utf8');
  assert.match(initialOnly, /OLD-SEED,OLD-PAIR/);
  assert.doesNotMatch(initialOnly, /NEW-SEED/);
  assert.deepEqual(await service.request('records.export', { ...summary, scope: 'round' }), { path: destination, rows: 6 });
  const lines = (await fs.readFile(destination, 'utf8')).trimEnd().split('\r\n');
  assert.equal(lines.length, 7);
  assert.ok(lines.some(line => line.includes(',new-seed,2,reseed,')));
  assert.ok(lines.some(line => line.includes(',refilter,1,refilter,') && line.includes(',unique,true,')));
  assert.deepEqual(await service.request('records.clear', summary), { cleared: 1 });
  emit({ type: 'run.stopped', report: { runId: summary.runId, round: 1, code: 'user' } });
  assert.deepEqual(await service.request('records.clear', summary), { cleared: 0 });
  assert.deepEqual(await service.request('records.snapshots', summary), []);
});

test('records retain zero-round preparation errors and the complete neutral receipt on export', async t => {
  const root = await temporaryDirectory(t);
  const destination = path.join(root, 'run.csv');
  const { service, emit } = fixture({ showSaveDialog: async () => ({ filePath: destination }) });
  const runId = 'prepare-failed';
  const controllerNeutral = { status: 'failed', reason: 'controller lost', errorCode: 'CONTROLLER_LOST',
    cleanupError: 'no connection', guidance: 'release manually' };
  const candidateRefs = [{ snapshotId: 'snapshot', rowId: 'reference', evidenceId: 'evidence' }];
  const report = { runId, round: 0, code: 'deviceLost', outcome: 'deviceLost', inputsStopped: true, controllerNeutral, candidateRefs };
  emit({ type: 'run.preparing', runId, kind: 'tid', startedAt: 20, deviceGeneration: { videoGeneration: 3, controllerGeneration: 4 } });
  assert.deepEqual(await service.request('records.rounds', { runId }), []);
  emit({ type: 'run.stopped', report });
  const [summary] = await service.request('records.rounds', { runId });
  assert.deepEqual([summary.round, summary.kind, summary.startedAt, summary.outcome], [0, 'tid', 20, 'deviceLost']);
  assert.deepEqual(await service.request('records.stopReport', { runId, round: 0 }), report);
  await service.request('records.export', { runId, round: 0 });
  const text = await fs.readFile(destination, 'utf8');
  assert.match(text, /controllerNeutral,candidateRefs/);
  assert.match(text, /CONTROLLER_LOST.*no connection.*release manually/);
  assert.match(text, /snapshotId.*reference.*evidence/);
});

test('records and logs defer shutdown until confirmed saves finish and cancel open transfers', async t => {
  const root = await temporaryDirectory(t);
  const target = path.join(root, 'confirmed.csv');
  const logTarget = path.join(root, 'confirmed.log');
  const entered = Promise.withResolvers();
  const allowOpen = Promise.withResolvers();
  const activity = createActivityCoordinator();
  const { service, emit } = fixture({ activity,
    showSaveDialog: async (_parent, data) => data.defaultPath.endsWith('.csv') ? { filePath: target } : { filePath: logTarget },
    fileSystem: { ...fs, async open(file, ...args) {
      if (path.dirname(file) === root && path.basename(file).startsWith('.logs-')) {
        entered.resolve();
        await allowOpen.promise;
      }
      return fs.open(file, ...args);
    } },
  });
  const summary = round();
  emit({ type: 'run.started', runId: summary.runId });
  emit({ type: 'round.started', summary });
  const search = service.getCandidateArchive().beginActive({ ...summary, snapshotId: 'pinned' });
  search.append([{ adv: 10, species: 387, pid: 'DEADBEEF', ec: 'A0AAAA00' }]);
  log(emit, 'session fault', 'warn');
  const writing = service.request('records.export', { ...summary, operationId: 'saving-1' });
  await entered.promise;
  assert.equal(activity.getSnapshot().blockers[0].stage, 'saving');
  assert.deepEqual(await service.request('records.cancelTransfer', { operationId: 'saving-1' }), { cancelled: false });
  assert.deepEqual(await service.request('records.clear'), { cleared: 1 });
  assert.deepEqual(await service.request('records.snapshots', summary), []);
  search.append([{ adv: 20, species: 387, pid: 'FEEDFACE', ec: 'B0BBBB00' }]);
  const pendingLog = service.request('logs.export', { operationId: 'preparing-2' });
  const shutdown = activity.acquireExclusive('shutdown', { drain: service.close });
  assert.equal(shutdown.ok, true);
  assert.deepEqual(await pendingLog, { cancelled: true });
  let closed = false;
  void shutdown.done.then(() => { closed = true; });
  await Promise.resolve();
  assert.equal(closed, false);
  allowOpen.resolve();
  await shutdown.done;
  assert.deepEqual(await writing, { path: target, rows: 1 });
  const csv = await fs.readFile(target, 'utf8');
  assert.match(csv, /hunt:1,1,.*DEADBEEF/);
  assert.doesNotMatch(csv, /FEEDFACE/);
  assert.deepEqual(await fs.readdir(root), ['confirmed.csv']);
});
