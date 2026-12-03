const { createHash } = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');
const { parseArgs } = require('node:util');
const { desktop, project, runtime, requireWindowsX64, requirePath, requireX64, run, copy, writeJson, report } = require('./common.cjs');
const { git, isolatedCheckout, readRuntimePatch, verifyBuildCheckout, withPrepareLock } = require('./runtime-source.cjs');

const sourceUrl = 'https://github.com/XiaoyuBook/auto-poke-rng';
const revision = 'da08804018bc4343635bb04756c282c92650f880';
const binaries = ['poke-runtime.exe', 'opencv_world4120.dll', 'onnxruntime.dll', 'onnxruntime_providers_shared.dll'];
const dataFolders = ['frlg', 'frlg-audio', 'ocr-models', 'licenses'];
const notices = {
  'runtime/LICENSE.GPL-3.0.txt': 'runtime-GPL-3.0.txt',
  'runtime/THIRD_PARTY.md': 'runtime-THIRD_PARTY.md',
  'third_party/PokeFinder/LICENSE': 'PokeFinder-LICENSE.txt',
  'third_party/bdsp-automation-reference/LICENSE.txt': 'auto-bdsp-rng-reference-LICENSE.txt',
  '.deps/opencv/build/LICENSE': 'OpenCV-LICENSE.txt',
  '.deps/opencv/build/etc/licenses': 'opencv-dependencies',
  'resources/licenses/nlohmann-json-LICENSE.txt': 'nlohmann-json-LICENSE.txt',
  'resources/licenses/cpp-httplib-LICENSE.txt': 'cpp-httplib-LICENSE.txt',
};
const requiredData = [
  'frlg/manifest.json', 'frlg-audio/shiny-effect-original.wav', 'frlg-audio/shiny-effect-enhanced.wav',
  'ocr-models/manifest.json', 'ocr-models/ch_ppocr_mobile_v2.0_cls_mobile.onnx',
  'ocr-models/PP-OCRv6_det_small.onnx', 'ocr-models/PP-OCRv6_rec_small.onnx',
  'licenses/onnxruntime-LICENSE.txt', 'licenses/onnxruntime-ThirdPartyNotices.txt',
];
const crtFiles = ['msvcp140.dll', 'vcruntime140.dll', 'vcruntime140_1.dll'];

function findCrt(requested) {
  const hint = 'Install the Visual Studio 2022 C++ x64 tools with redistributable files, or pass --crt-dir pointing to the licensed x64 Microsoft.VC143.CRT folder.';
  if (requested) return requirePath(path.resolve(requested), 'directory', hint);
  const installer = process.env['ProgramFiles(x86)'];
  if (!installer) throw new Error(hint);
  const vswhere = requirePath(path.join(installer, 'Microsoft Visual Studio', 'Installer', 'vswhere.exe'), 'file', hint);
  const installation = run(vswhere, ['-latest', '-products', '*', '-requires', 'Microsoft.VisualStudio.Component.VC.Tools.x86.x64', '-property', 'installationPath'],
    { encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'] }).trim();
  if (!installation) throw new Error(hint);
  const redistVersionFile = path.join(installation, 'VC', 'Auxiliary', 'Build', 'Microsoft.VCRedistVersion.default.txt');
  const version = fs.readFileSync(requirePath(redistVersionFile, 'file', hint), 'utf8').trim();
  if (!/^\d+(\.\d+)+$/.test(version)) throw new Error(`Invalid MSVC redistributable version: ${version}`);
  return requirePath(path.join(installation, 'VC', 'Redist', 'MSVC', version, 'x64', 'Microsoft.VC143.CRT'), 'directory', hint);
}

function listPayload(directory, prefix = '') {
  const result = [];
  for (const name of fs.readdirSync(directory).sort()) {
    const relative = `${prefix}${name}`;
    const file = path.join(directory, name);
    const stat = fs.lstatSync(file);
    if (stat.isDirectory()) result.push(...listPayload(file, `${relative}/`));
    else if (stat.isFile()) result.push({ path: relative, size: stat.size, sha256: createHash('sha256').update(fs.readFileSync(file)).digest('hex') });
    else throw new Error(`Cannot distribute non-regular path: ${file}`);
  }
  return result;
}

function verifyPreparedRuntime(directory, { requiresPatch = false } = {}) {
  const hint = 'Run npm run runtime:prepare -- --build in desktop.';
  const patch = readRuntimePatch();
  if (requiresPatch && !patch) throw new Error('The native automation patch is required for this distribution. Restore it and rebuild the runtime.');
  const file = requirePath(path.join(directory, 'runtime-build.json'), 'file', hint);
  const metadata = JSON.parse(fs.readFileSync(file, 'utf8'));
  if ((metadata.patch?.sha256 || null) !== (patch?.sha256 || null) ||
      (patch && (metadata.preparation !== 'built-from-checkout' || metadata.patch.name !== patch.name))) {
    throw new Error(`Prepared runtime does not match the current native patch. ${hint}`);
  }
  if (patch) {
    const includedPatch = requirePath(path.join(directory, 'licenses', patch.name), 'file', hint);
    if (!patch.bytes.equals(fs.readFileSync(includedPatch))) throw new Error(`Prepared native patch contents differ. ${hint}`);
  }
  const files = listPayload(directory).filter(({ path }) => path !== 'runtime-build.json');
  if (metadata.schema !== 1 || metadata.checkoutRevision !== revision || JSON.stringify(metadata.files) !== JSON.stringify(files)) {
    throw new Error(`Prepared runtime contents do not match ${file}. ${hint}`);
  }
  const names = new Set(files.map(({ path }) => path));
  for (const required of [...binaries, ...crtFiles, ...requiredData, 'licenses/runtime-GPL-3.0.txt', 'licenses/runtime-THIRD_PARTY.md']) {
    if (!names.has(required)) throw new Error(`Prepared runtime is missing ${required}. ${hint}`);
  }
  return metadata;
}

function main() {
  const { values } = parseArgs({ options: {
    source: { type: 'string' },
    build: { type: 'boolean' },
    'build-checkout': { type: 'string' },
    'crt-dir': { type: 'string' },
  } });
  requireWindowsX64();
  withPrepareLock(() => prepare(values));
}

function prepare(values) {
  const input = values.source ? path.resolve(values.source) : path.resolve(project, '..', 'auto-poke-rng');
  const sourceHint = `Check out ${sourceUrl} at ${revision}, then pass --source <checkout>.`;
  requirePath(path.join(input, 'runtime', 'CMakeLists.txt'), 'file', sourceHint);
  const head = git(input, ['rev-parse', 'HEAD']);
  if (head !== revision) throw new Error(`Expected runtime checkout ${revision}, found ${head}. ${sourceHint}`);
  const patch = readRuntimePatch();
  if (patch && !values.build) {
    throw new Error('This workspace has a native automation patch. Run npm run runtime:prepare -- --build to apply it and build the runtime.');
  }
  if (!values.build && git(input, ['status', '--porcelain', '--untracked-files=no'])) {
    throw new Error(`Runtime checkout has tracked changes. Use a clean checkout at ${revision}.`);
  }
  if (values['build-checkout'] && !values.build) throw new Error('--build-checkout requires --build.');
  let source = input;
  if (values.build) {
    const dedicated = values['build-checkout'];
    source = dedicated ? verifyBuildCheckout(dedicated, revision, patch) : isolatedCheckout(input, revision, patch);
    const build = requirePath(path.join(source, 'tools', 'build-runtime.ps1'), 'file', sourceHint);
    run('powershell.exe', ['-NoProfile', '-File', build], { cwd: source });
    if (dedicated) verifyBuildCheckout(source, revision, patch);
    if (readRuntimePatch()?.sha256 !== patch?.sha256) {
      throw new Error('The runtime patch changed during the build. Rerun runtime:prepare --build.');
    }
  }
  const release = path.join(source, 'runtime', 'bin', 'Release');
  const buildHint = 'Build the fixed source checkout first with npm run runtime:prepare -- --source <checkout> --build.';
  for (const entry of binaries) requireX64(requirePath(path.join(release, entry), 'file', buildHint));
  for (const entry of dataFolders) requirePath(path.join(release, entry), 'directory', buildHint);
  for (const entry of requiredData) requirePath(path.join(release, entry), 'file', buildHint);
  const crt = findCrt(values['crt-dir']);
  const crtDlls = fs.readdirSync(crt).filter(file => file.toLowerCase().endsWith('.dll')).sort();
  for (const name of crtFiles) requireX64(requirePath(path.join(crt, name), 'file'));
  const stage = fs.mkdtempSync(path.join(desktop, 'runtime-stage-'));
  try {
    for (const entry of [...binaries, ...dataFolders]) copy(path.join(release, entry), path.join(stage, entry));
    for (const [from, to] of Object.entries(notices)) {
      const kind = to === 'opencv-dependencies' ? 'directory' : 'file';
      copy(requirePath(path.join(source, from), kind, buildHint), path.join(stage, 'licenses', to));
    }
    for (const name of crtDlls) {
      const dll = path.join(crt, name);
      requireX64(dll);
      copy(dll, path.join(stage, name));
    }
    if (patch) fs.writeFileSync(path.join(stage, 'licenses', patch.name), patch.bytes, { flag: 'wx' });
    writeJson(path.join(stage, 'runtime-build.json'), {
      schema: 1,
      source: `${sourceUrl}/tree/${revision}`,
      checkoutRevision: revision,
      preparation: values.build ? 'built-from-checkout' : 'copied-existing-release',
      patch: patch ? { name: patch.name, sha256: patch.sha256 } : null,
      files: listPayload(stage),
    });
    // Move the previous copy aside only after staging passes validation.
    const outputExists = fs.existsSync(runtime);
    if (outputExists) requirePath(runtime, 'directory');
    const previous = `${stage}-previous`;
    if (outputExists) fs.renameSync(runtime, previous);
    try {
      fs.renameSync(stage, runtime);
    } catch (error) {
      if (outputExists) fs.renameSync(previous, runtime);
      throw error;
    }
    if (outputExists) {
      try {
        fs.rmSync(previous, { recursive: true, force: true, maxRetries: 5, retryDelay: 200 });
      } catch (error) {
        if (!['EPERM', 'EBUSY', 'ENOTEMPTY'].includes(error.code)) throw error;
        console.warn(`The new runtime is ready. Remove the previous copy after apps using it have closed: ${previous}`);
      }
    }
    console.log(`Prepared Windows x64 runtime in ${runtime}`);
    if (!values.build) console.log('Copied existing Release binaries. Use --build to build from the pinned sources for publication.');
  } finally {
    fs.rmSync(stage, { recursive: true, force: true });
  }
}

if (require.main === module) report(main);
module.exports = { verifyPreparedRuntime };
