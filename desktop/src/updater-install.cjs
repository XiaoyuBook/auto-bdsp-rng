const fs = require('node:fs');
const fsp = require('node:fs/promises');
const path = require('node:path');
const { spawn } = require('node:child_process');
const { createHash, randomUUID } = require('node:crypto');
const { setTimeout: delay } = require('node:timers/promises');
const { APP_METADATA, EXE, MAX_FILES, SHA256, VERSION, assertAppMetadata, checkedNames, isManaged,
  requireValid, versionOrder } = require('./updater-zip.cjs');

const WORK = '.auto-bdsp-desktop-update';
const HELPER_FILES = ['updater-install.cjs', 'updater-zip.cjs'];
const RUNTIME_FILES = ['icudtl.dat', 'snapshot_blob.bin', 'v8_context_snapshot.bin', 'ffmpeg.dll'];
const START_ARG = '--auto-bdsp-update-token=';
const UUID = /^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/;

async function exists(filename) {
  try { return await fsp.lstat(filename); }
  catch (error) { if (error.code === 'ENOENT') return undefined; throw error; }
}

async function readJson(filename) {
  try {
    const stat = await exists(filename);
    if (!stat) return undefined;
    requireValid(stat.isFile() && !stat.isSymbolicLink() && stat.size <= 32 * 1024 ** 2, '更新状态文件无效。');
    return JSON.parse((await fsp.readFile(filename, 'utf8')).replace(/^\uFEFF/u, ''));
  } catch (error) {
    if (error.code === 'ENOENT') return undefined;
    throw error;
  }
}

async function writeJson(filename, value) {
  const temp = `${filename}.${randomUUID()}.tmp`;
  try {
    await fsp.writeFile(temp, JSON.stringify(value), { flag: 'wx', mode: 0o600, flush: true });
    await fsp.rename(temp, filename);
  } finally { await fsp.rm(temp, { force: true }); }
}

async function hashFile(filename) {
  const hash = createHash('sha256');
  for await (const chunk of fs.createReadStream(filename)) hash.update(chunk);
  return hash.digest('hex');
}

async function checkedFile(root, relative, create = false) {
  const parts = relative.split('/');
  let folder = root;
  for (const part of parts.slice(0, -1)) {
    folder = path.join(folder, part);
    let stat = await exists(folder);
    if (!stat && create) {
      await fsp.mkdir(folder);
      stat = await fsp.lstat(folder);
    }
    if (stat) requireValid(stat.isDirectory() && !stat.isSymbolicLink(), `更新路径不是普通目录：${relative}`);
  }
  const filename = path.join(folder, parts.at(-1));
  const stat = await exists(filename);
  requireValid(!stat || (stat.isFile() && !stat.isSymbolicLink()), `更新路径不是普通文件：${relative}`);
  return { filename, present: Boolean(stat) };
}

function isBundledScript(relative) {
  return relative.toLowerCase().startsWith('resources/app/script/');
}

function validatePlan(plan) {
  requireValid(UUID.test(plan?.token) && VERSION.test(plan.current) && VERSION.test(plan.latest) &&
    versionOrder(plan.latest, plan.current) > 0 && ['full', 'incremental'].includes(plan.mode) &&
    Array.isArray(plan.operations) && plan.operations.length <= MAX_FILES, '暂存的更新计划无效。');
  const claim = checkedNames();
  for (const op of plan.operations) {
    claim(op.relative);
    requireValid(isManaged(op.relative) && typeof op.remove === 'boolean' && SHA256.test(op.sha256) &&
      (op.remove || (Number.isSafeInteger(op.size) && op.size >= 0)) &&
      (plan.mode === 'full' || op.previous === null || SHA256.test(op.previous)), '暂存的更新文件无效。');
  }
  requireValid(plan.operations.some(op => op.relative === APP_METADATA && !op.remove), '暂存的更新缺少版本标记。');
  requireValid(!plan.operations.some(op => op.remove && [EXE, 'resources/app/desktop/main.cjs',
    'resources/app/frontend/dist/index.html', 'resources/runtime/poke-runtime.exe'].includes(op.relative)), '更新不能删除应用启动文件。');
}

async function prepareOperations(install, stage, plan) {
  validatePlan(plan);
  assertAppMetadata(await readJson((await checkedFile(install, APP_METADATA)).filename), plan.current);
  const prepared = [];
  for (const op of plan.operations) {
    const target = await checkedFile(install, op.relative);
    if (!op.remove) {
      const { filename } = await checkedFile(stage, op.relative);
      requireValid((await fsp.stat(filename)).size === op.size && await hashFile(filename) === op.sha256,
        `暂存文件校验失败：${op.relative}`);
    }
    if (plan.mode === 'full' && target.present && isBundledScript(op.relative)) continue;
    if (plan.mode === 'incremental') {
      const hash = target.present ? await hashFile(target.filename) : null;
      if (hash === op.previous) {
        if (hash === op.sha256 && !op.remove) continue;
      } else if ((op.preserve || isBundledScript(op.relative)) && target.present && op.relative !== APP_METADATA && op.relative !== EXE) {
        continue;
      } else {
        throw new Error(`已安装文件与增量更新的来源不匹配：${op.relative}`);
      }
    }
    prepared.push({ ...op, hadOriginal: target.present });
  }
  return prepared;
}

function transactionPaths(install, userData) {
  const work = path.join(install, WORK);
  return { work, journal: path.join(work, 'journal.json'), marker: path.join(work, 'started.json'),
    trialFailure: path.join(work, 'trial-failed.json'), backup: path.join(work, 'backup'),
    status: path.join(userData, 'updates', 'status.json') };
}

async function readTransaction(install, userData) {
  const locations = transactionPaths(install, userData);
  const dir = await exists(locations.work);
  if (!dir) return undefined;
  requireValid(dir.isDirectory() && !dir.isSymbolicLink(), '更新事务目录无效。');
  const journal = await readJson(locations.journal);
  if (!journal) return undefined;
  validatePlan(journal);
  requireValid(Number.isInteger(journal.begun) && journal.begun >= 0 && journal.begun <= journal.operations.length &&
    Number.isInteger(journal.owner) && journal.owner > 0 && ['prepared', 'applying', 'launching'].includes(journal.phase) &&
    journal.operations.slice(0, journal.begun).every(op => typeof op.hadOriginal === 'boolean'), '更新事务记录无效。');
  return journal;
}

async function rollback(install, paths, journal) {
  for (let i = journal.begun - 1; i >= 0; i -= 1) {
    const op = journal.operations[i];
    const original = await checkedFile(paths.work, `backup/${i}`);
    const { filename, present } = await checkedFile(install, op.relative, original.present);
    if (original.present) {
      await fsp.rename(original.filename, filename);
    } else if (!op.hadOriginal && present) {
      requireValid(await hashFile(filename) === op.sha256, `无法覆盖在更新期间写入的文件：${op.relative}`);
      await fsp.rm(filename);
    }
    journal.begun = i;
    await writeJson(paths.journal, journal);
  }
}

function isAlive(pid) {
  if (!Number.isInteger(pid) || pid <= 0) return false;
  try { process.kill(pid, 0); return true; }
  catch (error) { if (error.code === 'ESRCH') return false; throw error; }
}

async function until(condition, timeoutMs, message) {
  const expires = Date.now() + timeoutMs;
  while (!(await condition())) {
    if (Date.now() >= expires) throw new Error(message);
    await delay(100);
  }
}

function restart(install, userData, token) {
  const env = { ...process.env };
  delete env.ELECTRON_RUN_AS_NODE;
  const args = [`--user-data-dir=${userData}`];
  if (token) args.push(`${START_ARG}${token}`);
  const target = spawn(path.join(install, EXE), args, { cwd: install, detached: true, stdio: 'ignore', env });
  const lifecycle = { child: target, exited: false };
  target.once('error', error => { lifecycle.error = error; });
  target.once('exit', () => { lifecycle.exited = true; });
  target.unref();
  return lifecycle;
}

async function wasConfirmed(paths, journal) {
  return (await readJson(paths.marker))?.token === journal.token;
}

async function finish(install, paths, journal, phase, message) {
  await writeJson(paths.status, { phase, latest: journal.latest, mode: journal.mode, message });
  // Move out of the active transaction name before deleting backups. A crash during
  // recursive deletion must never leave a partial backup looking like an active journal.
  const retired = path.join(install, `${WORK}-cleanup-${journal.token}`);
  await fsp.rename(paths.work, retired);
  await fsp.rm(retired, { recursive: true, force: true }).catch(() => {});
}

async function runTransaction({ install, userData, stage, token, parentPid, recover = false,
  waitParent = pid => until(() => !isAlive(pid), 60_000, '等待旧版退出超时。'),
  launch = versionToken => restart(install, userData, versionToken), confirmationTimeoutMs = 30_000 }) {
  const paths = transactionPaths(install, userData);
  let journal = await readTransaction(install, userData);
  requireValid(journal?.token === token, '更新事务授权无效。');
  let upgraded;
  await waitParent(parentPid);
  journal = await readTransaction(install, userData);
  requireValid(journal?.token === token, '更新事务已变更。');
  journal.owner = process.pid;
  await writeJson(paths.journal, journal);
  if (journal.phase === 'launching' && await wasConfirmed(paths, journal)) {
    await finish(install, paths, journal, 'updated', '更新已完成。');
    return 'updated';
  }
  try {
    requireValid(!recover && journal.phase === 'prepared', '上一次更新未完成。');
    const prepared = await prepareOperations(install, stage, journal);
    journal = { ...journal, phase: 'applying', operations: prepared };
    await fsp.mkdir(paths.backup);
    await writeJson(paths.journal, journal);
    for (const [i, op] of journal.operations.entries()) {
      const target = await checkedFile(install, op.relative, !op.remove);
      requireValid(target.present === op.hadOriginal, `更新文件已变更：${op.relative}`);
      const temporary = path.join(paths.work, `new-${i}`);
      if (!op.remove) {
        const source = (await checkedFile(stage, op.relative)).filename;
        await fsp.copyFile(source, temporary, fs.constants.COPYFILE_EXCL);
        requireValid(await hashFile(temporary) === op.sha256, `替换前文件校验失败：${op.relative}`);
      }
      if (target.present) {
        // Keep the original at its installed name until the replacement is ready.
        const backup = path.join(paths.backup, String(i));
        try { await fsp.link(target.filename, backup); }
        catch { await fsp.copyFile(target.filename, backup, fs.constants.COPYFILE_EXCL); }
      }
      journal.begun = i + 1;
      await writeJson(paths.journal, journal);
      if (op.remove) await fsp.rm(target.filename);
      else await fsp.rename(temporary, target.filename);
    }
    assertAppMetadata(await readJson((await checkedFile(install, APP_METADATA)).filename), journal.latest);
    journal.phase = 'launching';
    await writeJson(paths.journal, journal);
    upgraded = launch(token);
    await until(async () => {
      if (await wasConfirmed(paths, journal)) return true;
      if (upgraded.error) throw upgraded.error;
      requireValid(!upgraded.exited, '新版在确认启动前退出。');
      return false;
    }, confirmationTimeoutMs, '新版未能确认启动。');
  } catch (error) {
    if (upgraded?.child && !upgraded.exited && !upgraded.error) {
      upgraded.child.kill();
      await until(() => upgraded.exited, 10_000, '等待新版退出超时。');
    }
    const failed = await readJson(paths.trialFailure).catch(() => undefined);
    const reason = failed?.token === token && typeof failed.message === 'string' ? failed.message : error.message;
    await rollback(install, paths, journal);
    await finish(install, paths, journal, 'rolledBack', `${reason} 已恢复上一版本。`);
    launch(undefined);
    return 'rolledBack';
  }
  await finish(install, paths, journal, 'updated', '更新已完成。');
  const usedStage = path.join(userData, 'updates', `stage-${journal.token}`);
  await fsp.rm(usedStage, { recursive: true, force: true }).catch(() => {});
  return 'updated';
}

async function spawnHelper({ install, userData, stage = '', token, parentPid = process.pid, recover = false }) {
  const directory = await fsp.mkdtemp(path.join(userData, 'updates', 'helper-'));
  try {
    const runner = path.join(directory, 'updater.exe');
    await fsp.copyFile(path.join(install, EXE), runner);
    for (const file of RUNTIME_FILES) {
      const source = path.join(install, file);
      if (await exists(source)) await fsp.copyFile(source, path.join(directory, file));
    }
    for (const file of HELPER_FILES) await fsp.copyFile(path.join(__dirname, file), path.join(directory, file));
    const env = { ...process.env, ELECTRON_RUN_AS_NODE: '1' };
    delete env.NODE_OPTIONS;
    const args = [path.join(directory, 'updater-install.cjs'), install, userData, stage, token, String(parentPid), String(recover)];
    const processHandle = spawn(runner, args, { cwd: directory, detached: true, stdio: 'ignore', env, windowsHide: true });
    await new Promise((resolve, reject) => {
      processHandle.once('spawn', resolve);
      processHandle.once('error', reject);
    });
    processHandle.unref();
    return processHandle.pid;
  } catch (error) {
    await fsp.rm(directory, { recursive: true, force: true }).catch(() => {});
    throw error;
  }
}

if (require.main === module) {
  const [install, userData, stage, token, parentPid, recover] = process.argv.slice(2);
  runTransaction({ install, userData, stage, token, parentPid: Number(parentPid), recover: recover === 'true' }).catch(async error => {
    const paths = transactionPaths(install, userData);
    await writeJson(paths.status, { phase: 'error', message: error.message }).catch(() => {});
    process.exitCode = 1;
  });
}

module.exports = { START_ARG, checkedFile, hashFile, isAlive, prepareOperations, readJson, readTransaction, runTransaction,
  spawnHelper, transactionPaths, validatePlan, writeJson };
