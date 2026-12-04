const assert = require('node:assert/strict');
const { existsSync } = require('node:fs');
const { mkdtemp, mkdir, readFile, readdir, rm, watch, writeFile } = require('node:fs/promises');
const { tmpdir } = require('node:os');
const path = require('node:path');
const { test } = require('node:test');
const { setImmediate: yieldNow } = require('node:timers/promises');
const { RuntimeClient, runtimeExecutable } = require('../runtime-client.cjs');
const { createStaticJobs, prepareFilter } = require('../static-jobs.cjs');

const QUERY = {
  seed0: '1234567887654321', seed1: '8765432112345678', species: 387,
  initialAdv: 0, extraAdv: 9, offset: 0, lead: 'none', filter: {},
};

// PokeFinder static8.json generate[0] (Turtwig), revision
// 2d5c6afed9240f2bdb98634b5b8b1fab352aefa5. EC and PID are formatted in hex.
const TURTWIG = [
  [0, '220345D0', '2203506A', [4, 23, 15, 30, 19, 26], 'none'],
  [1, '8FD266FA', '923455C4', [23, 15, 30, 19, 26, 18], 'none'],
  [2, '2203506A', '2AA1BF97', [15, 30, 19, 26, 18, 25], 'none'],
  [3, '923455C4', 'B6D8F98F', [30, 19, 26, 18, 25, 27], 'none'],
  [4, '2AA1BF97', '0EE07F3E', [19, 26, 18, 25, 27, 16], 'none'],
  [5, 'B6D8F98F', 'BECA8153', [26, 18, 25, 27, 16, 12], 'none'],
  [6, '0EE07F3E', '1930DC1A', [18, 25, 27, 16, 12, 0], 'none'],
  [7, 'BECA8153', 'E8D55A32', [25, 27, 16, 12, 0, 15], 'none'],
  [8, '1930DC1A', '6541C199', [27, 16, 12, 0, 15, 29], 'none'],
  [9, 'E8D55A32', '0FEB047B', [16, 12, 0, 15, 29, 20], 'none'],
];

const fixtureFields = row => [row.adv, row.ec, row.pid, row.ivs, row.shiny];
const executable = runtimeExecutable({ packaged: false });
const nativeOptions = { skip: existsSync(executable) ? false : 'Run desktop runtime:prepare for the native fixtures' };
const nativeClient = () => new RuntimeClient({ executable });

function deferred() {
  let resolve;
  const promise = new Promise(done => { resolve = done; });
  return { promise, resolve };
}

function service(t, createClient, showSaveDialog = async () => ({ canceled: true }), adapters = {}) {
  const done = new Map();
  const events = [];
  const jobs = createStaticJobs({
    createClient, showSaveDialog, ...adapters,
    emit(event) {
      events.push(event);
      if (event.done) done.get(event.jobId)?.resolve(event);
    },
  });
  t.after(() => jobs.close());
  const generate = (overrides = {}) => {
    const { jobId } = jobs.generate({ query: { ...QUERY, ...overrides } });
    const completion = deferred();
    done.set(jobId, completion);
    return { jobId, completion: completion.promise };
  };
  return { jobs, events, generate };
}

const page = (jobs, jobId, extra = {}) => jobs.page({ jobId, offset: 0, limit: 20, ...extra });

function row(advances, overrides = {}) {
  return {
    advances, ec: 'ABCDEFAB', pid: '89FABCDF', ivs: [4, 23, 15, 30, 19, 26], stats: [20, 12, 12, 11, 12, 8],
    shiny: 0, height: 124, weight: 99, characteristic: 20, nature: 22, ability: 0, gender: 0, ...overrides,
  };
}

const fake = call => ({ call, terminate() {}, async close() {} });

async function directory(t) {
  const dir = await mkdtemp(path.join(tmpdir(), 'bdsp-static-test-'));
  t.after(() => rm(dir, { recursive: true, force: true, maxRetries: 3 }));
  return dir;
}

test('native PokeFinder Turtwig reproduces the first ten complete fixture keys', nativeOptions, async t => {
  const { jobs, generate, events } = service(t, nativeClient);
  const job = generate();
  assert.deepEqual(await job.completion, {
    type: 'static.progress', jobId: job.jobId, scanned: 10, range: 10, matched: 10, done: true,
    appliedProfile: { version: 'BD', tid: 12345, sid: 54321 },
  });
  assert.equal(events[0].scanned, 0);
  const result = await page(jobs, job.jobId);
  assert.deepEqual(result.rows.map(fixtureFields), TURTWIG);
  assert.deepEqual(result.rows.map(r => r.characteristic), [
    '好奇心强', '身体强壮', '以力气大为傲', '非常喜欢吃东西', '争强好胜',
    '做事万无一失', '顽强不屈', '有点容易生气', '逃得快', '有一点点固执',
  ]);
  assert.equal(result.rows[7].gender, 'female');
  assert.equal(result.total, 10);
  assert.equal(result.scanned, 10);
});

test('native filters use actual stats, characteristic, shiny, and mixed AND/OR groups', nativeOptions, async t => {
  const { jobs, generate } = service(t, nativeClient);
  const job = generate({
    filter: { statMin: [21, null, null, null, null, null], gender: 'male' },
    groups: [
      { characteristics: ['好奇心强', '做事万无一失', '有点容易生气'], statMax: [null, null, null, 9, null, null] },
      { ability: 0, statMin: [null, null, null, null, null, 9] },
      { height: [147, 147], natures: ['固执'] },
    ],
  });
  assert.equal((await job.completion).matched, 4);
  const result = await page(jobs, job.jobId);
  assert.deepEqual(result.rows.map(r => [r.adv, r.matchedGroups]), [[3, [1]], [5, [0, 2]], [8, [1]], [9, [1]]]);
  for (const [species, shiny] of [[387, 'star'], [491, 'square']]) {
    const shinyJob = generate({ species, initialAdv: 810, extraAdv: 0, filter: { shiny } });
    assert.equal((await shinyJob.completion).matched, 1);
    assert.equal((await page(jobs, shinyJob.jobId)).rows[0].shiny, shiny);
  }
});

test('native calls support one frame, offset without renumbering, SP targets and hidden ability', nativeOptions, async t => {
  const { jobs, generate } = service(t, nativeClient);
  const offset = generate({ initialAdv: 3, extraAdv: 0, offset: 6 });
  assert.equal((await offset.completion).scanned, 1);
  assert.deepEqual((await page(jobs, offset.jobId)).rows.map(fixtureFields), [[3, ...TURTWIG[9].slice(1)]]);
  const sp = generate({ species: 484, extraAdv: 0, lead: 'synchronize', syncNature: '胆小' });
  assert.equal((await sp.completion).matched, 1);
  assert.equal((await page(jobs, sp.jobId)).rows[0].nature, '胆小');
  const heatranGenders = [];
  for (const leadGender of ['female', 'male']) {
    const charm = generate({ species: 485, extraAdv: 9, lead: 'cuteCharm', leadGender });
    assert.equal((await charm.completion).matched, 10);
    heatranGenders.push((await page(jobs, charm.jobId)).rows.map(r => r.gender));
  }
  assert.notDeepEqual(...heatranGenders);
  const ability = generate({ species: 377, extraAdv: 0, filter: { ability: 2 } });
  assert.equal((await ability.completion).matched, 1);
  assert.equal((await page(jobs, ability.jobId)).rows[0].ability, 2);
});

test('natively spans inclusive batches at 4095/4096/4097 with a nonzero Offset', nativeOptions, async t => {
  const { jobs, generate } = service(t, nativeClient);
  const job = generate({ extraAdv: 4097, offset: 7 });
  assert.equal((await job.completion).matched, 4098);
  const actual = (await page(jobs, job.jobId, { offset: 4095 })).rows;
  assert.deepEqual(actual.map(r => r.adv), [4095, 4096, 4097]);
  const single = generate({ initialAdv: 4095, extraAdv: 2, offset: 7 });
  assert.equal((await single.completion).matched, 3);
  assert.deepEqual((await page(jobs, single.jobId)).rows, actual);
});

test('sends bounded inclusive batches and accepts legacy query bounds', async t => {
  const calls = [];
  const { jobs, generate } = service(t, () => fake(async (method, payload) => {
    assert.equal(method, 'static.generate');
    calls.push(payload);
    return [row(payload.initialAdvances)];
  }));
  const job = generate({ initialAdv: 10_000_000, offset: 1_000_000, extraAdv: 4096, species: 249, lead: 'cuteCharm' });
  assert.equal((await job.completion).scanned, 4097);
  assert.deepEqual(calls.map(req => [req.initialAdvances, req.maxAdvances, req.offset]), [[10_000_000, 4095, 1_000_000], [10_004_096, 0, 1_000_000]]);
  assert.equal(calls[0].target, 'Lugia');
  assert.equal(calls[0].lead, 25);
  assert.deepEqual(calls[0].profile, { version: 'SP', tid: 12345, sid: 54321 });
  const big = generate({ extraAdv: 1_000_000_000 });
  jobs.cancel(big);
  assert.equal((await big.completion).range, 1_000_000_001);
  assert.throws(() => generate({ extraAdv: 1_000_000_001 }), /追加帧/);
  assert.throws(() => generate({ seed0: '0', seed1: '0000' }), /不能同时为 0/);
  assert.throws(() => generate({ groups: [{ statMin: [2, null, null, null, null, null], statMax: [1, null, null, null, null, null] }] }), /能力值下限/);
});

test('sort is stable across pages including numeric IVs and 32-bit PID/EC, and finds first prefix in result order', async t => {
  const specs = [
    { shiny: 2, ivs: [1, 0, 0, 0, 0, 0], pid: 'ABC12345', ec: 'F2000000' },
    { shiny: 1, ivs: [1, 0, 0, 0, 0, 5], pid: '00000002', ec: '00000006' },
    { shiny: 0, ivs: [3, 0, 0, 0, 0, 1], pid: 'ABC2ABCD', ec: 'E2000000' },
    { shiny: 1, ivs: [2, 0, 0, 0, 0, 4], pid: 'FF000000', ec: '00000002' },
  ];
  const { jobs, generate } = service(t, () => fake(async () => specs.map((spec, adv) => row(adv, spec))));
  const job = generate({ extraAdv: 3 });
  await job.completion;
  const values = async (key, dir) => (await page(jobs, job.jobId, { sort: { key, dir } })).rows.map(r => r.adv);
  assert.deepEqual(await values('adv', -1), [3, 2, 1, 0]);
  assert.deepEqual(await values('shiny', -1), [0, 1, 3, 2]);
  assert.deepEqual(await values('iv0', 1), [0, 1, 3, 2]);
  assert.deepEqual(await values('iv5', 1), [0, 2, 3, 1]);
  assert.deepEqual(await values('ivsum', -1), [1, 3, 2, 0]);
  assert.deepEqual(await values('pid', 1), [1, 0, 2, 3]);
  assert.deepEqual(await values('ec', -1), [0, 2, 1, 3]);
  assert.deepEqual(await values('nature', -1), [0, 1, 2, 3]);
  const sort = { key: 'ivsum', dir: -1 };
  const match = await page(jobs, job.jobId, { sort, findPrefix: ' abc ', limit: 0 });
  assert.equal(match.foundIndex, 2);
  assert.deepEqual(match.rows, []);
  assert.equal((await page(jobs, job.jobId, { sort, offset: 2, limit: 1 })).rows[0].adv, 2);
  assert.equal((await page(jobs, job.jobId, { findPrefix: 'f200', limit: 0 })).foundIndex, 0);
  assert.equal((await page(jobs, job.jobId, { findPrefix: 'anything' })).foundIndex, undefined);
});

test('cancellation emits one terminal and permits retry while the old response is pending', async t => {
  const oldReply = deferred();
  const entered = deferred();
  let created = 0;
  let terminated = 0;
  let closed = 0;
  const { jobs, generate, events } = service(t, () => {
    if (created++) return fake(async (_method, { initialAdvances }) => [row(initialAdvances)]);
    return {
      call() { entered.resolve(); return oldReply.promise; },
      terminate() { terminated++; },
      async close() { closed++; },
    };
  });
  const old = generate();
  await entered.promise;
  assert.throws(() => generate(), /正在进行/);
  jobs.cancel(old);
  assert.equal((await old.completion).cancelled, true);
  const next = generate({ initialAdv: 100 });
  assert.equal((await next.completion).matched, 1);
  oldReply.resolve([row(0)]);
  await yieldNow();
  assert.equal(terminated, 1);
  assert.equal(closed, 1);
  assert.equal(events.filter(event => event.jobId === old.jobId && event.done).length, 1);
  assert.equal((await page(jobs, old.jobId)).total, 0);
  assert.equal((await page(jobs, next.jobId)).rows[0].adv, 100);
});

test('native errors end the task with a diagnostic and leave no exportable result', async t => {
  const { jobs, generate } = service(t, () => new RuntimeClient({ executable: path.join(__dirname, 'missing-poke-runtime.exe') }));
  const job = generate();
  assert.match((await job.completion).error, /找不到 poke-runtime\.exe/);
  assert.equal((await page(jobs, job.jobId)).total, 0);
  await assert.rejects(jobs.export({ jobId: job.jobId, format: 'csv' }), /已完成/);
});

test('exports every row across pages atomically, with CSV and tab-separated TXT', async t => {
  const dir = await directory(t);
  const parent = {};
  let destination = path.join(dir, 'existing.csv');
  let chosen;
  let authorizeSave = true;
  const { jobs, generate } = service(t, () => fake(async (_method, { initialAdvances, maxAdvances }) => (
    Array.from({ length: maxAdvances + 1 }, (_, i) => row(initialAdvances + i))
  )), async (window, options) => {
    assert.equal(window, parent);
    chosen = options;
    return authorizeSave ? { canceled: false, filePath: destination } : { canceled: true, filePath: destination };
  });
  await writeFile(destination, 'original');
  const job = generate({ extraAdv: 1100 });
  await job.completion;
  assert.equal((await page(jobs, job.jobId, { limit: 2 })).rows.length, 2);
  authorizeSave = false;
  assert.deepEqual(await jobs.export({ jobId: job.jobId, format: 'csv' }, parent), { cancelled: true });
  assert.equal(await readFile(destination, 'utf8'), 'original');
  authorizeSave = true;
  assert.deepEqual(await jobs.export({ jobId: job.jobId, format: 'csv' }, parent), { path: destination, rows: 1101 });
  assert.deepEqual(chosen.filters[0].extensions, ['csv']);
  const csv = (await readFile(destination, 'utf8')).trimEnd().split('\r\n');
  assert.equal(csv.length, 1102);
  assert.ok(csv[0].startsWith('\uFEFFAdv,异色'));
  assert.match(csv[1], /^0,,自大,好奇心强,/);
  assert.match(csv.at(-1), /^1100,/);
  destination = path.join(dir, 'result.txt');
  assert.equal((await jobs.export({ jobId: job.jobId, format: 'txt' }, parent)).rows, 1101);
  assert.match(await readFile(destination, 'utf8'), /^Adv\t异色\t性格\t个性\tHP/);
  assert.deepEqual((await readdir(dir)).sort(), ['existing.csv', 'result.txt']);
});

test('replacement, cancellation, and service close discard pending exports before commit', async t => {
  const dir = await directory(t);
  const destination = path.join(dir, 'existing.csv');
  await writeFile(destination, 'original');
  const gates = [];
  const { jobs, generate } = service(t, () => fake(async () => [row(0)]), () => {
    const gate = deferred();
    gates.push(gate);
    return gate.promise;
  });
  let job = generate();
  await job.completion;
  let saving = jobs.export({ jobId: job.jobId, format: 'csv' });
  jobs.cancel(job);
  gates.shift().resolve({ canceled: false, filePath: destination });
  assert.deepEqual(await saving, { cancelled: true });
  saving = jobs.export({ jobId: job.jobId, format: 'csv' });
  job = generate();
  gates.shift().resolve({ canceled: false, filePath: destination });
  assert.deepEqual(await saving, { cancelled: true });
  await job.completion;
  saving = jobs.export({ jobId: job.jobId, format: 'csv' });
  await jobs.close();
  gates.shift().resolve({ canceled: false, filePath: destination });
  assert.deepEqual(await saving, { cancelled: true });
  assert.equal(await readFile(destination, 'utf8'), 'original');
  assert.deepEqual(await readdir(dir), ['existing.csv']);
});

test('closing during confirmed saving awaits atomically replacing the destination', async t => {
  const dir = await directory(t);
  const destination = path.join(dir, 'existing.csv');
  await writeFile(destination, 'original');
  const { jobs, generate } = service(t, () => fake(async (_method, { initialAdvances, maxAdvances }) => (
    Array.from({ length: maxAdvances + 1 }, (_, i) => row(initialAdvances + i))
  )), async () => ({ canceled: false, filePath: destination }));
  const job = generate({ extraAdv: 99_999 });
  await job.completion;
  const watcher = watch(dir, { signal: AbortSignal.timeout(2000) });
  const temporaryFile = (async () => {
    for await (const event of watcher) {
      if (event.filename?.endsWith('.tmp')) return;
    }
  })();
  const saving = jobs.export({ jobId: job.jobId, format: 'csv', operationId: 'confirmed-save' });
  await temporaryFile;
  assert.equal(jobs.getBusyActivities().find(item => item.id === 'confirmed-save')?.stage, 'saving');
  assert.deepEqual(jobs.cancelTransfer('confirmed-save'), { cancelled: false });
  const nextJob = generate({ extraAdv: 0 });
  await nextJob.completion;
  assert.equal((await page(jobs, nextJob.jobId)).total, 1);
  await jobs.close();
  assert.deepEqual(await saving, { path: destination, rows: 100_000 });
  assert.match(await readFile(destination, 'utf8'), /\r\n99999,/);
  assert.deepEqual(await readdir(dir), ['existing.csv']);
});

test('commit failure preserves existing destination content and removes temporary file', async t => {
  const dir = await directory(t);
  const destination = path.join(dir, 'existing.csv');
  await mkdir(destination);
  const nested = path.join(destination, 'original.txt');
  await writeFile(nested, 'original');
  const { jobs, generate } = service(t, () => fake(async () => [row(0)]), async () => ({ canceled: false, filePath: destination }));
  const job = generate();
  await job.completion;
  await assert.rejects(jobs.export({ jobId: job.jobId, format: 'csv' }));
  assert.deepEqual(await readdir(dir), ['existing.csv']);
  assert.equal(await readFile(nested, 'utf8'), 'original');
});


test('copies selected Adv from the 205-row final page and all rows in generated order with real stats', nativeOptions, async t => {
  let clipboard = '';
  const { jobs, generate } = service(t, nativeClient, undefined, { writeClipboard: value => { clipboard = value; } });
  const job = generate({ extraAdv: 204 });
  assert.equal((await job.completion).matched, 205);
  const last = await page(jobs, job.jobId, { offset: 200 });
  assert.deepEqual(last.rows.map(record => record.adv), [200, 201, 202, 203, 204]);
  const first = (await page(jobs, job.jobId)).rows[0];
  assert.deepEqual(first.stats, [20, 12, 12, 11, 12, 8]);
  assert.deepEqual(await jobs.copy({ jobId: job.jobId, adv: 204 }), { rows: 1 });
  assert.deepEqual(clipboard.trimEnd().split('\r\n').slice(1).map(line => Number(line.split('\t')[0])), [204]);
  assert.deepEqual(await jobs.copy({ jobId: job.jobId }), { rows: 205 });
  assert.deepEqual(clipboard.trimEnd().split('\r\n').slice(1).map(line => Number(line.split('\t')[0])),
    Array.from({ length: 205 }, (_, i) => i));
});

test('loads, replaces and deletes saved filter presets and prefers raw characteristic IDs', async t => {
  const none = prepareFilter({ shiny: 'none', gender: 'genderless', ability: 2, characteristics: ['坏数据'], characteristicIds: [26] });
  const accepted = row(0, { shiny: 0, gender: 2, ability: 2, characteristic: 26 });
  assert.equal(none.matches(accepted), true);
  assert.equal(none.matches({ ...accepted, shiny: 1 }), false);
  assert.equal(none.matches({ ...accepted, characteristic: 29 }), false);
  assert.equal(prepareFilter({ characteristics: ['有一点点爱慕虚荣'] }).matches(accepted), true);
  assert.throws(() => prepareFilter({ characteristicIds: [30] }), /个性/);
  let stored;
  const adapters = { loadPresets: () => stored, persistPresets: value => { stored = value; } };
  const { jobs } = service(t, undefined, undefined, adapters);
  const saved = { name: '能力筛选', filter: { statMin: [20, null, null, null, null, null] }, groups: [{ shiny: 'square' }] };
  assert.deepEqual(await jobs.getPresets(), []);
  assert.deepEqual(await jobs.savePreset(saved), [saved]);
  const { jobs: restarted } = service(t, undefined, undefined, adapters);
  assert.deepEqual(await restarted.getPresets(), [saved]);
  const modified = { ...saved, groups: [] };
  assert.deepEqual(await restarted.savePreset(modified), [modified]);
  assert.deepEqual(await restarted.deletePreset({ name: saved.name }), []);
  assert.deepEqual(stored, []);
});


test('the 5,000,001st match rejects the scan and preserves the completed table', async t => {
  const gate = deferred();
  const { jobs, generate } = service(t, () => fake(async (_method, { initialAdvances, maxAdvances }) => {
    if (initialAdvances === 10) await gate.promise;
    const batch = new Array(maxAdvances + 1);
    // Exercise the complete packing/scan path without leaving a test allocation
    // behind for every generated native row.
    batch[Symbol.iterator] = function* () {
      const item = row(initialAdvances);
      for (let index = 0; index < batch.length; index++) {
        item.advances = initialAdvances + index;
        yield item;
      }
    };
    return batch;
  }));
  const first = generate({ extraAdv: 2 });
  assert.equal((await first.completion).matched, 3);
  const wide = generate({ initialAdv: 10, extraAdv: 5_000_000 });
  assert.equal((await page(jobs, first.jobId)).total, 3);
  assert.ok(jobs.getBusyActivities().find(item => item.id === wide.jobId));
  gate.resolve();
  const failure = await wide.completion;
  assert.deepEqual(failure.errorDetails, { code: 'STATIC_RESULT_CAP_EXCEEDED', limit: 5_000_000, guidance: '请缩小搜索范围或增加筛选条件。' });
  assert.equal(failure.scanned, 5_000_001);
  assert.equal((await page(jobs, wide.jobId)).total, 0);
  assert.equal((await page(jobs, first.jobId)).total, 3);
  const cancelled = generate();
  jobs.cancel(cancelled);
  assert.equal((await cancelled.completion).cancelled, true);
  assert.equal((await page(jobs, first.jobId)).total, 3);
});

test('exact PID filters by equality and the applied trainer/game metadata reaches page and transfers', async t => {
  const dir = await directory(t);
  const destination = path.join(dir, 'exact-pid.csv');
  let calledProfile;
  let clipboard;
  const { jobs, generate } = service(t, () => fake(async (_method, options) => {
    calledProfile = options.profile;
    return [row(0, { pid: '0BADBEE0', ec: '0BADBEEF' }), row(1, { pid: '0BADBEEF' })];
  }), async () => ({ canceled: false, filePath: destination }), { writeClipboard: text => { clipboard = text; } });
  const profile = { version: 'SP', tid: 17, sid: 65_535 };
  assert.throws(() => generate({ pid: 'BADBEEF' }), /8/);
  assert.throws(() => generate({ profile: { sid: 65_536 } }), /SID/);
  const job = generate({ extraAdv: 1, pid: '0badbeef', profile });
  const completion = await job.completion;
  const applied = { ...profile, pid: '0BADBEEF' };
  assert.deepEqual(calledProfile, profile);
  assert.deepEqual(completion.appliedProfile, applied);
  const result = await page(jobs, job.jobId);
  assert.deepEqual(result.appliedProfile, applied);
  assert.deepEqual(result.rows.map(item => item.adv), [1]);
  await jobs.copy({ jobId: job.jobId });
  assert.match(clipboard, /\tSP\t17\t65535\t0BADBEEF\r\n$/);
  await jobs.export({ jobId: job.jobId, format: 'csv' });
  assert.match(await readFile(destination, 'utf8'), /,SP,17,65535,0BADBEEF\r\n$/);
});
