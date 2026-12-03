const { createHash } = require('node:crypto');
const fs = require('node:fs');
const fsp = require('node:fs/promises');
const { Readable, Writable, Transform } = require('node:stream');
const { pipeline } = require('node:stream/promises');
const { crc32, createInflateRaw } = require('node:zlib');
const path = require('node:path');

const MAX_ZIP_SIZE = 2 * 1024 ** 3;
const MAX_EXPANDED_SIZE = 4 * 1024 ** 3;
const MAX_INDEX_SIZE = 32 * 1024 ** 2;
const MAX_FILES = 50_000;
const SHA256 = /^[0-9a-f]{64}$/;
const VERSION = /^(0|[1-9]\d{0,8})\.(0|[1-9]\d{0,8})\.(0|[1-9]\d{0,8})$/;
const APP_NAME = 'auto-bdsp-rng-desktop';
const EXE = 'Auto-BDSP-RNG.exe';
const APP_METADATA = 'resources/app/package.json';
const PLATFORM = 'windows-x64';
const utf8 = new TextDecoder('utf-8', { fatal: true });
const DEVICE = /^(?:con|prn|aux|nul|com[0-9¹²³]|lpt[0-9¹²³]|conin\$|conout\$)(?:\.|$)/i;

function requireValid(condition, message) {
  if (!condition) throw new Error(message);
}

function versionOrder(a, b) {
  const left = a.split('.').map(Number);
  const right = b.split('.').map(Number);
  return left[0] - right[0] || left[1] - right[1] || left[2] - right[2];
}

function safePath(relative) {
  requireValid(typeof relative === 'string' && relative.length <= 512, '更新包路径无效。');
  const components = relative.split('/');
  requireValid(components.every(part => part && part !== '.' && part !== '..' &&
    !/[\x00-\x1f<>:"\\|?*~]/u.test(part) && !/[ .]$/.test(part) && !DEVICE.test(part)), `更新包路径无效：${relative}`);
  return relative;
}

function checkedNames() {
  const seen = new Map();
  return (relative, directory = false) => {
    let name = '';
    const parts = safePath(relative).split('/');
    for (let i = 0; i < parts.length; i += 1) {
      name += (i ? '/' : '') + parts[i];
      const key = name.normalize('NFC').toLowerCase();
      const folder = directory || i < parts.length - 1;
      const previous = seen.get(key);
      requireValid(!previous || (folder && previous.folder && previous.name === name), `更新包路径冲突：${name}`);
      seen.set(key, { name, folder });
    }
  };
}

function isManaged(relative) {
  const parts = relative.toLowerCase().split('/');
  const [root] = parts;
  if (parts.some((part, index) => /\.il$/.test(part) || (part === 'script' && index !== 2) ||
    (['lib', 'imglabel', 'seed-config', 'user-data', 'userdata'].includes(part) &&
      (index < 2 || (parts[1] === 'app' && parts[2] === 'script'))))) return false;
  if (parts.length === 1) {
    return root === EXE.toLowerCase() || /^(?:(?:chrome_(?:100|200)_percent|resources)\.pak|(?:d3dcompiler_47|dxcompiler|dxil|ffmpeg|vk_swiftshader|vulkan-1)\.dll|icudtl\.dat|snapshot_blob\.bin|v8_context_snapshot\.bin|vk_swiftshader_icd\.json|version|license|licenses\.chromium\.html)$/.test(root);
  }
  return root === 'locales' || (root === 'resources' &&
    ['app', 'runtime', 'licenses', 'third_party'].includes(parts[1]) && parts.length >= 3);
}

async function readAt(file, length, offset) {
  const buffer = Buffer.alloc(length);
  const { bytesRead } = await file.read(buffer, 0, length, offset);
  requireValid(bytesRead === length, '更新 ZIP 不完整。');
  return buffer;
}

async function readIndex(file) {
  const { size } = await file.stat();
  requireValid(size >= 22 && size <= MAX_ZIP_SIZE, '更新 ZIP 大小无效。');
  const tail = await readAt(file, Math.min(size, 65_557), Math.max(0, size - 65_557));
  let eocd = tail.length - 22;
  for (; eocd >= 0; eocd -= 1) {
    if (tail.readUInt32LE(eocd) === 0x06054b50 && eocd + 22 + tail.readUInt16LE(eocd + 20) === tail.length) break;
  }
  requireValid(eocd >= 0 && tail.readUInt32LE(eocd + 4) === 0, '更新 ZIP 格式无效。');
  const count = tail.readUInt16LE(eocd + 10);
  const indexLength = tail.readUInt32LE(eocd + 12);
  const indexOffset = tail.readUInt32LE(eocd + 16);
  requireValid(count > 0 && count <= MAX_FILES && count === tail.readUInt16LE(eocd + 8) &&
    indexLength <= MAX_INDEX_SIZE && indexOffset + indexLength === size - tail.length + eocd, '更新 ZIP 索引无效或超出限制。');
  const index = await readAt(file, indexLength, indexOffset);
  const claim = checkedNames();
  const entries = new Map();
  let cursor = 0;
  let expanded = 0;
  while (cursor < indexLength && entries.size < count) {
    requireValid(cursor + 46 <= indexLength && index.readUInt32LE(cursor) === 0x02014b50, '更新 ZIP 索引不完整。');
    const flags = index.readUInt16LE(cursor + 8);
    const method = index.readUInt16LE(cursor + 10);
    const checksum = index.readUInt32LE(cursor + 16);
    const packed = index.readUInt32LE(cursor + 20);
    const length = index.readUInt32LE(cursor + 24);
    const nameLength = index.readUInt16LE(cursor + 28);
    const attributes = index.readUInt32LE(cursor + 38);
    const offset = index.readUInt32LE(cursor + 42);
    const next = cursor + 46 + nameLength + index.readUInt16LE(cursor + 30) + index.readUInt16LE(cursor + 32);
    requireValid(next <= indexLength && nameLength <= 2048 && index.readUInt16LE(cursor + 34) === 0 &&
      !(flags & ~0x80e) && [0, 8].includes(method) && (method !== 0 || packed === length) &&
      offset + 30 + nameLength + packed <= indexOffset, '更新 ZIP 包含无效或不支持的条目。');
    const rawName = index.subarray(cursor + 46, cursor + 46 + nameLength);
    const name = utf8.decode(rawName);
    const directory = name.endsWith('/');
    const type = attributes >>> 28;
    requireValid((type === 0 || type === (directory ? 4 : 8)) && !(attributes & 0x400) &&
      (!directory || length === 0) && !entries.has(name), '更新 ZIP 包含不安全或重复的文件类型。');
    claim(directory ? name.slice(0, -1) : name, directory);
    expanded += length;
    requireValid(expanded <= MAX_EXPANDED_SIZE, '更新 ZIP 展开体积超出限制。');
    entries.set(name, { method, flags, packed, length, name, rawName, offset, directory, indexOffset, checksum });
    cursor = next;
  }
  requireValid(cursor === indexLength && entries.size === count, '更新 ZIP 索引条目数量不匹配。');
  return entries;
}

async function extractEntry(filename, file, entry, output) {
  const header = await readAt(file, 30, entry.offset);
  const nameLength = header.readUInt16LE(26);
  requireValid(header.readUInt32LE(0) === 0x04034b50 && header.readUInt16LE(6) === entry.flags &&
    header.readUInt16LE(8) === entry.method && nameLength === entry.rawName.length &&
    (await readAt(file, nameLength, entry.offset + 30)).equals(entry.rawName), `更新 ZIP 条目头无效：${entry.name}`);
  const offset = entry.offset + 30 + nameLength + header.readUInt16LE(28);
  requireValid(offset + entry.packed <= entry.indexOffset, `更新 ZIP 文件范围无效：${entry.name}`);
  const hash = createHash('sha256');
  let bytes = 0;
  let checksum = 0;
  const verify = new Transform({ transform(chunk, encoding, done) {
    bytes += chunk.length;
    if (bytes > entry.length) return done(new Error(`更新文件超出标记的大小：${entry.name}`));
    hash.update(chunk);
    checksum = crc32(chunk, checksum);
    done(null, chunk);
  } });
  if (entry.packed) {
    const input = fs.createReadStream(filename, { start: offset, end: offset + entry.packed - 1 });
    await pipeline(input, ...(entry.method === 8 ? [createInflateRaw()] : []), verify, output);
  } else {
    await pipeline(Readable.from([]), verify, output);
  }
  requireValid(bytes === entry.length && checksum === entry.checksum, `更新文件大小或 CRC 校验失败：${entry.name}`);
  return hash.digest('hex');
}

async function parseEntry(filename, file, entry) {
  requireValid(entry && !entry.directory && entry.length <= 8 * 1024 ** 2, '更新包清单缺失或过大。');
  const result = [];
  await extractEntry(filename, file, entry, new Writable({ write(chunk, _, done) { result.push(chunk); done(); } }));
  return JSON.parse(utf8.decode(Buffer.concat(result)).replace(/^\uFEFF/, ''));
}

function manifestEntries(value, asset) {
  requireValid(value?.schema_version === 1 && value.application === APP_NAME && value.platform === PLATFORM &&
    value.from_version === asset.from && value.to_version === asset.to && Array.isArray(value.files) &&
    Array.isArray(value.remove) && value.files.length + value.remove.length <= MAX_FILES, '增量更新清单与发行版不匹配。');
  const claim = checkedNames();
  const parse = (object, remove) => {
    const { path: relative, size, sha256, previous_sha256: previous, preserve_if_modified: preserve = false } = object ?? {};
    claim(relative);
    requireValid(isManaged(relative) && SHA256.test(sha256) && (remove || (Number.isSafeInteger(size) && size >= 0 &&
      (previous === null || previous === undefined || SHA256.test(previous)))) && typeof preserve === 'boolean', `增量更新文件清单无效：${relative}`);
    return { relative, sha256, size, previous: remove ? sha256 : previous ?? null, preserve, remove };
  };
  return [...value.files.map(entry => parse(entry, false)), ...value.remove.map(entry => parse(entry, true))];
}

function assertAppMetadata(metadata, version) {
  requireValid(metadata?.name === APP_NAME && metadata.version === version && metadata.main === 'desktop/main.cjs', '更新 ZIP 中的桌面应用版本或入口不匹配。');
}

async function stageZip(filename, asset, destination) {
  const file = await fsp.open(filename, 'r');
  try {
    const entries = await readIndex(file);
    let operations;
    let archiveName;
    if (asset.from) {
      operations = manifestEntries(await parseEntry(filename, file, entries.get('update.json')), asset);
      const names = new Set(['update.json', ...operations.filter(op => !op.remove).map(op => `payload/${op.relative}`)]);
      requireValid(entries.size === names.size && [...entries.keys()].every(name => names.has(name)), '增量 ZIP 与清单内容不一致。');
      archiveName = relative => `payload/${relative}`;
    } else {
      const folder = `Auto-BDSP-RNG-${asset.to}-win-x64/`;
      const wrapped = entries.has(`${folder}${EXE}`);
      archiveName = relative => wrapped ? folder + relative : relative;
      operations = [];
      for (const entry of entries.values()) {
        if (wrapped && entry.name === folder) continue;
        requireValid(!wrapped || entry.name.startsWith(folder), '完整 ZIP 的文件不在发行版目录中。');
        if (entry.directory) continue;
        const relative = wrapped ? entry.name.slice(folder.length) : entry.name;
        // Full archives may include optionally bundled user folders; these never enter the transaction.
        if (isManaged(relative)) operations.push({ relative, size: entry.length, remove: false });
      }
      requireValid(entries.has(archiveName(EXE)) && entries.has(archiveName('resources/app/desktop/main.cjs')) &&
        entries.has(archiveName('resources/app/frontend/dist/index.html')) && entries.has(archiveName('resources/runtime/poke-runtime.exe')),
      '完整 ZIP 缺少 Electron 发行版必需文件。');
    }
    assertAppMetadata(await parseEntry(filename, file, entries.get(archiveName(APP_METADATA))), asset.to);
    for (const operation of operations) {
      if (operation.remove) continue;
      const entry = entries.get(archiveName(operation.relative));
      requireValid(entry && !entry.directory && entry.length === operation.size, `更新文件大小不符：${operation.relative}`);
      const target = path.join(destination, operation.relative);
      await fsp.mkdir(path.dirname(target), { recursive: true });
      const sha256 = await extractEntry(filename, file, entry, fs.createWriteStream(target, { flags: 'wx' }));
      requireValid(!operation.sha256 || sha256 === operation.sha256, `更新文件 SHA-256 校验失败：${operation.relative}`);
      operation.sha256 = sha256;
    }
    return operations;
  } finally {
    await file.close();
  }
}

module.exports = { APP_NAME, APP_METADATA, EXE, MAX_FILES, MAX_ZIP_SIZE, SHA256, VERSION, assertAppMetadata,
  checkedNames, isManaged, requireValid, safePath, stageZip, versionOrder };
