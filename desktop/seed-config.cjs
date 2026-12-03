const fs = require('node:fs');
const path = require('node:path');
const { createHash, randomUUID } = require('node:crypto');
const { inflateSync } = require('node:zlib');

const STARTER = 'config_starter.json';
const STARTER_LOCKS = ['template', 'npc', 'advanced', 'onePkNpc'];
const STARTER_ADVANCED = { timeDelay: 0, advanceDelay: 41, advanceDelay2: 48, timelineNpc: -1, pokemonNpc: 2 };
const STARTER_REASON = '御三家全自动使用内置眼睛模板及固定对话时序。采集时临时应用时序，保存仅修改眼睛 ROI 和匹配阈值。';
const KINDS = new Set(['normal', 'tid', 'transition']);
const MAX_TEMPLATE = 512;
const MAX_IMAGE_BYTES = 1_125_000;
const PNG_SIGNATURE = Buffer.from('89504e470d0a1a0a', 'hex');

function failure(code, message) {
  return Object.assign(new Error(message), { code });
}

function keyFor(value) {
  const id = typeof value === 'string' ? value.trim() : '';
  if (!/^[\p{L}\p{N}_.-]{1,120}\.json$/iu.test(id) || /^(?:con|prn|aux|nul|com[1-9¹²³]|lpt[1-9¹²³])\./i.test(id)) {
    throw failure('CONFIG_NAME', '配置名只能包含字母、数字、中文及 - _ .，并以 .json 结尾。');
  }
  return id.toLowerCase();
}

function rectangle(value) {
  const { x, y, w, h } = value ?? {};
  if (![x, y, w, h].every(Number.isSafeInteger) || x < 0 || y < 0 || w < 1 || h < 1) {
    throw failure('CONFIG_ROI', '眼睛范围应为非负坐标和正整数宽高。');
  }
  return { x, y, w, h };
}

function numberIn(value, label, { min = Number.MIN_SAFE_INTEGER, max = Number.MAX_SAFE_INTEGER, integer = true } = {}) {
  if (!Number.isFinite(value) || (integer && !Number.isSafeInteger(value)) || value < min || value > max) {
    throw failure('CONFIG_VALUE', `${label}无效。`);
  }
  return value;
}

function threshold(value) {
  return numberIn(value, '匹配阈值', { min: 0, max: 1, integer: false });
}

function readJson(file) {
  const info = fs.lstatSync(file);
  if (!info.isFile() || info.size > 256 * 1024) throw failure('CONFIG_FILE', '配置文件无效或太大。');
  const data = JSON.parse(fs.readFileSync(file, 'utf8').replace(/^\uFEFF/, ''));
  if (!data || typeof data !== 'object' || Array.isArray(data)) throw failure('CONFIG_FILE', '配置文件格式无效。');
  return data;
}

function readDir(dir) {
  try { return fs.readdirSync(dir, { withFileTypes: true }).filter(entry => entry.isFile() && /\.json$/i.test(entry.name)); }
  catch (error) { if (error.code === 'ENOENT') return []; throw error; }
}

function inside(root, file) {
  const relative = path.relative(root, file);
  return relative !== '..' && !relative.startsWith(`..${path.sep}`) && !path.isAbsolute(relative);
}

function ensureSubdir(root, name) {
  const dir = path.join(root, name);
  fs.mkdirSync(dir, { recursive: true });
  if (!inside(root, fs.realpathSync(dir)) || fs.lstatSync(dir).isSymbolicLink()) throw failure('CONFIG_PATH', '用户配置目录无效。');
  return dir;
}

function writeAtomic(file, data, exclusive = false) {
  const temp = path.join(path.dirname(file), `.${randomUUID()}.tmp`);
  try {
    fs.writeFileSync(temp, data, { flag: 'wx' });
    if (exclusive) fs.linkSync(temp, file);
    else fs.renameSync(temp, file);
  } finally {
    fs.rmSync(temp, { force: true });
  }
}

function grayPixel(r, g, b) {
  // OpenCV's 8-bit BGR-to-gray coefficients at a scale of 2^15.
  return (r * 9798 + g * 19235 + b * 3735 + 16384) >> 15;
}

function paeth(left, up, upperLeft) {
  const estimate = left + up - upperLeft;
  const a = Math.abs(estimate - left), b = Math.abs(estimate - up), c = Math.abs(estimate - upperLeft);
  return a <= b && a <= c ? left : b <= c ? up : upperLeft;
}

function decodePng(bytes) {
  if (bytes.length < 33 || !bytes.subarray(0, 8).equals(PNG_SIGNATURE) || bytes.toString('ascii', 12, 16) !== 'IHDR') throw Error('PNG 无效。');
  const w = bytes.readUInt32BE(16), h = bytes.readUInt32BE(20);
  if (w < 2 || h < 2 || w > MAX_TEMPLATE || h > MAX_TEMPLATE) throw Error('眼睛模板应为 2–512 像素。');
  const bitDepth = bytes[24], colorType = bytes[25];
  const channels = { 0: 1, 2: 3, 3: 1, 4: 2, 6: 4 }[colorType];
  if ((bitDepth !== 8 && !(colorType === 0 || colorType === 3) || ![1, 2, 4, 8].includes(bitDepth)) || !channels || bytes[26] || bytes[27] || bytes[28]) {
    throw Error('PNG 编码不受支持。');
  }
  const compressed = [];
  let palette;
  for (let at = 8; at + 12 <= bytes.length;) {
    const length = bytes.readUInt32BE(at);
    if (length > bytes.length - at - 12) throw Error('PNG 数据不完整。');
    const type = bytes.toString('ascii', at + 4, at + 8);
    const part = bytes.subarray(at + 8, at + 8 + length);
    if (type === 'IDAT') compressed.push(part);
    if (type === 'PLTE') palette = part;
    if (type === 'IEND') break;
    at += length + 12;
  }
  const rowBytes = Math.ceil(w * channels * bitDepth / 8);
  const leftStep = Math.ceil(channels * bitDepth / 8);
  const raw = inflateSync(Buffer.concat(compressed), { maxOutputLength: h * (rowBytes + 1) });
  if (raw.length !== h * (rowBytes + 1)) throw Error('PNG 数据不完整。');
  const result = Buffer.alloc(w * h);
  let previous = Buffer.alloc(rowBytes);
  for (let y = 0; y < h; y++) {
    const at = y * (rowBytes + 1), filter = raw[at];
    const row = raw.subarray(at + 1, at + 1 + rowBytes);
    if (filter > 4) throw Error('PNG 滤镜无效。');
    for (let i = 0; i < rowBytes && filter; i++) {
      const left = i >= leftStep ? row[i - leftStep] : 0;
      const above = previous[i], upperLeft = i >= leftStep ? previous[i - leftStep] : 0;
      const correction = filter === 1 ? left : filter === 2 ? above : filter === 3 ? (left + above) >> 1 : paeth(left, above, upperLeft);
      row[i] = (row[i] + correction) & 255;
    }
    const mask = (1 << bitDepth) - 1;
    for (let x = 0; x < w; x++) {
      const offset = x * channels;
      let gray;
      if (colorType === 2 || colorType === 6) gray = grayPixel(row[offset], row[offset + 1], row[offset + 2]);
      else {
        const bit = x * bitDepth;
        const sample = bitDepth === 8 ? row[offset] : (row[bit >> 3] >> (8 - bitDepth - (bit & 7))) & mask;
        if (colorType === 3) {
          const index = sample * 3;
          if (!palette || index + 2 >= palette.length) throw Error('PNG 调色板无效。');
          gray = grayPixel(palette[index], palette[index + 1], palette[index + 2]);
        } else gray = sample * 255 / mask;
      }
      result[y * w + x] = gray;
    }
    previous = row;
  }
  return { w, h, gray: result };
}

function templateFrom(bytes, templatePath, nativeImage) {
  if (!bytes?.length || bytes.length > MAX_IMAGE_BYTES) throw Error('眼睛模板无效或太大。');
  let decoded;
  let png = bytes;
  try { decoded = decodePng(bytes); }
  catch (error) {
    // Current Project_Xs templates are PNG. Electron also handles legacy JPEG,
    // BMP and PNG variants selected by the original PySide6 configuration editor.
    if (!nativeImage) throw error;
    const image = nativeImage.createFromBuffer(bytes);
    const { width, height } = image.getSize();
    if (width < 2 || height < 2 || width > MAX_TEMPLATE || height > MAX_TEMPLATE) throw error;
    png = image.toPNG();
    decoded = decodePng(png);
  }
  let sum = 0, squares = 0;
  for (const pixel of decoded.gray) { sum += pixel; squares += pixel * pixel; }
  const count = decoded.gray.length;
  const detailed = squares / count - (sum / count) ** 2 >= 1;
  return { ...decoded, detailed, bytes: png, templatePath, url: `data:image/png;base64,${png.toString('base64')}` };
}

function normalizeRoi(value, width, height) {
  const roi = rectangle(value);
  if (roi.w > width || roi.h > height || roi.x > width - roi.w || roi.y > height - roi.h) {
    throw failure('CONFIG_ROI', 'ROI 超出当前原始画面，请重新框选。');
  }
  return roi;
}

function cropBgr(frame, roi, grayscale = false) {
  const width = frame.sourceWidth, height = frame.sourceHeight;
  const stride = frame.stride ?? width * 3;
  if (frame.format !== 'BGR24' || !Buffer.isBuffer(frame.pixels) || !Number.isSafeInteger(stride) || stride < width * 3 || frame.pixels.length < stride * height) {
    throw failure('FRAME_INVALID', '原始视频帧格式无效，请换用最新帧。');
  }
  const output = Buffer.alloc(roi.w * roi.h * 3);
  for (let y = 0; y < roi.h; y++) {
    const source = (roi.y + y) * stride + roi.x * 3;
    const dest = y * roi.w * 3;
    if (!grayscale) frame.pixels.copy(output, dest, source, source + roi.w * 3);
    else {
      for (let x = 0; x < roi.w * 3; x += 3) {
        const at = source + x;
        const gray = grayPixel(frame.pixels[at + 2], frame.pixels[at + 1], frame.pixels[at]);
        output[dest + x] = gray;
        output[dest + x + 1] = gray;
        output[dest + x + 2] = gray;
      }
    }
  }
  return { width: roi.w, height: roi.h, pixels: output };
}

function grayTemplateBgr(template) {
  const pixels = Buffer.alloc(template.gray.length * 3);
  for (let i = 0; i < template.gray.length; i++) {
    const offset = i * 3;
    pixels[offset] = pixels[offset + 1] = pixels[offset + 2] = template.gray[i];
  }
  return { width: template.w, height: template.h, pixels };
}

function kindOf(id, value) {
  if (id === STARTER) return 'starter';
  if (KINDS.has(value)) return value;
  if (/^config_(?:munchlax|tid)(?:_|\.)/.test(id)) return 'tid';
  if (/^config_(?:starter_room|transition)(?:_|\.)/.test(id)) return 'transition';
  return 'normal';
}

function configFor(file, raw, id) {
  const key = keyFor(id);
  const [x, y, w, h] = Array.isArray(raw.view) ? raw.view : [];
  // Project_Xs matches after cropping in these configurations. Desktop ROIs
  // are in source pixels, so translate the stored crop-relative origin.
  const [cropX = 0, cropY = 0, cropW = 0, cropH = 0] = Array.isArray(raw.crop) ? raw.crop : [];
  const offset = cropW > 0 && cropH > 0 ? { x: cropX, y: cropY } : { x: 0, y: 0 };
  const roi = rectangle({ x: x + offset.x, y: y + offset.y, w, h });
  const kind = kindOf(key, raw.desktop_kind);
  const locked = kind === 'starter';
  const advanced = locked ? { ...STARTER_ADVANCED } : {
    timeDelay: numberIn(raw.white_delay ?? 0, '时间延迟', { min: 0, integer: false }),
    advanceDelay: numberIn(raw.advance_delay ?? 0, 'Advance Delay'),
    advanceDelay2: numberIn(raw.advance_delay_2 ?? 0, 'Advance Delay 2'),
    timelineNpc: numberIn(raw.timeline_npc ?? 0, '时间轴 NPC'),
    pokemonNpc: numberIn(raw.pokemon_npc ?? 0, '宝可梦 NPC'),
  };
  const usedBy = kind === 'starter' ? ['御三家全自动'] : kind === 'tid' ? ['TID 乱数']
    : kind === 'transition' ? ['定点乱数 · 过场'] : key === 'config_cave.json' ? ['定点乱数', '手动测种'] : [];
  return {
    file, raw, template: null,
    info: {
      id, kind, roi, threshold: threshold(raw.thresh ?? 0.9), hasTemplate: false,
      npc: locked ? 1 : numberIn(raw.npc ?? 0, 'NPC 数', { min: 0 }), advanced,
      onePkNpc: locked ? false : Boolean(raw.reident_1_pk_npc), usedBy,
      ...(locked ? { locked: STARTER_LOCKS, lockedReason: STARTER_REASON } : {}),
    },
  };
}

function pickExistingRoot(root) {
  if (!root) return undefined;
  const absolute = path.resolve(root);
  const projectXs = path.join(absolute, 'third_party', 'Project_Xs_CHN');
  if (fs.existsSync(path.join(projectXs, 'configs'))) return projectXs;
  if (path.basename(absolute).toLowerCase() === 'configs') return path.dirname(absolute);
  return absolute;
}

function createSeedConfig({ frames, emit = () => {}, userData, existingRoot, createClient,
  encodeBgrPng = (...args) => require('./frames.cjs').encodeBgrPng(...args), nativeImage, onDiagnostic = () => {} }) {
  if (!userData) throw new TypeError('userData is required');
  if (!nativeImage && process.versions.electron) nativeImage = require('electron').nativeImage;
  const legacy = pickExistingRoot(existingRoot);
  fs.mkdirSync(userData, { recursive: true });
  const storage = ensureSubdir(fs.realpathSync(userData), 'seed-config');
  const configsDir = ensureSubdir(storage, 'configs');
  const imagesDir = ensureSubdir(storage, 'images');
  const records = new Map(), drafts = new Map();
  let active = null, preview = null, latest = null;
  let generation = 0, draftEpoch = 0, running = false, rerun = false, closed = false;
  let client, lastMatch;

  const loadTemplate = (record, roots) => {
    const image = record.raw.image;
    if (typeof image !== 'string' || !image.trim()) return;
    const candidates = path.isAbsolute(image) ? [image] : [
      ...roots.map(root => path.resolve(root, image)), path.resolve(path.dirname(record.file), image),
    ];
    for (const candidate of candidates) {
      try {
        if (!roots.some(root => inside(root, candidate))) continue;
        const real = fs.realpathSync(candidate);
        if (!roots.some(root => inside(fs.realpathSync(root), real)) || !fs.statSync(real).isFile() || fs.statSync(real).size > MAX_IMAGE_BYTES) continue;
        record.template = templateFrom(fs.readFileSync(real), real, nativeImage);
        return;
      } catch (error) { if (error.code !== 'ENOENT') onDiagnostic(record.info.id, error); }
    }
  };

  const load = (dir, roots, fromUserData = false) => {
    for (const { name } of readDir(dir)) {
      try {
        const key = keyFor(name);
        const file = path.join(dir, name);
        const raw = readJson(file);
        if (fromUserData && key === STARTER) {
          const official = records.get(key);
          if (!official) continue;
          const [x, y, w, h] = raw.view ?? [];
          records.set(key, { ...official, info: {
            ...official.info, roi: rectangle({ x, y, w, h }), threshold: threshold(raw.thresh),
          } });
          continue;
        }
        const record = configFor(file, raw, name);
        loadTemplate(record, roots);
        records.set(key, record);
      } catch (error) { onDiagnostic(name, error); }
    }
  };
  if (legacy) load(path.join(legacy, 'configs'), [legacy]);
  load(configsDir, [storage], true);

  const recordFor = id => {
    const record = records.get(keyFor(id));
    if (!record) throw failure('CONFIG_MISSING', `找不到 Seed 配置 ${id}。`);
    return record;
  };
  const visible = ({ info, template }) => structuredClone({ ...info, hasTemplate: Boolean(template),
    ...(template ? { templateUrl: template.url, templateSize: { w: template.w, h: template.h } } : {}),
  });
  const defaultRecord = () => records.get('config_cave.json') ?? [...records.values()].find(item => item.info.kind === 'normal')
    ?? records.values().next().value;

  function get(configId, { useDraft = false } = {}) {
    const record = configId == null ? defaultRecord() : recordFor(configId);
    if (!record) return undefined;
    const draft = useDraft && preview?.key === keyFor(record.info.id) ? preview : null;
    if (useDraft && !draft) throw failure('CONFIG_DRAFT', '当前 Seed 配置的预览草稿已失效，请重新打开编辑器。');
    const template = draft?.templateDraftId ? draftFor(draft.templateDraftId, record.info.id).template : record.template;
    const info = draft ? { ...record.info, roi: draft.roi, threshold: draft.threshold } : record.info;
    return { ...visible({ info, template }), ...(template?.templatePath ? { templatePath: template.templatePath } : {}) };
  }

  function setActive(id) {
    const next = id == null ? null : keyFor(recordFor(id).info.id);
    if (active !== next) { active = next; invalidate(); }
  }

  function draftFor(id, configId) {
    const draft = drafts.get(id);
    if (!draft || draft.configId !== keyFor(configId)) throw failure('TEMPLATE_DRAFT', '模板草稿已失效，请重新截取眼睛模板。');
    return draft;
  }

  async function captureTemplate({ configId, rect, frameId, sourceId }) {
    const base = recordFor(configId);
    if (base.info.kind === 'starter') throw failure('CONFIG_LOCKED', STARTER_REASON);
    if (!Number.isSafeInteger(frameId) || frameId < 0 || typeof sourceId !== 'string' || !sourceId) {
      throw failure('FRAME_EXPIRED', '原始画面已失效，请换用最新帧。');
    }
    const frame = frames?.get({ frameId, sourceId });
    if (!frame || frame.frameId !== frameId || frame.sourceId !== sourceId) throw failure('FRAME_EXPIRED', '原始画面已失效，请换用最新帧。');
    const region = normalizeRoi(rect, frame.sourceWidth, frame.sourceHeight);
    if (region.w < 2 || region.h < 2 || region.w > MAX_TEMPLATE || region.h > MAX_TEMPLATE) {
      throw failure('CONFIG_TEMPLATE', '眼睛模板的宽和高应为 2–512 像素。');
    }
    const epoch = draftEpoch;
    const crop = cropBgr(frame, region);
    const draftId = randomUUID();
    const png = await encodeBgrPng(crop);
    if (closed) throw failure('CONFIG_CLOSED', 'Seed 配置服务已关闭。');
    if (epoch !== draftEpoch) throw failure('TEMPLATE_DRAFT', '模板草稿已取消，请重新截取眼睛模板。');
    frames.get({ frameId, sourceId });
    const template = templateFrom(png, undefined, nativeImage);
    if (!template.detailed) throw failure('CONFIG_TEMPLATE', '眼睛模板缺少图像细节，请框选睁开的眼睛。');
    while (drafts.size >= 16) drafts.delete(drafts.keys().next().value);
    drafts.set(draftId, { configId: keyFor(base.info.id), template });
    return { draftId, frameId, sourceId, rect: region, url: template.url };
  }

  function installTemplate(template) {
    if (!template) return null;
    const hash = createHash('sha256').update(template.bytes).digest('hex');
    const destination = path.join(imagesDir, `${hash}.png`);
    try { writeAtomic(destination, template.bytes, true); }
    catch (error) {
      if (error.code !== 'EEXIST') throw error;
      const info = fs.lstatSync(destination);
      if (!info.isFile() || info.size !== template.bytes.length || !fs.readFileSync(destination).equals(template.bytes)) {
        throw failure('CONFIG_TEMPLATE', '已有同名模板文件与预期内容不一致。');
      }
    }
    return { ...template, templatePath: destination };
  }

  function save({ config, mode, templateDraftId, copyTemplateFrom }) {
    const key = keyFor(config?.id);
    const previous = records.get(key);
    if (mode === 'create' && (previous || key === STARTER)) throw failure('CONFIG_EXISTS', `已存在同名配置 ${config.id}。`);
    if (mode === 'update' && !previous) throw failure('CONFIG_MISSING', `找不到 Seed 配置 ${config.id}。`);
    if (mode !== 'create' && mode !== 'update') throw failure('CONFIG_MODE', '保存模式无效。');
    const id = previous?.info.id ?? config.id.trim();
    const file = path.join(configsDir, id);
    const roi = rectangle(config.roi);
    const score = threshold(config.threshold);
    if (key === STARTER) {
      // The calibration file contains only these two supported overrides.
      writeAtomic(file, `${JSON.stringify({ view: [roi.x, roi.y, roi.w, roi.h], thresh: score }, null, 2)}\n`);
      const updated = { ...previous, info: { ...previous.info, roi, threshold: score } };
      records.set(key, updated);
      invalidate();
      return visible(updated);
    }
    if (!KINDS.has(config.kind)) throw failure('CONFIG_KIND', 'Seed 配置类型无效。');
    let source = mode === 'create' && copyTemplateFrom ? recordFor(copyTemplateFrom) : previous;
    if (templateDraftId && !source) {
      const draft = drafts.get(templateDraftId);
      if (draft) source = recordFor(draft.configId);
    }
    if (source?.info.kind === 'starter') throw failure('CONFIG_LOCKED', STARTER_REASON);
    const training = templateDraftId ? draftFor(templateDraftId, source?.info.id ?? id).template : source?.template;
    const legacyCrop = Array.isArray(source?.raw.crop) ? source.raw.crop : [];
    const [cropX, cropY, cropW, cropH] = legacyCrop;
    const keepCrop = cropW > 0 && cropH > 0 && roi.x >= cropX && roi.y >= cropY &&
      roi.x + roi.w <= cropX + cropW && roi.y + roi.h <= cropY + cropH;
    const advanced = config.advanced ?? {};
    const raw = {
      ...source?.raw,
      view: keepCrop ? [roi.x - cropX, roi.y - cropY, roi.w, roi.h] : [roi.x, roi.y, roi.w, roi.h],
      crop: keepCrop ? source.raw.crop : [0, 0, 0, 0],
      thresh: score,
      white_delay: numberIn(advanced.timeDelay, '时间延迟', { min: 0, integer: false }),
      advance_delay: numberIn(advanced.advanceDelay, 'Advance Delay'),
      advance_delay_2: numberIn(advanced.advanceDelay2, 'Advance Delay 2'),
      timeline_npc: numberIn(advanced.timelineNpc, '时间轴 NPC'),
      pokemon_npc: numberIn(advanced.pokemonNpc, '宝可梦 NPC'),
      npc: numberIn(config.npc, 'NPC 数', { min: 0 }),
      reident_1_pk_npc: config.onePkNpc === true,
      desktop_kind: config.kind,
    };
    const record = configFor(file, raw, id);
    record.template = installTemplate(training);
    raw.image = record.template ? `../images/${path.basename(record.template.templatePath)}` : '';
    try { writeAtomic(file, `${JSON.stringify(raw, null, 2)}\n`, mode === 'create'); }
    catch (error) { if (error.code === 'EEXIST') throw failure('CONFIG_EXISTS', `已存在同名配置 ${id}。`); throw error; }
    records.set(key, record);
    if (templateDraftId) {
      drafts.delete(templateDraftId);
      if (preview?.templateDraftId === templateDraftId) preview = null;
    }
    invalidate();
    return visible(record);
  }

  function overlayFields() {
    const record = (preview ? records.get(preview.key) : active ? records.get(active) : null) ?? defaultRecord();
    if (!record) return { overlay: { matchReason: '没有可用的 Seed 配置。' } };
    const { info } = record;
    return {
      overlay: { matchConfigId: info.id, matchRoi: preview?.roi ?? info.roi, threshold: preview?.threshold ?? info.threshold, matchPreview: Boolean(preview) },
      template: preview?.templateDraftId ? drafts.get(preview.templateDraftId)?.template : record.template,
    };
  }

  function publish(overlay) {
    const serialized = JSON.stringify(overlay);
    if (serialized === lastMatch) return;
    lastMatch = serialized;
    emit({ type: 'overlay', overlay });
  }

  async function calculate(frame) {
    const { overlay, template } = overlayFields();
    if (!overlay.matchConfigId) return overlay;
    if (!frame) return { ...overlay, matchReason: '等待视频画面。' };
    if (!template) return { ...overlay, matchReason: '眼睛模板未就绪，请先截取或保存模板。' };
    if (!template.detailed) return { ...overlay, matchReason: '眼睛模板缺少图像细节，请重新截取。' };
    const roi = normalizeRoi(overlay.matchRoi, frame.sourceWidth, frame.sourceHeight);
    if (roi.w < template.w || roi.h < template.h) return { ...overlay, matchReason: 'ROI 比眼睛模板小，请扩大眼睛范围。' };
    // Native EasyCon image.preview returns (1 + TM_CCOEFF_NORMED) * 50 for
    // method 5. Pass grayscale for both inputs to match the Blink role's metric.
    const cropped = cropBgr(frame, roi, true);
    template.grayPng ??= encodeBgrPng(grayTemplateBgr(template));
    const [eye, image] = await Promise.all([template.grayPng, encodeBgrPng(cropped)]);
    if (closed || latest?.sourceId !== frame.sourceId) return null;
    if (!createClient) return { ...overlay, matchReason: '图像匹配运行时未就绪。' };
    client ??= createClient('image');
    const range = { x: 0, y: 0, width: roi.w, height: roi.h };
    const result = await client.call('image.preview', {
      imageBase64: image.toString('base64'),
      label: { imageBase64: eye.toString('base64'), searchMethod: 5, threshold: (overlay.threshold + 1) * 50, range, target: range },
    });
    if (!Number.isFinite(result?.score)) return { ...overlay, matchReason: '图像匹配未返回有效分数。' };
    return {
      ...overlay,
      matchScore: Math.max(0, Math.min(1, result.score / 50 - 1)),
      matchAt: { x: roi.x + result.x, y: roi.y + result.y, w: result.width, h: result.height },
    };
  }

  function schedule() {
    if (closed) return;
    if (running) { rerun = true; return; }
    running = true;
    rerun = false;
    const frame = latest;
    const version = generation;
    void calculate(frame).then(overlay => {
      if (!closed && version === generation && overlay) publish(overlay);
    }, error => {
      if (!closed && version === generation) publish({ ...overlayFields().overlay, matchReason: error.message || '图像匹配失败。' });
    }).finally(() => {
      running = false;
      if (rerun) schedule();
    });
  }

  function invalidate() {
    generation++;
    schedule();
  }

  function onFrame(frame) {
    if (closed) return;
    const sourceChanged = frame?.sourceId !== latest?.sourceId;
    latest = frame ?? null;
    if (sourceChanged) {
      generation++;
      // Clear old scores immediately on disconnect/switch while a previous job
      // is draining. Late results from that job are discarded by generation.
      publish({ ...overlayFields().overlay, matchReason: frame ? '等待当前画面匹配。' : '等待视频画面。' });
    }
    schedule();
  }

  async function request(command, payload = {}) {
    if (closed) throw failure('CONFIG_CLOSED', 'Seed 配置服务已关闭。');
    switch (command) {
      case 'config.listSeed': return [...records.values()].map(visible);
      case 'config.saveSeed': return save(payload);
      case 'config.captureTemplate': return captureTemplate(payload);
      case 'config.previewRoi': {
        if (payload.clear === true) {
          preview = null;
          draftEpoch++;
          drafts.clear();
        }
        else {
          const record = recordFor(payload.configId);
          const roi = rectangle(payload.roi);
          const score = threshold(payload.threshold);
          const templateDraftId = record.info.kind === 'starter' ? undefined : payload.templateDraftId;
          if (templateDraftId) draftFor(templateDraftId, record.info.id);
          preview = { key: keyFor(record.info.id), roi, threshold: score, templateDraftId };
        }
        invalidate();
        return;
      }
      default: throw failure('CONFIG_COMMAND', `未知 Seed 配置命令 ${command}。`);
    }
  }

  async function close() {
    if (closed) return;
    closed = true;
    latest = null;
    drafts.clear();
    await client?.close();
  }

  return { request, get, onFrame, setActive, close };
}

module.exports = { createSeedConfig };
