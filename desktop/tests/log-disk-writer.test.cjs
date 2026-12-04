const assert = require('node:assert/strict');
const fs = require('node:fs/promises');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');
const { createLogDiskWriter } = require('../src/log-disk-writer.cjs');

const day = (date, hour = 0, minute = 0) => new Date(2026, 5, date, hour, minute).getTime();
const entry = text => ({ source: 'app', level: 'info', text });
const ioError = code => Object.assign(new Error(code), { code });

async function fixture(t) {
  const logDirectory = await fs.mkdtemp(path.join(os.tmpdir(), 'bdsp log disk '));
  const writers = [];
  t.after(async () => {
    await Promise.all(writers.map(writer => writer.close()));
    await fs.rm(logDirectory, { recursive: true, force: true });
  });
  return {
    add: options => {
      const writer = createLogDiskWriter({ logDirectory, ...options });
      writers.push(writer);
      return writer;
    },
    put: (name, text) => fs.writeFile(path.join(logDirectory, name), text),
    read: name => fs.readFile(path.join(logDirectory, name), 'utf8'),
  };
}

test('locked and concurrently deleted old files do not pause or block append, and cleanup retries', { timeout: 5_000 }, async t => {
  const f = await fixture(t);
  for (const name of ['run_2026-06-01.log', 'run_2026-06-02.log', 'run_2026-06-03.log']) await f.put(name, 'old');
  const warning = Promise.withResolvers();
  const recovered = Promise.withResolvers();
  const warnings = [];
  let locked = true;
  const writer = f.add({ clock: () => day(12), retryMs: 10,
    onLogError(message) { warnings.push(message); warning.resolve(); },
    onChange(settings) { if (!locked && !settings.retentionWarning) recovered.resolve(); },
    fileSystem: { ...fs, async unlink(filename) {
      const name = path.basename(filename);
      if (locked && name.endsWith('01.log')) throw ioError('EBUSY');
      if (locked && name.endsWith('02.log')) throw ioError('EPERM');
      if (name.endsWith('03.log')) {
        await fs.unlink(filename);
        throw ioError('ENOENT');
      }
      await fs.unlink(filename);
    } },
  });
  writer.saveLog(entry('still saved'));
  await writer.flush();
  await warning.promise;
  const settings = await writer.getSettings();
  assert.equal(settings.autoSave, true);
  assert.match(settings.retentionWarning, /EBUSY|EPERM/);
  assert.equal(settings.writeError, undefined);
  assert.match(await f.read('run_2026-06-12.log'), /still saved/);
  await assert.rejects(f.read('run_2026-06-03.log'), { code: 'ENOENT' });
  locked = false;
  // Keep the test alive while waiting for the writer's unreferenced retry timer.
  const keepAlive = setTimeout(() => recovered.reject(new Error('cleanup retry did not run')), 2_000);
  try { await recovered.promise; }
  finally { clearTimeout(keepAlive); }
  assert.equal(warnings.length, 1);
  await assert.rejects(f.read('run_2026-06-01.log'), { code: 'ENOENT' });
  await assert.rejects(f.read('run_2026-06-02.log'), { code: 'ENOENT' });
});

test('two instances keep every append across midnight while a stale cleanup enumerates', { timeout: 5_000 }, async t => {
  const f = await fixture(t);
  await f.put('run_2026-06-05.log', 'expires at midnight');
  await f.put('run_2026-06-06.log', 'still inside cutoff');
  await f.put('run_2026-06-13.log', 'future must survive');
  const entered = Promise.withResolvers();
  const continueCleanup = Promise.withResolvers();
  const sawNewDay = Promise.withResolvers();
  let now = day(11, 23, 59);
  let scans = 0;
  const a = f.add({ clock: () => now, fileSystem: { ...fs, async readdir(...args) {
    if (++scans === 1) {
      entered.resolve();
      await continueCleanup.promise;
    }
    const listing = await fs.readdir(...args);
    if (scans === 2) sawNewDay.resolve();
    return listing;
  } } });
  await entered.promise;
  a.saveLog(entry('first before midnight\ncontinued'));
  await a.flush();
  now = day(12);
  const b = f.add({ clock: () => now });
  a.saveLog(entry('first after midnight'));
  b.saveLog(entry('second after midnight'));
  await Promise.all([a.flush(), b.flush()]);
  continueCleanup.resolve();
  await sawNewDay.promise;
  const before = await f.read('run_2026-06-11.log');
  assert.match(before, /first before midnight\n.*continued\n$/);
  const after = await f.read('run_2026-06-12.log');
  assert.match(after, /first after midnight\n/);
  assert.match(after, /second after midnight\n/);
  assert.equal(await f.read('run_2026-06-13.log'), 'future must survive');
  assert.equal(await f.read('run_2026-06-06.log'), 'still inside cutoff');
});

test('directory listing failure still allows writes, append failure pauses and reenabling restores writes', { timeout: 5_000 }, async t => {
  const f = await fixture(t);
  let failed = false;
  const warned = Promise.withResolvers();
  const writer = f.add({ clock: () => day(12), onLogError: () => warned.resolve(), fileSystem: {
    ...fs, async readdir() { throw ioError('EPERM'); },
    async appendFile(...args) { if (failed) throw ioError('ENOSPC'); return fs.appendFile(...args); },
  } });
  writer.saveLog(entry('written despite readdir'));
  await writer.flush();
  await warned.promise;
  assert.match(await f.read('run_2026-06-12.log'), /written despite readdir/);
  failed = true;
  writer.saveLog(entry('append fails'));
  await writer.flush();
  assert.equal((await writer.getSettings()).autoSave, false);
  assert.match((await writer.getSettings()).writeError, /ENOSPC/);
  failed = false;
  await writer.updateSettings({ autoSave: true });
  writer.saveLog(entry('written again'));
  await writer.flush();
  assert.equal((await writer.getSettings()).writeError, undefined);
  assert.match(await f.read('run_2026-06-12.log'), /written again/);
});
