const { createHash } = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');
const { desktop, copy, requirePath, run, writeJson } = require('./common.cjs');

const patchName = 'bdsp-automation.patch';
const buildRoot = path.join(desktop, '.runtime-build');
const dependencies = ['boost_1_90_0', 'boost_1_90_0.zip', 'onnxruntime-win-x64-1.30.0',
  'onnxruntime-win-x64-1.30.0.zip', 'opencv', 'opencv-4.12.0-windows.exe', 'ocr-models',
  'rapidfuzz-cpp-3.3.4', 'rapidfuzz-cpp-3.3.4.zip', 'httplib.h', 'json.hpp'];

function sha256(bytes) {
  return createHash('sha256').update(bytes).digest('hex');
}

function readRuntimePatch() {
  const directory = path.join(desktop, 'runtime-patches');
  const base = path.join(directory, patchName);
  if (!fs.lstatSync(base, { throwIfNoEntry: false })) return null;
  const extensions = ['script-compat.patch', 'video-compat.patch', 'controller-compat.patch'];
  const names = [patchName, ...extensions.filter(name => fs.existsSync(path.join(directory, name)))];
  const patches = names.map(name => {
    const file = requirePath(path.join(directory, name), 'file');
    const content = Buffer.from(fs.readFileSync(file, 'utf8').replaceAll('\r\n', '\n'));
    if (!content.length) throw new Error(`Runtime patch is empty: ${file}`);
    return content;
  });
  // git apply accepts consecutive diffs. Store exactly these bytes in the
  // runtime manifest and distribution so any component change invalidates the build.
  const bytes = Buffer.concat(patches.flatMap((patch, index) => index ? [Buffer.from('\n'), patch] : [patch]));
  return { name: patchName, sha256: sha256(bytes), bytes };
}

function git(source, args) {
  return run('git', ['-C', source, ...args], { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] }).trim();
}

function seedDependencies(source, destination) {
  for (const name of dependencies) {
    const input = path.join(source, '.deps', name);
    const output = path.join(destination, '.deps', name);
    if (!fs.existsSync(input) || fs.existsSync(output)) continue;
    fs.mkdirSync(path.dirname(output), { recursive: true });
    const stage = fs.mkdtempSync(path.join(path.dirname(output), '.seed-'));
    try {
      const staged = path.join(stage, name);
      copy(input, staged);
      fs.renameSync(staged, output);
    } finally {
      fs.rmSync(stage, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
    }
  }
}

function isolatedCheckout(source, revision, patch) {
  const checkout = path.join(buildRoot, `${revision.slice(0, 12)}-${patch?.sha256.slice(0, 20) || 'unpatched'}`);
  const marker = path.join(checkout, '.git', 'auto-bdsp-runtime.json');
  if (!fs.existsSync(checkout)) {
    const temporary = fs.mkdtempSync(path.join(buildRoot, '.checkout-'));
    try {
      git(buildRoot, ['clone', '--local', '--no-hardlinks', '--no-checkout', '-c', 'core.autocrlf=false', '--', source, temporary]);
      git(temporary, ['checkout', '--detach', revision]);
      if (patch) {
        const snapshot = path.join(temporary, '.git', patch.name);
        fs.writeFileSync(snapshot, patch.bytes, { flag: 'wx' });
        git(temporary, ['apply', '--index', '--check', '--', snapshot]);
        git(temporary, ['apply', '--index', '--', snapshot]);
      }
      writeJson(path.join(temporary, '.git', path.basename(marker)), {
        revision, patch: patch?.sha256 || null, tree: git(temporary, ['write-tree']),
      });
      fs.renameSync(temporary, checkout);
    } finally {
      fs.rmSync(temporary, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
    }
  }
  const resetHint = `Move ${checkout} out of the way and rerun runtime:prepare --build.`;
  const stored = JSON.parse(fs.readFileSync(requirePath(marker, 'file', resetHint), 'utf8'));
  const changes = git(checkout, ['diff', '--name-only']);
  const untracked = git(checkout, ['ls-files', '--others', '--exclude-standard']);
  if (stored.revision !== revision || stored.patch !== (patch?.sha256 || null) ||
      git(checkout, ['rev-parse', 'HEAD']) !== revision || git(checkout, ['write-tree']) !== stored.tree || changes || untracked) {
    throw new Error(`The isolated runtime source has changed. ${resetHint}`);
  }
  seedDependencies(source, checkout);
  return checkout;
}

function verifyBuildCheckout(source, revision, patch) {
  const sandbox = fs.realpathSync(requirePath(path.join(desktop, '.test-output'), 'directory'));
  const checkout = fs.realpathSync(requirePath(path.resolve(source), 'directory'));
  if (path.dirname(checkout) !== sandbox || git(checkout, ['rev-parse', 'HEAD']) !== revision) {
    throw new Error('The incremental checkout must be a dedicated checkout directly inside desktop/.test-output at the pinned revision.');
  }
  requirePath(path.join(checkout, '.git'), 'directory');
  const temporary = fs.mkdtempSync(path.join(buildRoot, '.check-'));
  const env = { ...process.env, GIT_INDEX_FILE: path.join(temporary, 'index') };
  const indexGit = args => run('git', ['-C', checkout, ...args], {
    encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'], env,
  }).trim();
  try {
    indexGit(['read-tree', revision]);
    if (patch) {
      const snapshot = path.join(temporary, patch.name);
      fs.writeFileSync(snapshot, patch.bytes);
      indexGit(['apply', '--cached', '--', snapshot]);
    }
    const expected = indexGit(['write-tree']);
    indexGit(['read-tree', revision]);
    indexGit(['add', '-A', '--', '.']);
    if (indexGit(['write-tree']) !== expected) {
      throw new Error(`Dedicated build checkout does not match the pinned source and current patch: ${checkout}`);
    }
    return checkout;
  } finally {
    fs.rmSync(temporary, { recursive: true, force: true });
  }
}

function withPrepareLock(action) {
  fs.mkdirSync(buildRoot, { recursive: true });
  const file = path.join(buildRoot, '.prepare-lock');
  let lock;
  try {
    lock = fs.openSync(file, 'wx');
  } catch (error) {
    if (error.code !== 'EEXIST') throw error;
    throw new Error(`Runtime preparation is locked by ${file}. If no preparation is running, remove the stale file and retry.`);
  }
  try {
    return action();
  } finally {
    fs.closeSync(lock);
    fs.unlinkSync(file);
  }
}

module.exports = { git, isolatedCheckout, readRuntimePatch, verifyBuildCheckout, withPrepareLock };
