const assert = require('node:assert/strict');
const { createHash } = require('node:crypto');
const { once } = require('node:events');
const fs = require('node:fs/promises');
const http = require('node:http');
const os = require('node:os');
const path = require('node:path');
const test = require('node:test');
const { crc32, deflateRawSync } = require('node:zlib');
const { createUpdater, releasePlan } = require('../src/updater-service.cjs');
const { createActivityCoordinator } = require('../src/activity-coordinator.cjs');
const { readJson, runTransaction, transactionPaths, writeJson } = require('../src/updater-install.cjs');

const CURRENT = '0.1.0';
const NEXT = '0.1.1';
const FULL = `Auto-BDSP-RNG-${NEXT}-win-x64.zip`;
const PATCH = `Auto-BDSP-RNG-${CURRENT}-to-${NEXT}-win-x64.update.zip`;
const RELEASE = 'https://github.com/XiaoyuBook/auto-bdsp-rng/releases';
const EXE = 'Auto-BDSP-RNG.exe';
const APP = 'resources/app/package.json';
const MAIN = 'resources/app/desktop/main.cjs';
const FRONTEND = 'resources/app/frontend/dist/index.html';
const NATIVE = 'resources/runtime/poke-runtime.exe';
const DROPPED = 'resources/app/desktop/old.cjs';
const sha = bytes => createHash('sha256').update(bytes).digest('hex');
const appManifest = version => JSON.stringify({ name: 'auto-bdsp-rng-desktop', main: 'desktop/main.cjs', version });

function zip(files) {
  const parts = [];
  const index = [];
  let offset = 0;
  for (const [filename, value] of Object.entries(files)) {
    const name = Buffer.from(filename);
    const bytes = Buffer.from(value);
    const packed = deflateRawSync(bytes);
    const checksum = crc32(bytes);
    const head = Buffer.alloc(30);
    head.writeUInt32LE(0x04034b50);
    head.writeUInt16LE(20, 4);
    head.writeUInt16LE(0x800, 6);
    head.writeUInt16LE(8, 8);
    head.writeUInt32LE(checksum, 14);
    head.writeUInt32LE(packed.length, 18);
    head.writeUInt32LE(bytes.length, 22);
    head.writeUInt16LE(name.length, 26);
    const central = Buffer.alloc(46);
    central.writeUInt32LE(0x02014b50);
    central.writeUInt16LE(20, 4);
    head.copy(central, 6, 4, 28);
    central.writeUInt32LE(offset, 42);
    offset += head.length + name.length + packed.length;
    parts.push(head, name, packed);
    index.push(central, name);
  }
  const central = Buffer.concat(index);
  const end = Buffer.alloc(22);
  end.writeUInt32LE(0x06054b50);
  end.writeUInt16LE(index.length / 2, 8);
  end.writeUInt16LE(index.length / 2, 10);
  end.writeUInt32LE(central.length, 12);
  end.writeUInt32LE(offset, 16);
  return Buffer.concat([...parts, central, end]);
}

function full(extra = {}) {
  const files = { '': '', [EXE]: 'new exe', [APP]: appManifest(NEXT), [MAIN]: 'new main',
    [FRONTEND]: 'new renderer', [NATIVE]: 'new native', 'script/keep.ecs': 'discard nested copy', 'resources/app/script/keep.ecs': 'new bundled copy', ...extra };
  return zip(Object.fromEntries(Object.entries(files).map(([name, value]) => [`Auto-BDSP-RNG-${NEXT}-win-x64/${name}`, value])));
}

function patch(editManifest = () => {}, editPayload = () => {}) {
  const originals = { [APP]: appManifest(CURRENT), [MAIN]: 'old main' };
  const changed = { [APP]: appManifest(NEXT), [MAIN]: 'new main' };
  const manifest = { schema_version: 1, application: 'auto-bdsp-rng-desktop', platform: 'windows-x64',
    from_version: CURRENT, to_version: NEXT, files: Object.entries(changed).map(([file, text]) => ({
      path: file, size: Buffer.byteLength(text), sha256: sha(text), previous_sha256: sha(originals[file]),
    })), remove: [{ path: DROPPED, sha256: sha('obsolete') }] };
  editManifest(manifest);
  editPayload(changed);
  return zip({ 'update.json': JSON.stringify(manifest), ...Object.fromEntries(Object.entries(changed).map(([file, text]) => [`payload/${file}`, text])) });
}

function asset(name, bytes, digest = sha(bytes)) {
  return { name, size: bytes.length, digest: `sha256:${digest}`, browser_download_url: `${RELEASE}/download/v${NEXT}/${name}` };
}

async function fixture(t, { archives = {}, assets, confirmation = 0, canInstallNow = () => true } = {}) {
  const root = await fs.mkdtemp(path.join(os.tmpdir(), 'bdsp updater '));
  t.after(() => fs.rm(root, { recursive: true, force: true, maxRetries: 5, retryDelay: 25 }));
  const install = path.join(root, 'install');
  const userData = path.join(root, 'User Data');
  const calls = { downloads: [], prompts: [], events: [], quit: 0, checks: 0, launches: [], urls: [] };
  const userFiles = { 'script/keep.ecs': '玩家脚本', 'lib/my.ecs': '库', 'ImgLabel/Custom.IL': '玩家眼图',
    'seed-config/settings.json': '{}', 'resources/app/script/ImgLabel/custom.IL': '自定义',
    'resources/app/script/keep.ecs': '我的修改' };
  async function put(base, name, content) {
    const file = path.join(base, name);
    await fs.mkdir(path.dirname(file), { recursive: true });
    await fs.writeFile(file, content);
  }
  for (const [name, text] of Object.entries({ [APP]: appManifest(CURRENT), [MAIN]: 'old main', [EXE]: 'old exe',
    [FRONTEND]: 'old renderer', [NATIVE]: 'old native', [DROPPED]: 'obsolete', ...userFiles })) await put(install, name, text);
  await put(userData, 'seed-config/eye.png', 'saved eye');
  await put(userData, 'controller-keymap.json', 'saved settings');
  const server = http.createServer((request, response) => {
    if (request.url === '/releases') {
      calls.checks++;
      response.end(JSON.stringify([{ tag_name: `v${NEXT}`, body: '新版说明', assets: assets ??
        Object.entries(archives).map(([name, bytes]) => asset(name, bytes)) }]));
    } else {
      const name = request.url.slice(1);
      calls.downloads.push(name);
      response.statusCode = archives[name] ? 200 : 404;
      response.end(archives[name]);
    }
  });
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  t.after(() => new Promise(resolve => {
    server.close(resolve);
    server.closeAllConnections();
  }));
  const url = `http://127.0.0.1:${server.address().port}`;
  function service({ version = CURRENT, argv, activity, beforeLaunch, onQuit } = {}) {
    return createUpdater({ argv, userData, canInstallNow, activity,
      app: { isPackaged: true, getPath: () => path.join(install, EXE), getVersion: () => version,
        quit: () => { calls.quit++; onQuit?.(); } },
      checkTimeoutMs: 30_000, fetchRelease: (target, options) => fetch(url + (target.startsWith('https://api.github.com/') ? '/releases' : `/${target.split('/').at(-1)}`), options),
      shell: { openExternal: value => calls.urls.push(value) },
      dialog: { showMessageBox: async (_, options) => { calls.prompts.push(options.title); return { response: confirmation }; } },
      launchHelper: async options => { calls.launches.push(options); await beforeLaunch?.(options); },
      emit: event => calls.events.push(event.status.phase),
    });
  }
  async function assertUserFiles() {
    for (const [name, text] of Object.entries(userFiles)) assert.equal(await fs.readFile(path.join(install, name), 'utf8'), text);
    assert.equal(await fs.readFile(path.join(userData, 'seed-config/eye.png'), 'utf8'), 'saved eye');
    assert.equal(await fs.readFile(path.join(userData, 'controller-keymap.json'), 'utf8'), 'saved settings');
  }
  return { service, install, userData, calls, put, assertUserFiles };
}

test('startup check follows its persisted preference and never downloads automatically', async t => {
  const f = await fixture(t, { archives: { [FULL]: full() }, confirmation: 1 });
  assert.deepEqual(await f.service().request('app.getUpdateSettings'), { autoCheck: true });
  await f.service().request('app.saveUpdateSettings', { autoCheck: false });
  const disabled = f.service();
  await disabled.startup();
  assert.equal(f.calls.checks, 0);
  assert.equal((await disabled.request('app.checkUpdate')).hasUpdate, true);
  await disabled.request('app.saveUpdateSettings', { autoCheck: true });
  const enabled = f.service();
  await enabled.startup();
  await enabled.startup();
  assert.equal(f.calls.checks, 2);
  assert.deepEqual(f.calls.prompts, ['发现新版本']);
  assert.deepEqual(f.calls.downloads, []);
});

test('incremental updates replace only managed files after confirmation and persist successful new startup', async t => {
  const f = await fixture(t, { archives: { [FULL]: full(), [PATCH]: patch() } });
  const updater = f.service();
  assert.deepEqual(await updater.request('app.checkUpdate'), { current: CURRENT, latest: NEXT, notes: '新版说明', hasUpdate: true, canInstall: true });
  assert.deepEqual(await updater.request('app.stageUpdate'), { latest: NEXT, mode: 'incremental' });
  assert.deepEqual(f.calls.downloads, [PATCH]);
  assert.equal(await fs.readFile(path.join(f.install, MAIN), 'utf8'), 'old main');
  assert.deepEqual(await updater.request('app.installUpdate'), { ok: true });
  assert.equal(f.calls.launches.length, 1);
  const job = f.calls.launches[0];
  const result = await runTransaction({ ...job, waitParent: async () => {}, launch: token => {
    const next = f.service({ version: NEXT, argv: [`--auto-bdsp-update-token=${token}`] });
    const launched = {};
    void (async () => {
      assert.equal(await next.beforeStartup(), true);
      assert.equal(next.isTrial(), true);
      await next.startup();
      const paths = transactionPaths(f.install, f.userData);
      assert.equal(await readJson(paths.marker), undefined);
      const stages = [];
      const check = name => async signal => {
        assert.equal(signal.aborted, false);
        assert.equal(await readJson(paths.marker), undefined);
        stages.push(name);
      };
      assert.equal(await next.runTrialHealthCheck({ waitRendererReady: check('renderer'), checkIpcRoundTrip: check('ipc'),
        checkRuntimeHandshake: check('runtime'), checkAutomationCapabilities: check('automation') }), true);
      assert.equal(next.isTrial(), false);
      assert.deepEqual(stages, ['renderer', 'ipc', 'runtime', 'automation']);
    })().catch(error => { launched.error = error; });
    return launched;
  } });
  assert.equal(result, 'updated');
  assert.equal(await fs.readFile(path.join(f.install, MAIN), 'utf8'), 'new main');
  assert.equal(await fs.readFile(path.join(f.install, EXE), 'utf8'), 'old exe');
  await assert.rejects(fs.access(path.join(f.install, DROPPED)), { code: 'ENOENT' });
  await f.assertUserFiles();
  assert.equal((await f.service({ version: NEXT }).request('app.getUpdateStatus')).phase, 'updated');
  assert.equal(f.calls.quit, 1);
});

test('a release-valid outer ZIP with invalid per-file digests falls back to a verified full ZIP', async t => {
  const corruptPatch = patch(() => {}, files => { files[MAIN] = 'bad main'; });
  const f = await fixture(t, { archives: { [FULL]: full(), [PATCH]: corruptPatch } });
  assert.deepEqual(await f.service().request('app.stageUpdate'), { latest: NEXT, mode: 'full' });
  assert.deepEqual(f.calls.downloads, [PATCH, FULL]);
  await f.assertUserFiles();
});

test('full update rollback restores the prior app and keeps user data after failed launch', async t => {
  const f = await fixture(t, { archives: { [FULL]: full(), [PATCH]: patch() } });
  const updater = f.service();
  assert.deepEqual(await updater.request('app.stageUpdate', { mode: 'full' }), { latest: NEXT, mode: 'full' });
  assert.deepEqual(f.calls.downloads, [FULL]);
  await updater.request('app.installUpdate');
  const job = f.calls.launches[0];
  const restarts = [];
  assert.equal(await runTransaction({ ...job, waitParent: async () => {}, launch: token => {
    restarts.push(token);
    return { exited: true };
  } }), 'rolledBack');
  assert.deepEqual(restarts, [job.token, undefined]);
  assert.equal(await fs.readFile(path.join(f.install, EXE), 'utf8'), 'old exe');
  assert.equal(await fs.readFile(path.join(f.install, MAIN), 'utf8'), 'old main');
  assert.equal((await readJson(path.join(f.install, APP))).version, CURRENT);
  assert.equal((await f.service().request('app.getUpdateStatus')).phase, 'rolledBack');
  await f.assertUserFiles();
});

test('invalid release SHA-256, traversal, and legacy ZIP cannot mutate app files', async t => {
  await t.test('published outer hash mismatch', async t => {
    const archive = full();
    const f = await fixture(t, { archives: { [FULL]: archive }, assets: [asset(FULL, archive, '0'.repeat(64))] });
    const updater = f.service();
    await assert.rejects(updater.request('app.stageUpdate'), /发布 SHA-256/);
    assert.equal((await updater.request('app.getUpdateStatus')).phase, 'error');
    await f.assertUserFiles();
  });
  await t.test('ZIP traversal', async t => {
    const f = await fixture(t, { archives: { [FULL]: full({ '../outside': 'invalid' }) } });
    await assert.rejects(f.service().request('app.stageUpdate'), /路径无效/);
    await f.assertUserFiles();
  });
  await t.test('different application in ZIP', async t => {
    const f = await fixture(t, { archives: { [FULL]: full({ [APP]: '{"name":"auto-bdsp-rng"}' }) } });
    await assert.rejects(f.service().request('app.stageUpdate'), /版本或入口/);
    assert.equal(await fs.readFile(path.join(f.install, EXE), 'utf8'), 'old exe');
  });
});

test('canceling confirmation and tampering with staged files prevent replacement', async t => {
  await t.test('native dialog cancellation', async t => {
    const f = await fixture(t, { archives: { [FULL]: full() }, confirmation: 1 });
    const updater = f.service();
    await updater.request('app.stageUpdate');
    assert.deepEqual(await updater.request('app.installUpdate'), { ok: false, cancelled: true });
    assert.equal(f.calls.launches.length, 0);
    assert.equal(f.calls.quit, 0);
  });
  await t.test('stage hash changed before confirmation', async t => {
    const f = await fixture(t, { archives: { [FULL]: full() } });
    const updater = f.service();
    await updater.request('app.stageUpdate');
    const ready = await readJson(path.join(f.userData, 'updates', 'staged.json'));
    await f.put(f.userData, `updates/stage-${ready.token}/payload/${EXE}`, 'bad exe');
    await assert.rejects(updater.request('app.installUpdate'), /暂存文件校验/);
    assert.equal(f.calls.launches.length, 0);
    assert.equal(await fs.readFile(path.join(f.install, EXE), 'utf8'), 'old exe');
  });
});

test('recovers an interrupted transaction from its journal and preserves user files', async t => {
  const f = await fixture(t, { archives: { [FULL]: full() } });
  const updater = f.service();
  await updater.request('app.stageUpdate');
  await updater.request('app.installUpdate');
  const job = f.calls.launches[0];
  const paths = transactionPaths(f.install, f.userData);
  const journal = await readJson(paths.journal);
  journal.phase = 'applying';
  journal.begun = 1;
  const op = journal.operations[0];
  op.hadOriginal = true;
  await fs.mkdir(paths.backup);
  const original = path.join(f.install, op.relative);
  const previous = await fs.readFile(original, 'utf8');
  await fs.rename(original, path.join(paths.backup, '0'));
  await fs.copyFile(path.join(job.stage, op.relative), original);
  await writeJson(paths.journal, journal);
  const launches = [];
  assert.equal(await runTransaction({ ...job, recover: true, waitParent: async () => {}, launch: token => launches.push(token) }), 'rolledBack');
  assert.deepEqual(launches, [undefined]);
  assert.equal(await fs.readFile(original, 'utf8'), previous);
  await f.assertUserFiles();
});

test('release discovery accepts eligible official assets and rejects look-alikes and unverified URLs', () => {
  const archive = full();
  const forged = { ...asset(FULL, archive), browser_download_url: `https://github.com.example/${FULL}` };
  const valid = { tag_name: `v${NEXT}`, assets: [asset(PATCH, patch()), forged] };
  const legacy = { tag_name: 'v3.4.3', assets: [asset('auto-bdsp-rng-v3.4.3-windows-x64.zip', archive)] };
  const draft = { tag_name: 'v4.0.0', draft: true, assets: [asset('Auto-BDSP-RNG-4.0.0-win-x64.zip', archive)] };
  const result = releasePlan([legacy, valid, draft], CURRENT);
  assert.equal(result.latest, NEXT);
  assert.equal(result.full, undefined);
  assert.equal(result.patch.from, CURRENT);
});


test('trial failures keep the confirmation marker absent and restore the old app with a specific reason', async t => {
  const cases = [
    ['waitRendererReady', /渲染器初始化.*未完成/, () => { throw new Error('初始化未完成'); }],
    ['checkIpcRoundTrip', /IPC 往返.*快照过期/, () => { throw new Error('快照过期'); }],
    ['checkRuntimeHandshake', /原生运行时握手.*协议不兼容/, () => { throw new Error('协议不兼容'); }],
    ['checkAutomationCapabilities', /自动化协议能力.*检查未通过/, () => false],
    ['waitRendererReady', /渲染器初始化.*检查超时/, () => new Promise(() => {})],
  ];
  for (const [stage, reason, fail] of cases) {
    await t.test(String(reason), async t => {
      const f = await fixture(t, { archives: { [FULL]: full() } });
      const updater = f.service();
      await updater.request('app.stageUpdate');
      await updater.request('app.installUpdate');
      const job = f.calls.launches[0];
      const paths = transactionPaths(f.install, f.userData);
      const launches = [];
      const result = await runTransaction({ ...job, waitParent: async () => {}, confirmationTimeoutMs: 5_000, launch: token => {
        launches.push(token);
        const running = { exited: false };
        if (!token) return running;
        const next = f.service({ version: NEXT, argv: [`--auto-bdsp-update-token=${token}`],
          onQuit: () => { running.exited = true; } });
        void (async () => {
          assert.equal(await next.beforeStartup(), true);
          const ok = () => true;
          assert.equal(await next.runTrialHealthCheck({ waitRendererReady: ok, checkIpcRoundTrip: ok,
            checkRuntimeHandshake: ok, checkAutomationCapabilities: ok, timeoutMs: 25, [stage]: fail }), false);
          assert.equal(await readJson(paths.marker), undefined);
        })().catch(error => { running.error = error; });
        return running;
      } });
      assert.equal(result, 'rolledBack');
      assert.deepEqual(launches, [job.token, undefined]);
      assert.equal(await fs.readFile(path.join(f.install, EXE), 'utf8'), 'old exe');
      assert.equal(await fs.readFile(path.join(f.install, MAIN), 'utf8'), 'old main');
      assert.match((await f.service().request('app.getUpdateStatus')).message, reason);
      await f.assertUserFiles();
    });
  }
});

test('installer reserves admission before asynchronous work and unfreezes on helper failure', async t => {
  const f = await fixture(t, { archives: { [FULL]: full() } });
  const activity = createActivityCoordinator();
  const launching = Promise.withResolvers();
  const failLaunch = Promise.withResolvers();
  const updater = f.service({ activity, beforeLaunch: () => { launching.resolve(); return failLaunch.promise; } });
  await updater.request('app.stageUpdate');
  const lease = { id: 'prepare', kind: 'prepare', label: '正在准备任务', stage: 'preparing', cancellable: true };
  const release = activity.register(lease);
  await assert.rejects(updater.request('app.installUpdate'), /正在准备任务/);
  assert.deepEqual(f.calls.prompts, []);
  release();
  const installation = updater.request('app.installUpdate');
  await launching.promise;
  assert.equal(activity.getSnapshot().mode, 'installing');
  assert.equal(activity.canAccept('staticQuery'), false);
  assert.equal(activity.canAccept('export'), false);
  assert.throws(() => activity.register(lease), /暂不接受/);
  failLaunch.reject(new Error('helper unavailable'));
  await assert.rejects(installation, /helper unavailable/);
  assert.equal(activity.getSnapshot().mode, 'normal');
  assert.equal(activity.canAccept('run'), true);
  assert.equal(f.calls.quit, 0);
});
