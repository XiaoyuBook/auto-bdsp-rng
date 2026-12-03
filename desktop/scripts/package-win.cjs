const fs = require('node:fs');
const { createRequire, isBuiltin } = require('node:module');
const path = require('node:path');
const { parseArgs } = require('node:util');
const pkg = require('../package.json');
const { desktop, project, frontend, runtime, requireWindowsX64, requirePath, run, buildFrontend, electronDistribution,
  copy, writeJson, report } = require('./common.cjs');
const { verifyPreparedRuntime } = require('./prepare-runtime.cjs');

const name = 'Auto-BDSP-RNG';
const folder = `${name}-${pkg.version}-win-x64`;

function copyFrontendNotices(destination) {
  const modules = path.join(frontend, 'node_modules');
  const manifest = require(path.join(frontend, 'package.json'));
  const lock = require(path.join(frontend, 'package-lock.json'));
  const visited = new Set();
  const components = [];
  function visit(moduleName) {
    if (visited.has(moduleName)) return;
    visited.add(moduleName);
    const moduleDir = path.join(modules, moduleName);
    const file = requirePath(path.join(moduleDir, 'package.json'), 'file', 'Run npm ci in frontend.');
    const info = JSON.parse(fs.readFileSync(file, 'utf8'));
    if (info.version !== lock.packages[`node_modules/${moduleName}`]?.version) {
      throw new Error(`Installed frontend dependency ${moduleName} does not match the lockfile. Run npm ci in frontend.`);
    }
    const notices = fs.readdirSync(moduleDir).filter(name => /^(license|licence|notice|copying)(?:\.|$)/i.test(name));
    if (!notices.length) throw new Error(`Missing license for frontend dependency ${moduleName}.`);
    for (const notice of notices) {
      const to = `${moduleName.replaceAll('/', '_')}-${info.version}-${notice}`;
      copy(requirePath(path.join(moduleDir, notice), 'file'), path.join(destination, to));
    }
    components.push({ name: moduleName, version: info.version, license: info.license });
    for (const dependency of Object.keys(info.dependencies || {}).sort()) visit(dependency);
  }
  for (const moduleName of Object.keys(manifest.dependencies || {}).sort()) visit(moduleName);
  // The production renderer also contains Vite's modulepreload polyfill.
  const vite = require(path.join(modules, 'vite', 'package.json'));
  if (vite.version !== lock.packages['node_modules/vite']?.version) {
    throw new Error('Installed Vite does not match the lockfile. Run npm ci in frontend.');
  }
  copy(requirePath(path.join(modules, 'vite', 'LICENSE.md'), 'file'), path.join(destination, `vite-${vite.version}-LICENSE.md`));
  components.push({ name: vite.name, version: vite.version, license: vite.license });
  writeJson(path.join(destination, 'components.json'), components);
}

function copyDesktop(destination) {
  for (const entry of fs.readdirSync(desktop, { withFileTypes: true })) {
    if (entry.name.endsWith('.cjs') || ['data', 'src', 'static-data'].includes(entry.name)) {
      copy(path.join(desktop, entry.name), path.join(destination, entry.name));
    }
  }
}

function verifyAppModules(app) {
  const directory = path.join(app, 'desktop');
  const modules = fs.readdirSync(directory, { recursive: true });
  for (const entry of modules) {
    if (!entry.endsWith('.cjs')) continue;
    const file = path.join(directory, entry);
    const resolve = createRequire(file).resolve;
    const code = fs.readFileSync(file, 'utf8');
    for (const [, request] of code.matchAll(/\brequire\(\s*['"]([^'"]+)['"]\s*\)/g)) {
      if (request === 'electron' || isBuiltin(request)) continue;
      try {
        const relative = path.relative(app, resolve(request));
        if (path.isAbsolute(relative) || relative === '..' || relative.startsWith(`..${path.sep}`)) {
          throw new Error('Dependency is outside the package');
        }
      } catch (error) {
        throw new Error(`Packaged desktop module ${entry} cannot load ${request}: ${error.message}`);
      }
    }
  }
}

function copyTrackedAssets(app, resources) {
  const git = (repository, args) => run('git', ['-C', repository, ...args], {
    encoding: 'utf8', stdio: ['ignore', 'pipe', 'pipe'],
  }).trim();
  const sourceRevision = git(project, ['rev-parse', 'HEAD']);
  const vendorPath = 'third_party/Project_Xs_CHN';
  const projectXsRevision = git(project, ['rev-parse', `${sourceRevision}:${vendorPath}`]);
  const vendor = path.join(project, vendorPath);
  const initializeHint = 'Run git submodule update --init third_party/Project_Xs_CHN to fetch the pinned Project_Xs source.';
  requirePath(vendor, 'directory', initializeHint);
  try {
    git(vendor, ['cat-file', '-e', `${projectXsRevision}^{commit}`]);
  } catch (error) {
    throw new Error(`${initializeHint}\n${error.message}`);
  }
  const destination = path.join(resources, vendorPath);
  fs.mkdirSync(destination, { recursive: true });
  function extract(repository, revision, target, paths, strip = 0) {
    const entries = git(repository, ['ls-tree', '-r', '-z', revision, '--', ...paths]).split('\0').filter(Boolean);
    if (!entries.length) throw new Error(`No tracked assets found for ${paths.join(', ')} at ${revision}.`);
    for (const entry of entries) {
      const parts = /^(100(?:644|755)) blob ([a-f\d]+)\t([^\0]+)$/.exec(entry);
      if (!parts) throw new Error(`Expected a regular tracked asset: ${entry}`);
      const [, , object, filename] = parts;
      const components = filename.split('/').slice(strip);
      if (!components.length || components.some(component => !component || component === '.' || component === '..' || /[<>:"\\|?*\x00-\x1f]/.test(component))) {
        throw new Error(`Invalid Windows asset path: ${filename}`);
      }
      const file = path.join(target, ...components);
      fs.mkdirSync(path.dirname(file), { recursive: true });
      const fd = fs.openSync(file, 'wx');
      try {
        run('git', ['-C', repository, 'cat-file', 'blob', object], { stdio: ['ignore', fd, 'inherit'] });
      } finally {
        fs.closeSync(fd);
      }
    }
  }
  extract(project, sourceRevision, app, ['script', 'docs/assets/app-icon.png']);
  const starter = 'src/auto_bdsp_rng/automation/auto_rng/starter_assets';
  extract(project, sourceRevision, path.join(app, 'desktop', 'data', 'bdsp-starter'),
    [`${starter}/seed.ecs`, `${starter}/reverse.ecs`], starter.split('/').length);
  extract(vendor, projectXsRevision, destination, ['configs', 'images', 'LICENSE']);
  const sourceDirty = Boolean(git(project, ['status', '--porcelain', '--ignore-submodules=all', '--untracked-files=all']));
  return { sourceRevision, sourceDirty, projectXsRevision };
}

function main() {
  const { values } = parseArgs({ options: {
    'electron-dir': { type: 'string' },
    'skip-build': { type: 'boolean' },
  } });
  requireWindowsX64();
  const electron = electronDistribution(values['electron-dir']);
  const runtimeRequirements = { requiresPatch: fs.existsSync(path.join(desktop, 'src', 'automation-worker.cjs')) };
  const metadata = verifyPreparedRuntime(runtime, runtimeRequirements);
  for (const entry of ['main.cjs', 'preload.cjs', 'runtime-client.cjs', 'session.cjs', 'static-jobs.cjs',
    'iv-calculator.cjs', 'static-data/pokefinder-bdsp.json', 'static-data/LICENSE.PokeFinder.txt']) {
    requirePath(path.join(desktop, entry), 'file');
  }
  if (!values['skip-build']) buildFrontend();
  const frontendDist = path.join(frontend, 'dist');
  requirePath(path.join(frontendDist, 'index.html'), 'file', 'Run npm run build in desktop.');

  const outputParent = path.join(desktop, 'dist');
  const output = path.join(outputParent, folder);
  fs.mkdirSync(outputParent, { recursive: true });
  if (fs.existsSync(output)) throw new Error(`Output already exists: ${output}\nMove the existing distribution out of the way before rebuilding.`);
  const stage = fs.mkdtempSync(path.join(outputParent, '.stage-'));
  try {
    // Preserve Chromium resources, locales, and Electron/Chromium notices.
    copy(electron.directory, stage);
    fs.renameSync(path.join(stage, 'electron.exe'), path.join(stage, `${name}.exe`));
    const resources = path.join(stage, 'resources');
    fs.rmSync(path.join(resources, 'default_app.asar'), { force: true });
    const app = path.join(resources, 'app');
    const stagedRuntime = path.join(resources, 'runtime');
    const notices = path.join(resources, 'licenses');
    fs.mkdirSync(app);
    writeJson(path.join(app, 'package.json'), { name: pkg.name, productName: 'Auto BDSP RNG', version: pkg.version, main: 'desktop/main.cjs' });
    copyDesktop(path.join(app, 'desktop'));
    copy(frontendDist, path.join(app, 'frontend', 'dist'));
    const trackedAssets = copyTrackedAssets(app, resources);
    verifyAppModules(app);
    copy(runtime, stagedRuntime);
    const copiedMetadata = verifyPreparedRuntime(stagedRuntime, runtimeRequirements);
    if (JSON.stringify(copiedMetadata) !== JSON.stringify(metadata)) {
      throw new Error('The prepared runtime changed while packaging. Retry after runtime preparation completes.');
    }
    copy(path.join(project, 'LICENSE.txt'), path.join(notices, 'auto-bdsp-rng-LICENSE.txt'));
    copyFrontendNotices(path.join(notices, 'frontend'));
    writeJson(path.join(notices, 'build.json'), {
      applicationVersion: pkg.version,
      platform: 'win32',
      arch: 'x64',
      electronVersion: electron.version,
      ...trackedAssets,
      runtimeSource: metadata.source,
      runtimePreparation: metadata.preparation,
      runtimePatch: metadata.patch ?? null,
      microsoftVcRedistribution: 'https://learn.microsoft.com/cpp/windows/redistributing-visual-cpp-files',
    });
    fs.renameSync(stage, output);
    console.log(`Windows x64 distribution: ${output}`);
    if (metadata.preparation === 'copied-existing-release') {
      console.log('This package uses existing native binaries. Rebuild the pinned sources before publishing.');
    }
  } finally {
    fs.rmSync(stage, { recursive: true, force: true });
  }
}

report(main);
