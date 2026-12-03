const { mkdir, readFile, rename, rm, writeFile } = require('node:fs/promises');
const path = require('node:path');
const { randomUUID } = require('node:crypto');
const { setTimeout: wait } = require('node:timers/promises');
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

function lowerHalf({ width, height }) {
  const y = Math.floor(height / 2);
  return { x: 0, y, w: width, h: height - y };
}

function defaultRect(id, { width, height }) {
  const reverse = reverseDefaults.get(id);
  if (reverse) return clipRect(reverse, { width, height });
  if (id === 'shinyDialog') {
    const calibrated = clipRect(shinyDialogDefault, { width, height });
    return calibrated ?? lowerHalf({ width, height });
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

function createOcr({ createClient, frames, userData, isBusy = () => false, tapButton,
  isControllerReady = () => Boolean(tapButton), pageSettleMs = 2_000, newFrameTimeoutMs = 3_000 }) {
  const directory = path.join(userData, 'ocr');
  const filename = path.join(directory, 'regions-v1.json');
  let custom = new Map();
  let loaded;
  let saveQueue = Promise.resolve();
  let active;
  let client;
  let clientReaped = Promise.resolve();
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
    const next = new Map(custom);
    if (region) next.set(id, region);
    else next.delete(id);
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
    const fallback = region && reverseDefaults.has(id) ? null
      : region && id === 'shinyDialog' ? lowerHalf(size) : defaultRect(id, size);
    return { rect: fallback, isDefault: Boolean(fallback) };
  }

  function cancel(message = 'OCR 识别已取消。', code = 'OCR_CANCELLED') {
    if (!active || active.signal.aborted) return;
    active.controller.abort(Object.assign(new Error(message), { code }));
    const recognizer = client;
    client = undefined;
    if (recognizer) {
      recognizer.terminate();
      clientReaped = Promise.allSettled([clientReaped, Promise.resolve().then(() => recognizer.close())]);
    }
  }

  async function run(operation) {
    if (active || isBusy()) throw new Error('已有 OCR 识别或其他任务正在运行，请稍后再试。');
    const controller = new AbortController();
    const { signal } = controller;
    const job = { controller, signal };
    active = job;
    try {
      return await operation(job);
    } catch (error) {
      signal.throwIfAborted();
      throw error;
    } finally {
      if (active === job) active = undefined;
    }
  }

  async function inspect(job, frame, [id, , , nativeField], retain = true) {
    const { signal } = job;
    signal.throwIfAborted();
    const region = custom.get(id);
    const { rect } = resolve(id, frame);
    if (!validRect(rect, frame)) throw new Error(`请先在当前视频画面中框选并保存 OCR 区域（${id}）。`);
    const png = await encodeBgrPng(cropBgr(frame, rect));
    signal.throwIfAborted();
    if (png.length > maxPngBytes) throw new Error('OCR 区域图像过大，请缩小选区。');
    frames.get({ sourceId: frame.sourceId });
    if (!client) {
      await clientReaped;
      signal.throwIfAborted();
      client = createClient('ocr', { startupTimeout: 30_000 });
    }
    const params = { imageBase64: png.toString('base64'), operation: 'text' };
    if (nativeField) {
      params.operation = 'field';
      params.field = nativeField;
      params.regions = { [nativeField]: [0, 0, rect.w, rect.h] };
    }
    let abort;
    const cancelled = new Promise((_, reject) => {
      abort = () => reject(signal.reason);
      signal.addEventListener('abort', abort, { once: true });
    });
    let result;
    try { result = await Promise.race([client.call('ocr.inspect', params, 60_000), cancelled]); }
    finally { signal.removeEventListener('abort', abort); }
    signal.throwIfAborted();
    frames.get({ sourceId: frame.sourceId });
    if (typeof result?.text !== 'string') throw new Error('OCR 原生运行时返回无效结果。');
    const text = result.text.trim();
    if (retain && custom.get(id) === region) results.set(id, { text, sourceId: frame.sourceId });
    return { text, ok: text.length > 0 };
  }

  async function newerFrame(previous, signal) {
    const expires = performance.now() + newFrameTimeoutMs;
    do {
      signal.throwIfAborted();
      const frame = frames.get({ sourceId: previous.sourceId });
      if (frame.frameId > previous.frameId) return frame;
      await wait(30, undefined, { signal });
    } while (performance.now() < expires);
    throw new Error('未收到新的视频画面。');
  }

  async function testAll(job, payload) {
    const { signal } = job;
    if (!tapButton || !isControllerReady()) throw new Error('请先连接伊机控，以便翻到能力值页。');
    const notes = selectFrame(payload);
    const output = {};
    for (const field of fields.slice(0, 2)) output[field[0]] = await inspect(job, notes, field);
    signal.throwIfAborted();
    const beforeFlip = frames.get({ sourceId: notes.sourceId });
    await tapButton('RIGHT', 100, signal);
    const afterFlip = pageSettleMs > 0 ? frames.get({ sourceId: notes.sourceId }) : beforeFlip;
    await wait(pageSettleMs, undefined, { signal });
    const stats = await newerFrame(afterFlip, signal);
    for (const field of fields.slice(2, 8)) output[field[0]] = await inspect(job, stats, field);
    return { results: output };
  }

  async function calibrateShiny(job, payload) {
    const timeoutMs = payload.timeoutMs ?? 45_000;
    if (!Number.isInteger(timeoutMs) || timeoutMs < 100 || timeoutMs > 120_000) throw new Error('闪光校准的超时时间无效。');
    const starter = payload.starter === true;
    const stages = [
      { field: 'shinyDialog', pattern: starter ? /去吧|上吧/ : /出[现現]了/ },
      { field: starter ? 'starterBattle' : 'shinyDialog', pattern: starter ? /战斗|戰鬥/ : /去吧|上吧/ },
    ];
    let frame = selectFrame(payload);
    const observed = [];
    for (const [index, stage] of stages.entries()) {
      const field = fields.find(([id]) => id === stage.field);
      const timer = setTimeout(() => cancel(`闪光校准未识别到第 ${index + 1} 个画面标志。`, 'OCR_CALIBRATION_TIMEOUT'), timeoutMs);
      try {
        for (;;) {
          const { text } = await inspect(job, frame, field, false);
          if (stage.pattern.test(text.normalize('NFKC').replace(/[\p{P}\s]/gu, ''))) {
            observed.push(frame.ts ?? Date.now());
            break;
          }
          await wait(100, undefined, { signal: job.signal });
          frame = await newerFrame(frame, job.signal);
        }
      } finally { clearTimeout(timer); }
      if (index === 0) frame = await newerFrame(frame, job.signal);
    }
    return { intervalMs: Math.max(0, observed[1] - observed[0]) };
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
    if (command === 'ocr.cancel') return cancel();
    if (command === 'ocr.testAll') return run(job => testAll(job, payload));
    if (command === 'ocr.calibrateShiny') return run(job => calibrateShiny(job, payload));
    const field = fields.find(([id]) => id === payload.id);
    if (!field) throw new Error('未找到所选 OCR 区域。');
    const [id] = field;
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
    if (command === 'ocr.resetRegion') {
      const pending = saveQueue.then(() => save(id, null, () => {
        if (closed) throw new Error('OCR 服务已关闭。');
      }));
      saveQueue = pending.catch(() => {});
      return pending;
    }
    if (command === 'ocr.test') return run(job => inspect(job, selectFrame(payload), field));
    throw new Error('未知的 OCR 命令。');
  }

  return {
    request,
    isBusy: () => Boolean(active),
    async close() {
      closed = true;
      cancel('OCR 服务已关闭。', 'OCR_CLOSED');
      client?.terminate();
      await Promise.all([saveQueue, clientReaped, client?.close()]);
    },
  };
}

module.exports = { createOcr };
