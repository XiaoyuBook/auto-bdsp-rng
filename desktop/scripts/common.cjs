const { spawnSync } = require('node:child_process');
const fs = require('node:fs');
const path = require('node:path');
const pkg = require('../package.json');

const desktop = path.resolve(__dirname, '..');
const project = path.resolve(desktop, '..');
const frontend = path.join(project, 'frontend');
const runtime = path.join(desktop, 'runtime');

function requireWindowsX64() {
  if (process.platform !== 'win32' || process.arch !== 'x64') {
    throw new Error('Use an x64 Node.js installation on Windows for the desktop distribution.');
  }
}

function requirePath(file, kind, hint = '') {
  const stat = fs.lstatSync(file, { throwIfNoEntry: false });
  if (!(kind === 'directory' ? stat?.isDirectory() : stat?.isFile())) {
    throw new Error(`Missing ${kind}: ${file}${hint ? `\n${hint}` : ''}`);
  }
  return file;
}

function run(program, args, options = {}) {
  const result = spawnSync(program, args, { stdio: 'inherit', windowsHide: true, ...options });
  if (result.error) throw result.error;
  if (result.status !== 0) {
    throw new Error(`${program} failed (${result.signal || result.status})${result.stderr ? `: ${result.stderr.trim()}` : '.'}`);
  }
  return result.stdout;
}

function buildFrontend() {
  const npm = process.env.npm_execpath;
  if (!npm) throw new Error('Run this script through the desktop npm command to build the frontend.');
  run(process.execPath, [npm, '--prefix', frontend, 'run', 'build'], { cwd: project });
}

function electronDistribution(explicitDirectory) {
  const directory = explicitDirectory ? path.resolve(explicitDirectory) : path.join(desktop, 'node_modules', 'electron', 'dist');
  const hint = 'Run npm ci followed by npx --no install-electron in desktop, or pass --electron-dir with the extracted official Windows x64 distribution.';
  const executable = requirePath(path.join(directory, 'electron.exe'), 'file', hint);
  const version = fs.readFileSync(requirePath(path.join(directory, 'version'), 'file', hint), 'utf8').trim().replace(/^v/, '');
  if (version !== pkg.devDependencies.electron) {
    throw new Error(`Expected Electron ${pkg.devDependencies.electron}, found ${version} in ${directory}.`);
  }
  requireX64(executable);
  for (const file of ['LICENSE', 'LICENSES.chromium.html']) {
    requirePath(path.join(directory, file), 'file', hint);
  }
  return { directory, executable, version };
}

function requireX64(file) {
  const fd = fs.openSync(file, 'r');
  try {
    const header = Buffer.alloc(64);
    const pe = Buffer.alloc(6);
    if (fs.readSync(fd, header, 0, header.length, 0) !== header.length || header.toString('ascii', 0, 2) !== 'MZ' ||
        fs.readSync(fd, pe, 0, pe.length, header.readUInt32LE(0x3c)) !== pe.length || pe.readUInt32LE(0) !== 0x4550 ||
        pe.readUInt16LE(4) !== 0x8664) {
      throw new Error(`Expected a Windows x64 executable or DLL: ${file}`);
    }
  } finally {
    fs.closeSync(fd);
  }
}

function copy(from, to) {
  fs.mkdirSync(path.dirname(to), { recursive: true });
  fs.cpSync(from, to, {
    recursive: true,
    errorOnExist: true,
    force: false,
    filter(file) {
      const stat = fs.lstatSync(file);
      if (!stat.isFile() && !stat.isDirectory()) throw new Error(`Cannot distribute non-regular path: ${file}`);
      return true;
    },
  });
}

function writeJson(file, value) {
  fs.writeFileSync(file, `${JSON.stringify(value, null, 2)}\n`, 'utf8');
}

function report(task) {
  try {
    task();
  } catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}

module.exports = { desktop, project, frontend, runtime, requireWindowsX64, requirePath, run, buildFrontend,
  electronDistribution, requireX64, copy, writeJson, report };
