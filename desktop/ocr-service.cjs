const { mkdir, readFile, rename, rm, writeFile } = require('node:fs/promises');
const path = require('node:path');
const { randomUUID } = require('node:crypto');
const { encodeBgrPng } = require('./frames.cjs');

const fields = [
  ['nature', '性格', 'pokemon', 'nature'],
  ['characteristic', '个性', 'pokemon', 'characteristic'],
  ['hp', 'HP', 'pokemon', 'hp'],
  ['atk', '攻击', 'pokemon', 'attack'],
  ['def', '防御', 'pokemon', 'defense'],
  ['spa', '特攻', 'pokemon', 'sp_attack'],
  ['spd', '特防', 'pokemon', 'sp_defense'],
  ['spe', '速度', 'pokemon', 'speed'],
  ['shinyDialog', '判闪对话', 'shiny'],
  ['starterBattle', '御三家战斗按钮', 'shiny'],
  ['displayTid', 'Display TID', 'tid'],
];
const maxPngBytes = 12 * 1024 * 1024;
const profileSize = { width: 1920, height: 1080 };
// Absolute source pixels calibrated in the legacy 1920×1080 capture profile.
const shinyDialogDefault = { x: 6, y: 895, w: 1914, h: 175 };
const reverseDefaults = new Map([
  ['nature', { x: 112, y: 203, w: 230, h: 64 }],
  ['characteristic', { x: 103, y: 569, w: 432, h: 64 }],
  ['hp', { x: 517, y: 197, w: 54, h: 42 }],
  ['atk', { x: 735, y: 315, w: 85, h: 64 }],
  ['def', { x: 717, y: 478, w: 115, h: 54 }],
  ['spa', { x: 224, y: 306, w: 63, h: 67 }],
  ['spd', { x: 218, y: 487, w: 85, h: 42 }],
  ['spe', { x: 475, y: 596, w: 85, h: 39 }],
]);

function clipRect(rect, { width, height }) {
  const w = Math.min(rect.w, width - rect.x);
  const h = Math.min(rect.h, height - rect.y);
  return w > 0 && h > 0 ? { x: rect.x, y: rect.y, w, h } : null;
}

function defaultRect(id, { width, height }) {
  const reverse = reverseDefaults.get(id);
  if (reverse) return clipRect(reverse, { width, height });
  if (id === 'shinyDialog') {
    const calibrated = clipRect(shinyDialogDefault, { width, height });
    if (calibrated) return calibrated;
    const y = Math.floor(height / 2);
    return { x: 0, y, w: width, h: height - y };
  }
  if (id === 'starterBattle') {
    const x = Math.min(width - 1, Math.round(width * 1540 / profileSize.width));
    const y = Math.min(height - 1, Math.round(height * 620 / profileSize.height));
    const right = Math.max(x + 1, Math.round(width * 1710 / profileSize.width));
    const bottom = Math.max(y + 1, Math.round(height * 715 / profileSize.height));
    return { x, y, w: right - x, h: bottom - y };
  }
  return null;
}

function validRect(rect, { width, height }) {
  return rect && [rect.x, rect.y, rect.w, rect.h].every(Number.isSafeInteger)
    && rect.x >= 0 && rect.y >= 0 && rect.w > 0 && rect.h > 0
    && rect.x <= width - rect.w && rect.y <= height - rect.h;
}

function validSize({ width, height }) {
  return Number.isSafeInteger(width) && width >= 1 && width <= 3840
    && Number.isSafeInteger(height) && height >= 1 && height <= 2160;
}

function cropBgr(frame, rect) {
  const { width, height, stride, format, pixels } = frame;
  if (!validSize(frame) || format !== 'BGR24' || width !== frame.sourceWidth || height !== frame.sourceHeight
    || !Number.isSafeInteger(stride) || stride < width * 3 || !Buffer.isBuffer(pixels)
    || pixels.length < stride * (height - 1) + width * 3) {
    throw new Error('原始视频帧格式无效，请换最新帧。');
  }
  const outputStride = rect.w * 3;
  const output = Buffer.allocUnsafe(outputStride * rect.h);
  for (let y = 0; y < rect.h; y++) {
    const inputOffset = (rect.y + y) * stride + rect.x * 3;
    pixels.copy(output, y * outputStride, inputOffset, inputOffset + outputStride);
  }
  return { width: rect.w, height: rect.h, stride: outputStride, pixels: output };
}

function createOcr({ createClient, frames, userData }) {
  const directory = path.join(userData, 'ocr');
  const filename = path.join(directory, 'regions-v1.json');
  let custom = new Map();
  let loaded;
  let saveQueue = Promise.resolve();
  let testing = false;
  let client;
  let closed = false;
  const results = new Map();

  function load() {
    loaded ??= (async () => {
      let saved;
      try {
        saved = JSON.parse(await readFile(filename, 'utf8'));
      } catch (error) {
        if (error.code === 'ENOENT') return;
        throw new Error('无法读取 OCR 区域配置。', { cause: error });
      }
      if (saved?.version !== 1 || !saved.regions || typeof saved.regions !== 'object') {
        throw new Error('OCR 区域配置格式无效。');
      }
      for (const [id] of fields) {
        if (!Object.hasOwn(saved.regions, id)) continue;
        const region = saved.regions[id];
        if (!region || !validSize(region) || !validRect(region.rect, region)) {
          throw new Error(`OCR 区域配置无效（${id}）。`);
        }
        custom.set(id, region);
      }
    })();
    return loaded;
  }

  function selectFrame({ frameId, sourceId }) {
    if (frameId !== undefined && (!Number.isSafeInteger(frameId) || frameId < 1)) throw new Error('OCR 帧标识无效。');
    if (sourceId !== undefined && (typeof sourceId !== 'string' || !sourceId)) throw new Error('OCR 视频源标识无效。');
    return frames.get({ frameId, sourceId });
  }

  async function save(id, region, validateFrame) {
    const next = new Map(custom).set(id, region);
    await mkdir(directory, { recursive: true });
    const temporary = `${filename}.${randomUUID()}.tmp`;
    try {
      await writeFile(temporary, JSON.stringify({ version: 1, regions: Object.fromEntries(next) }, null, 2), { encoding: 'utf8', flag: 'wx' });
      validateFrame();
      await rename(temporary, filename);
      custom = next;
      results.delete(id);
    } finally {
      await rm(temporary, { force: true });
    }
  }

  function resolve(id, size) {
    const region = custom.get(id);
    const customRect = region && (id === 'displayTid'
      ? region.width === size.width && region.height === size.height && region.rect
      : clipRect(region.rect, size));
    if (customRect) return { rect: customRect, isDefault: false };
    // A configured reverse ROI is authoritative, including when it no longer
    // intersects the frame. Only the dynamic shiny regions have a fallback.
    const fallback = region && reverseDefaults.has(id) ? null : defaultRect(id, size);
    return { rect: fallback, isDefault: Boolean(fallback) };
  }

  async function test(id, nativeField, payload) {
    if (testing) throw new Error('已有 OCR 识别正在运行，请稍后再试。');
    testing = true;
    try {
      const frame = selectFrame(payload);
      const region = custom.get(id);
      const { rect } = resolve(id, frame);
      if (!validRect(rect, frame)) throw new Error('请先在当前视频画面中框选并保存 OCR 区域。');
      const png = await encodeBgrPng(cropBgr(frame, rect));
      if (png.length > maxPngBytes) throw new Error('OCR 区域图像过大，请缩小选区。');
      if (closed) throw new Error('OCR 服务已关闭。');
      frames.get({ sourceId: frame.sourceId });
      client ??= createClient('ocr', { startupTimeout: 30_000 });
      const params = { imageBase64: png.toString('base64'), operation: 'text' };
      if (nativeField) {
        params.operation = 'field';
        params.field = nativeField;
        params.regions = { [nativeField]: [0, 0, rect.w, rect.h] };
      }
      const result = await client.call('ocr.inspect', params, 60_000);
      if (closed) throw new Error('OCR 服务已关闭。');
      frames.get({ sourceId: frame.sourceId });
      if (typeof result?.text !== 'string') throw new Error('OCR 原生运行时返回无效结果。');
      const text = result.text.trim();
      if (custom.get(id) === region) results.set(id, { text, sourceId: frame.sourceId });
      return { text, ok: text.length > 0 };
    } finally {
      testing = false;
    }
  }

  async function request(command, payload = {}) {
    if (closed) throw new Error('OCR 服务已关闭。');
    await load();
    if (closed) throw new Error('OCR 服务已关闭。');
    if (command === 'ocr.regions') {
      const frame = frames.latest();
      const size = validSize(payload) ? payload : frame ?? profileSize;
      return fields.map(([id, label, group]) => {
        const { rect, isDefault } = resolve(id, size);
        const previous = results.get(id);
        return {
          id, label, group, rect: { ...(rect ?? { x: 0, y: 0, w: 0, h: 0 }) }, isDefault,
          ...(!rect ? { invalid: true } : {}),
          ...(rect && frame && previous?.sourceId === frame.sourceId ? { lastResult: previous.text } : {}),
        };
      });
    }
    const field = fields.find(([id]) => id === payload.id);
    if (!field) throw new Error('未找到所选 OCR 区域。');
    const [id, , , nativeField] = field;
    if (command === 'ocr.setRegion') {
      const frame = selectFrame(payload);
      if (!validSize(frame) || !validRect(payload.rect, frame)) throw new Error('OCR 区域无效或超出原始画面，请重新框选。');
      const { x, y, w, h } = payload.rect;
      const region = { width: frame.sourceWidth, height: frame.sourceHeight, rect: { x, y, w, h } };
      if (frame.width !== region.width || frame.height !== region.height) throw new Error('原始视频帧尺寸无效。');
      const validateFrame = () => {
        if (closed) throw new Error('OCR 服务已关闭。');
        selectFrame({ frameId: frame.frameId, sourceId: frame.sourceId });
      };
      const pending = saveQueue.then(() => {
        validateFrame();
        return save(id, region, validateFrame);
      });
      saveQueue = pending.catch(() => {});
      return pending;
    }
    if (command === 'ocr.test') return test(id, nativeField, payload);
    throw new Error('未知的 OCR 命令。');
  }

  return {
    request,
    async close() {
      closed = true;
      client?.terminate();
      await Promise.all([saveQueue, client?.close()]);
    },
  };
}

module.exports = { createOcr };
