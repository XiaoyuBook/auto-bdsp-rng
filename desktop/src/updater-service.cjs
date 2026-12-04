const fs = require('node:fs');
const fsp = require('node:fs/promises');
const path = require('node:path');
const { createHash, randomUUID } = require('node:crypto');
const { Readable, Transform } = require('node:stream');
const { pipeline } = require('node:stream/promises');
const { EXE, MAX_ZIP_SIZE, VERSION, requireValid, stageZip, versionOrder } = require('./updater-zip.cjs');
const { START_ARG, isAlive, prepareOperations, readJson, readTransaction, spawnHelper, transactionPaths,
  validatePlan, writeJson } = require('./updater-install.cjs');

const project = 'XiaoyuBook/auto-bdsp-rng';
const RELEASE_PAGE = `https://github.com/${project}/releases`;
const RELEASE_API = `https://api.github.com/repos/${project}/releases?per_page=100`;
const USER_AGENT = 'Auto-BDSP-RNG-Desktop';
const MAX_RELEASE_RESPONSE = 16 * 1024 ** 2;
const DOWNLOAD_HOSTS = new Set(['release-assets.githubusercontent.com', 'objects.githubusercontent.com']);
const PATCH_NAME = /^Auto-BDSP-RNG-([0-9.]+)-to-([0-9.]+)-win-x64\.update\.zip$/i;
const DIGEST = /^sha256:([0-9a-f]{64})$/i;

function releasePlan(releases, current) {
  requireValid(Array.isArray(releases) && VERSION.test(current), '发布信息或当前版本无效。');
  const byVersion = new Map();
  for (const release of releases) {
    const tag = release?.tag_name;
    if (release?.draft || release?.prerelease || typeof tag !== 'string' || !Array.isArray(release.assets)) continue;
    const version = tag.replace(/^v/, '');
    if (!VERSION.test(version)) continue;
    const files = [];
    for (const asset of release.assets) {
      if (typeof asset?.name !== 'string') continue;
      const full = asset.name.toLowerCase() === `auto-bdsp-rng-${version}-win-x64.zip`;
      const match = PATCH_NAME.exec(asset.name);
      const from = match?.[1];
      if (!full && !(match && match[2] === version && VERSION.test(from) && versionOrder(version, from) > 0)) continue;
      const url = `${RELEASE_PAGE}/download/${tag}/${asset.name}`;
      const digest = DIGEST.exec(asset.digest)?.[1]?.toLowerCase();
      const size = asset.size;
      files.push({ name: asset.name, from: full ? undefined : from, to: version, size, url,
        verified: Boolean(digest && asset.browser_download_url === url && Number.isSafeInteger(size) && size > 0 && size <= MAX_ZIP_SIZE), digest });
    }
    if (files.length) byVersion.set(version, { tag, files, notes: typeof release.body === 'string' ? release.body.slice(0, 64_000) : '' });
  }
  const latest = [...byVersion.keys()].sort(versionOrder).at(-1);
  const release = byVersion.get(latest);
  const full = release?.files.find(file => !file.from && file.verified);
  const patch = release?.files.find(file => file.from === current && file.verified);
  return { latest: latest ?? current, notes: release?.notes ?? '暂未发布桌面版 Windows 安装包。',
    page: release ? `${RELEASE_PAGE}/tag/${release.tag}` : RELEASE_PAGE, full, patch };
}

async function responseJson(response) {
  requireValid(response.ok && response.body, `发布服务返回 HTTP ${response.status}。`);
  const chunks = [];
  let count = 0;
  for await (const chunk of response.body) {
    count += chunk.length;
    requireValid(count <= MAX_RELEASE_RESPONSE, '发布信息超过大小限制。');
    chunks.push(chunk);
  }
  return JSON.parse(Buffer.concat(chunks).toString('utf8'));
}

async function download(fetchRelease, asset, destination, status, idleTimeoutMs) {
  const controller = new AbortController();
  let timer;
  function renewTimeout() {
    clearTimeout(timer);
    timer = setTimeout(() => controller.abort(new Error('下载更新超时。')), idleTimeoutMs);
  }
  let count = 0;
  const hash = createHash('sha256');
  try {
    renewTimeout();
    let url = new URL(asset.url);
    let response;
    for (let hop = 0; hop < 5; hop += 1) {
      response = await fetchRelease(url.href, { headers: { 'User-Agent': USER_AGENT }, redirect: 'manual', signal: controller.signal });
      if (![301, 302, 303, 307, 308].includes(response.status)) break;
      await response.body?.cancel();
      const redirect = response.headers.get('location');
      requireValid(redirect, '更新下载的重定向无效。');
      url = new URL(redirect, url);
      requireValid(url.protocol === 'https:' && !url.port && !url.username && !url.password && DOWNLOAD_HOSTS.has(url.hostname), '更新下载重定向到未授权的主机。');
    }
    requireValid(response?.ok && response.body, `更新下载返回 HTTP ${response?.status}。`);
    let previous = 0;
    const verify = new Transform({ transform(chunk, encoding, done) {
      count += chunk.length;
      if (count > asset.size) return done(new Error('更新 ZIP 比发布信息标记的大小更大。'));
      renewTimeout();
      hash.update(chunk);
      if (count / asset.size - previous >= 0.02) {
        previous = count / asset.size;
        status({ phase: 'downloading', progress: previous });
      }
      done(null, chunk);
    } });
    status({ phase: 'downloading', progress: 0 });
    await pipeline(Readable.fromWeb(response.body), verify, fs.createWriteStream(destination, { flags: 'wx' }), { signal: controller.signal });
    status({ phase: 'verifying' });
    requireValid(count === asset.size && hash.digest('hex') === asset.digest, '更新 ZIP 大小或发布 SHA-256 校验失败。');
  } catch (error) {
    throw controller.signal.aborted ? controller.signal.reason : error;
  } finally {
    clearTimeout(timer);
    controller.abort();
  }
}

function createUpdater({ app, userData, shell, dialog, log = () => {}, emit = () => {},
  activity, canInstallNow = () => true, fetchRelease = globalThis.fetch, launchHelper = spawnHelper,
  quitForInstall = () => app.quit(),
  argv = process.argv, checkTimeoutMs = 8_000, downloadIdleMs = 60_000 }) {
  const directory = path.join(userData, 'updates');
  const preferences = path.join(directory, 'settings.json');
  const stagedFile = path.join(directory, 'staged.json');
  const install = path.dirname(app.getPath('exe'));
  const locations = transactionPaths(install, userData);
  const packaged = app.isPackaged && path.basename(app.getPath('exe')).toLowerCase() === EXE.toLowerCase();
  const current = app.getVersion();
  let status;
  let plan;
  let checking;
  let staging;
  let installing;
  let started = false;
  let journalToConfirm;
  const defaults = { phase: 'idle' };

  function setStatus(value) {
    status = value;
    emit({ type: 'app.updateStatus', status: value });
  }

  async function getStatus() {
    if (status && status.phase !== 'installing') return status;
    const durable = await readJson(locations.status);
    if (status?.phase === 'installing' || durable?.phase === 'updated' || durable?.phase === 'rolledBack') {
      return durable ?? status;
    }
    const staged = await readStaged();
    return staged ? { phase: 'staged', latest: staged.latest, mode: staged.mode, progress: 1 } : durable ?? defaults;
  }

  async function checkUpdate() {
    if (checking) return checking;
    checking = (async () => {
      if (!staging && !installing && (!status || status.phase === 'idle' || status.phase === 'error')) setStatus({ phase: 'checking' });
      try {
        const response = await fetchRelease(RELEASE_API, { redirect: 'error', signal: AbortSignal.timeout(checkTimeoutMs),
          headers: { Accept: 'application/vnd.github+json', 'User-Agent': USER_AGENT } });
        plan = releasePlan(await responseJson(response), current);
        if (status?.phase === 'checking') {
          status = undefined;
          setStatus(await getStatus());
        }
        const { latest, notes } = plan;
        const hasUpdate = versionOrder(latest, current) > 0;
        return { current, latest, hasUpdate, notes, canInstall: Boolean(packaged && hasUpdate && (plan.patch || plan.full)) };
      } catch (error) {
        const message = error.name === 'TimeoutError' ? '连接发布服务超时。' : error.message;
        if (status?.phase === 'checking') setStatus({ phase: 'error', message });
        plan = undefined;
        return { current, latest: current, hasUpdate: false, notes: `检查更新失败：${message}`, error: message, canInstall: false };
      }
    })();
    try { return await checking; }
    finally { checking = undefined; }
  }

  async function getSettings() {
    try { return { autoCheck: (await readJson(preferences))?.autoCheck !== false }; }
    catch (error) { if (error instanceof SyntaxError) return { autoCheck: true }; throw error; }
  }

  async function saveSettings({ autoCheck }) {
    requireValid(typeof autoCheck === 'boolean', '自动更新检查设置无效。');
    await fsp.mkdir(directory, { recursive: true });
    await writeJson(preferences, { autoCheck });
    return { autoCheck };
  }

  async function readStaged() {
    const result = await readJson(stagedFile);
    if (!result || result.current !== current) return undefined;
    validatePlan(result);
    return result;
  }

  async function discardStage(token) {
    if (/^[0-9a-f-]{36}$/.test(token)) await fsp.rm(path.join(directory, `stage-${token}`), { recursive: true, force: true });
  }

  async function stageUpdate(mode = 'auto') {
    requireValid(packaged && ['auto', 'full'].includes(mode), '当前桌面版本无法暂存所选更新。');
    requireValid(!staging && !installing, '更新任务正在进行。');
    staging = (async () => {
      if (!plan) await checkUpdate();
      const assets = [mode === 'auto' && plan?.patch, plan?.full].filter(Boolean);
      requireValid(assets.length && plan.latest && versionOrder(plan.latest, current) > 0, '没有可验证的更新 ZIP。');
      const previous = await readStaged();
      await fsp.mkdir(directory, { recursive: true });
      for (const [i, asset] of assets.entries()) {
        const mode = asset.from ? 'incremental' : 'full';
        const token = randomUUID();
        const work = path.join(directory, `stage-${token}`);
        const archive = path.join(work, 'download.zip');
        const payload = path.join(work, 'payload');
        const updateStatus = phase => setStatus({ mode, latest: asset.to, ...phase });
        try {
          await fsp.mkdir(work);
          await download(fetchRelease, asset, archive, updateStatus, downloadIdleMs);
          const operations = await stageZip(archive, asset, payload);
          const ready = { token, mode, current, latest: asset.to, operations };
          await prepareOperations(install, payload, ready);
          await writeJson(stagedFile, ready);
          await fsp.rm(archive, { force: true }).catch(() => {});
          if (previous) await discardStage(previous.token).catch(() => {});
          updateStatus({ phase: 'staged', progress: 1 });
          return { latest: asset.to, mode };
        } catch (error) {
          await discardStage(token).catch(() => {});
          if (i + 1 === assets.length) throw error;
          log('warn', `增量更新校验或下载失败，将尝试完整 ZIP：${error.message}`);
        }
      }
    })();
    try { return await staging; }
    catch (error) { setStatus({ phase: 'error', message: error.message }); throw error; }
    finally { staging = undefined; }
  }

  async function installUpdate(parent) {
    const assertIdle = () => {
      const snapshot = activity?.getSnapshot();
      requireValid(canInstallNow() && !snapshot?.busy,
        snapshot?.blockers.length ? `请等待当前操作完成：${snapshot.blockers.map(blocker => blocker.label).join('、')}。`
          : '请结束当前任务后再安装更新。');
    };
    requireValid(packaged && !staging && !installing, '当前无法安装更新。');
    assertIdle();
    installing = (async () => {
      const ready = await readStaged();
      requireValid(ready, '请先下载并校验更新。');
      const selection = await dialog.showMessageBox(parent, { type: 'warning', title: '安装更新',
        message: `安装 ${ready.latest} 并重新启动？`, detail: '应用会退出并替换程序文件。新版若无法启动，将恢复当前版本。',
        buttons: ['退出并安装', '取消'], defaultId: 1, cancelId: 1, noLink: true });
      if (selection.response !== 0) return { ok: false, cancelled: true };
      assertIdle();
      const reservation = activity?.acquireExclusive('install');
      requireValid(!reservation || reservation.ok, '请等待当前操作完成后再安装更新。');
      const stage = path.join(directory, `stage-${ready.token}`, 'payload');
      let ownsWork = false;
      try {
        await prepareOperations(install, stage, ready);
        await fsp.mkdir(locations.work);
        ownsWork = true;
        const journal = { ...ready, begun: 0, owner: process.pid, phase: 'prepared' };
        await writeJson(locations.journal, journal);
        const next = { phase: 'installing', latest: ready.latest, mode: ready.mode };
        await writeJson(locations.status, next);
        const pid = await launchHelper({ install, userData, stage, token: ready.token });
        if (Number.isInteger(pid) && pid > 0) await writeJson(locations.journal, { ...journal, owner: pid });
        setStatus(next);
      } catch (error) {
        try {
          if (ownsWork) await fsp.rm(locations.work, { recursive: true, force: true });
          await writeJson(locations.status, { phase: 'error', message: error.message });
        } finally { reservation?.release(); }
        throw error;
      }
      setImmediate(() => quitForInstall());
      return { ok: true };
    })();
    try { return await installing; }
    catch (error) { setStatus({ phase: 'error', message: error.message }); throw error; }
    finally { if (status?.phase !== 'installing') installing = undefined; }
  }

  async function beforeStartup() {
    if (!packaged) return true;
    // Hold the per-user Electron singleton until quit so other windows cannot
    // lock release files during an in-place replacement.
    if (typeof app.requestSingleInstanceLock === 'function' && !app.requestSingleInstanceLock()) {
      app.quit();
      return false;
    }
    const journal = await readTransaction(install, userData);
    if (!journal) return true;
    const token = argv.find(arg => arg.startsWith(START_ARG))?.slice(START_ARG.length);
    if (journal.phase === 'launching' && token === journal.token && current === journal.latest) {
      journalToConfirm = journal;
      return true;
    }
    if (!isAlive(journal.owner)) {
      await launchHelper({ install, userData, token: journal.token, recover: true });
    }
    app.quit();
    return false;
  }

  let trialTask;
  let trialConfirmed = false;
  const isTrial = () => Boolean(journalToConfirm && !trialConfirmed);

  function runTrialHealthCheck({ waitRendererReady, checkIpcRoundTrip, checkRuntimeHandshake,
    checkAutomationCapabilities, timeoutMs = 24_000 } = {}) {
    if (!journalToConfirm) return Promise.resolve(true);
    if (trialTask) return trialTask;
    trialTask = Promise.resolve().then(async () => {
      const journal = journalToConfirm;
      const abort = new AbortController();
      let timer;
      let step = '渲染器初始化';
      try {
        setStatus({ phase: 'trialChecking', latest: current, mode: journal.mode, message: '正在验证新版运行环境。' });
        const deadline = new Promise((_, reject) => {
          timer = setTimeout(() => {
            const error = new Error('检查超时');
            abort.abort(error);
            reject(error);
          }, timeoutMs);
        });
        const checks = async () => {
          for (const [label, check] of [
            ['渲染器初始化', waitRendererReady], ['桌面 IPC 往返', checkIpcRoundTrip],
            ['原生运行时握手', checkRuntimeHandshake], ['自动化协议能力', checkAutomationCapabilities],
          ]) {
            abort.signal.throwIfAborted();
            step = label;
            requireValid(typeof check === 'function', '未提供检查');
            requireValid(await check(abort.signal) !== false, '检查未通过');
          }
        };
        await Promise.race([checks(), deadline]);
        abort.signal.throwIfAborted();
        clearTimeout(timer);
        step = '写入新版确认记录';
        await writeJson(locations.marker, { token: journal.token });
      } catch (error) {
        const message = `新版试运行失败（${step}）：${error.message ?? error}`;
        try { await writeJson(locations.trialFailure, { token: journal.token, message }); }
        catch (writeError) { log('warn', `无法保存新版试运行诊断：${writeError.message}`); }
        try { setStatus({ phase: 'error', latest: current, mode: journal.mode, message }); }
        finally { app.quit(); }
        return false;
      } finally { clearTimeout(timer); }
      trialConfirmed = true;
      setStatus({ phase: 'updated', latest: current, mode: journal.mode, message: '更新已完成。' });
      return true;
    });
    return trialTask;
  }

  async function startup(parent) {
    if (started || journalToConfirm) return;
    started = true;
    try {
      const durable = await getStatus();
      if (durable.phase === 'rolledBack') {
        setStatus(durable);
        await dialog.showMessageBox(parent, { type: 'warning', title: '更新已回滚', message: durable.message });
      } else if (durable.phase === 'installing') {
        const ready = await readStaged();
        setStatus(ready ? { phase: 'staged', latest: ready.latest, mode: ready.mode, progress: 1 } : defaults);
      }
      if (!packaged || !(await getSettings()).autoCheck) return;
      const result = await checkUpdate();
      if (!result.hasUpdate || parent?.isDestroyed?.()) return;
      const selection = await dialog.showMessageBox(parent, { type: 'info', title: '发现新版本',
        message: `桌面版 ${result.latest} 已发布。`,
        buttons: [result.canInstall ? '下载更新' : '查看发布页', '稍后'], defaultId: 1, cancelId: 1, noLink: true });
      if (selection.response !== 0) return;
      if (!result.canInstall) await shell.openExternal(plan?.page ?? RELEASE_PAGE);
      else {
        await stageUpdate();
        if (!parent?.isDestroyed?.()) await installUpdate(parent);
      }
    } catch (error) {
      log('warn', `更新检查或安装失败：${error.message}`);
    }
  }

  async function request(command, payload = {}, parent) {
    switch (command) {
      case 'app.checkUpdate': return checkUpdate();
      case 'app.getUpdateSettings': return getSettings();
      case 'app.saveUpdateSettings': return saveSettings(payload);
      case 'app.getUpdateStatus': return getStatus();
      case 'app.stageUpdate': return stageUpdate(payload.mode);
      case 'app.installUpdate': return installUpdate(parent);
      case 'app.openRelease':
        await shell.openExternal(plan?.page ?? RELEASE_PAGE);
        return { ok: true };
      default: throw new Error('未知的桌面更新命令。');
    }
  }

  return { request, beforeStartup, startup, isTrial, runTrialHealthCheck };
}

module.exports = { createUpdater, releasePlan };
