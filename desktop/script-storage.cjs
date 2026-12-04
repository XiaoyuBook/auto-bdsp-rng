const fs = require('node:fs/promises');
const path = require('node:path');
const { randomUUID } = require('node:crypto');

const STARTER_ROOT = path.join(__dirname, 'data', 'bdsp-starter');
const MAX_TEXT = 1024 * 1024;
const SCRIPT_EXTENSION = /\.(?:txt|rng|ecs)$/i;
const INVALID_PART = /[\\:<>"|?*\x00-\x1f]|[. ]$|^(?:con|prn|aux|nul|com[1-9¹²³]|lpt[1-9¹²³])(?:\.|$)/i;

function scriptPath(value) {
  if (typeof value !== 'string' || value.length > 4096 || !SCRIPT_EXTENSION.test(value) ||
      value.split('/').some(part => !part || part.startsWith('.') || INVALID_PART.test(part))) {
    throw new Error('脚本路径无效。请使用脚本目录内的相对 .txt、.rng 或 .ecs 路径。');
  }
  return value;
}

function scriptText(text) {
  if (typeof text !== 'string' || text.includes('\0') || !text.isWellFormed() || Buffer.byteLength(text) > MAX_TEXT) {
    throw new Error('脚本文本无效，或超过 1 MiB。');
  }
  return text.replace(/^\uFEFF/, '');
}

async function stat(file) {
  try { return await fs.lstat(file); }
  catch (error) { if (error.code !== 'ENOENT') throw error; return null; }
}

async function inside(root, parts, { directory = false, create = false } = {}) {
  if (!root) return null;
  let current = root;
  for (let i = -1; i < parts.length; ++i) {
    if (i >= 0) current = path.join(current, parts[i]);
    const needsDirectory = i < parts.length - 1 || directory;
    let entry = await stat(current);
    if (!entry && create && needsDirectory) {
      try { await fs.mkdir(current); }
      catch (error) { if (error.code !== 'EEXIST') throw error; }
      entry = await stat(current);
    }
    if (!entry) return null;
    if (entry.isSymbolicLink() || (needsDirectory ? !entry.isDirectory() : !entry.isFile())) {
      throw new Error('脚本路径包含链接，或文件类型无效。');
    }
  }
  return current;
}

const utf8 = new TextDecoder('utf-8', { fatal: true });
const gb = new TextDecoder('gb18030', { fatal: true });
let gbCharacters;
function encodeGb(text) {
  if (!gbCharacters) {
    gbCharacters = new Map();
    for (let first = 0x81; first <= 0xfe; first++) {
      for (let second = 0x40; second <= 0xfe; second++) {
        if (second === 0x7f) continue;
        try {
          const value = gb.decode(Uint8Array.of(first, second));
          if (!gbCharacters.has(value)) gbCharacters.set(value, [first, second]);
        } catch { /* Unmapped legacy code point. */ }
      }
    }
  }
  const bytes = [];
  for (const char of text) {
    const cp = char.codePointAt(0);
    if (cp < 0x80) bytes.push(cp);
    else if (gbCharacters.has(char)) bytes.push(...gbCharacters.get(char));
    else if (cp >= 0x10000) {
      let pointer = cp - 0x10000 + 189000;
      const last = pointer % 10 + 0x30;
      pointer = Math.floor(pointer / 10);
      const third = pointer % 126 + 0x81;
      pointer = Math.floor(pointer / 126);
      bytes.push(Math.floor(pointer / 10) + 0x81, pointer % 10 + 0x30, third, last);
    } else {
      // GB18030's BMP four-byte ranges are ordered by Unicode scalar value.
      let low = 0, high = 39419;
      while (low <= high) {
        const mid = (low + high) >>> 1;
        const packed = [Math.floor(mid / 12600) + 0x81, Math.floor(mid / 1260) % 10 + 0x30,
          Math.floor(mid / 10) % 126 + 0x81, mid % 10 + 0x30];
        const decoded = gb.decode(Uint8Array.from(packed)).codePointAt(0);
        if (decoded < cp) low = mid + 1;
        else if (decoded > cp) high = mid - 1;
        else { bytes.push(...packed); break; }
      }
      if (low > high) throw new Error('脚本包含无法按原 GB18030 编码保存的字符。');
    }
  }
  return Buffer.from(bytes);
}

function decode(bytes) {
  let text, encoding = 'utf8';
  if (bytes[0] === 0xff && bytes[1] === 0xfe) {
    encoding = 'utf16le'; text = new TextDecoder('utf-16le', { fatal: true }).decode(bytes);
  } else if (bytes[0] === 0xfe && bytes[1] === 0xff) {
    encoding = 'utf16be'; text = new TextDecoder('utf-16be', { fatal: true }).decode(bytes);
  } else {
    try {
      text = utf8.decode(bytes);
      if (bytes[0] === 0xef && bytes[1] === 0xbb && bytes[2] === 0xbf) encoding = 'utf8bom';
    } catch { encoding = 'gb18030'; text = gb.decode(bytes); }
  }
  const crlf = text.match(/\r\n/g)?.length || 0;
  const lf = (text.match(/\n/g)?.length || 0) - crlf;
  const newline = crlf > lf ? '\r\n' : (!crlf && !lf && text.includes('\r') ? '\r' : '\n');
  return { text: scriptText(text), encoding, newline };
}

function encode(text, { encoding = 'utf8', newline = '\n' } = {}) {
  text = text.replace(/\r\n|\r|\n/g, newline);
  if (encoding === 'gb18030') return encodeGb(text);
  if (encoding === 'utf16le') return Buffer.from('\uFEFF' + text, 'utf16le');
  if (encoding === 'utf16be') return Buffer.from('\uFEFF' + text, 'utf16le').swap16();
  return Buffer.from((encoding === 'utf8bom' ? '\uFEFF' : '') + text, 'utf8');
}

async function readFile(file, limit = MAX_TEXT) {
  const handle = await fs.open(file, 'r');
  try {
    const bytes = Buffer.allocUnsafe(limit + 1);
    let length = 0;
    while (length < bytes.length) {
      const { bytesRead } = await handle.read(bytes, length, bytes.length - length, null);
      if (!bytesRead) break;
      length += bytesRead;
    }
    if (length > limit) throw new Error('脚本文件超过容量限制。');
    return bytes.subarray(0, length);
  } finally { await handle.close(); }
}

function category(relative) {
  const rules = [['测种', 'seed'], ['过帧', 'advance'], ['过场', 'transition'], ['取名', 'naming'],
    ['反查', 'reverse'], ['逃跑', 'escape'], ['录屏', 'record']];
  return rules.find(([word]) => relative.includes(word))?.[1] ||
    (/^(?:阿尔宙斯|达克莱伊|冥王龙|玫瑰公园|红圣菇|美梦神|谢米|御三家撞帧)\.txt$/u.test(relative) ? 'shiny' : 'misc');
}

function params(text) {
  const entries = new Map();
  for (const line of text.split(/\r\n|\r|\n/)) {
    if (!line.trim() || line.trimStart().startsWith('#')) continue;
    const match = /^\s*(_[^=\s]+)\s*=\s*([^#]*?)\s*(?:#.*)?$/u.exec(line);
    if (!match) break;
    const value = /^[+-]?\d+$/.test(match[2]) && Number.isSafeInteger(Number(match[2])) ? Number(match[2]) : match[2];
    entries.set(match[1], value);
  }
  return Object.fromEntries(entries);
}

function createStorage({ userData, existingRoot, legacyRoot, readOnly = false }) {
  const dataRoot = path.resolve(userData);
  const edited = path.join(dataRoot, 'script-overrides');
  const original = existingRoot ? path.resolve(existingRoot) : null;
  const legacy = !readOnly && legacyRoot ? path.resolve(legacyRoot) : null;
  const roots = [...new Set((readOnly ? [original] : [edited, legacy && path.join(legacy, 'script'), original]).filter(Boolean))];
  let pendingWrites = Promise.resolve();

  async function find(relative) {
    const parts = scriptPath(relative).split('/');
    for (const root of roots) {
      const file = await inside(root, parts);
      if (file) return { file, root };
    }
    return null;
  }

  async function read(relative) {
    const found = await find(relative);
    if (!found) throw new Error('脚本不存在。');
    return { text: decode(await readFile(found.file)).text };
  }

  async function scan(root, parts, files) {
    if (parts.length > 12) return;
    const directory = await inside(root, parts, { directory: true });
    if (!directory) return;
    for (const entry of await fs.readdir(directory, { withFileTypes: true })) {
      if (entry.name.startsWith('.') || INVALID_PART.test(entry.name) || files.size >= 2000) continue;
      const relative = [...parts, entry.name].join('/');
      if (entry.isDirectory()) await scan(root, [...parts, entry.name], files);
      else if (entry.isFile() && SCRIPT_EXTENSION.test(entry.name)) {
        if (!files.has(relative.toLowerCase())) files.set(relative.toLowerCase(), { relative, root });
      }
    }
  }

  async function list() {
    const files = new Map();
    for (const root of roots) await scan(root, [], files);
    return Promise.all([...files.values()].sort((a, b) => a.relative.localeCompare(b.relative, 'zh-CN')).map(async ({ relative, root }) => {
      let scriptParams = {};
      try { scriptParams = params((await read(relative)).text); }
      catch { /* The read request reports file and encoding errors explicitly. */ }
      return { path: relative, name: path.posix.basename(relative), category: category(relative), params: scriptParams, builtin: root === original };
    }));
  }

  function save(relative, text) {
    const parts = scriptPath(relative).split('/');
    text = scriptText(text);
    const operation = pendingWrites.then(async () => {
      await fs.mkdir(dataRoot, { recursive: true });
      const found = await find(relative);
      const previous = found && decode(await readFile(found.file));
      const bytes = encode(text, previous || undefined);
      if (bytes.length > MAX_TEXT) throw new Error('按原编码保存后，脚本文件超过 1 MiB。');
      const directory = await inside(edited, parts.slice(0, -1), { directory: true, create: true });
      const target = path.join(directory, parts.at(-1));
      const temp = path.join(directory, `.${randomUUID()}.tmp`);
      try {
        await fs.writeFile(temp, bytes, { flag: 'wx' });
        await inside(edited, parts);
        await fs.rename(temp, target);
      } finally { await fs.rm(temp, { force: true }); }
    });
    pendingWrites = operation.catch(() => {});
    return operation;
  }

  // Native compilation eagerly reads lib/*.ecs and the video host loads ImgLabel/*.IL.
  // Make a per-run snapshot containing just regular files in those approved directories.
  async function stage(relative, { signal } = {}) {
    signal?.throwIfAborted();
    const parent = scriptPath(relative).split('/').slice(0, -1);
    await fs.mkdir(dataRoot, { recursive: true });
    const root = await fs.mkdtemp(path.join(dataRoot, 'script-run-'));
    const close = () => fs.rm(root, { recursive: true, force: true, maxRetries: 4, retryDelay: 30 });
    try {
      signal?.throwIfAborted();
      let totalBytes = 0;
      for (const [folder, extension] of [['lib', /\.ecs$/i], ['ImgLabel', /\.il$/i]]) {
        const subdir = [...parent, folder];
        const sources = roots.map(source => [source, subdir]);
        if (legacy) sources.push([legacy, [folder]]);
        // Legacy projects may keep .IL files alongside the scripts or the EXE.
        if (folder === 'ImgLabel') {
          sources.push(...roots.map(source => [source, parent]));
          if (legacy) sources.push([legacy, []]);
        }
        const copied = new Set();
        for (const [source, parts] of sources) {
          signal?.throwIfAborted();
          const directory = await inside(source, parts, { directory: true });
          if (!directory) continue;
          for (const entry of await fs.readdir(directory, { withFileTypes: true })) {
            if (!extension.test(entry.name) || entry.name.startsWith('.') || INVALID_PART.test(entry.name)) continue;
            if (entry.isSymbolicLink()) throw new Error('脚本的库或图像标签不能使用链接。');
            const name = entry.name.toLowerCase();
            if (!entry.isFile() || copied.has(name)) continue;
            const safeFile = await inside(source, [...parts, entry.name]);
            if (!safeFile) continue;
            signal?.throwIfAborted();
            const bytes = await readFile(safeFile, folder === 'lib' ? MAX_TEXT : 8 * MAX_TEXT);
            signal?.throwIfAborted();
            totalBytes += bytes.length;
            if (totalBytes > 32 * MAX_TEXT || copied.size >= 2000) throw new Error('脚本的库或图像标签超过容量限制。');
            const target = path.join(root, folder);
            await fs.mkdir(target, { recursive: true });
            await fs.writeFile(path.join(target, entry.name), folder === 'lib' ? decode(bytes).text : bytes, { flag: 'wx' });
            copied.add(name);
          }
        }
      }
      signal?.throwIfAborted();
      return { root, close };
    } catch (error) {
      await close();
      throw error;
    }
  }

  return { read, list, save, stage, close: () => pendingWrites };
}

module.exports = { createStorage, scriptPath, scriptText, STARTER_ROOT };
