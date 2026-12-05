const { deflate, crc32 } = require('node:zlib');
const { promisify } = require('node:util');
const compress = promisify(deflate);
const MAX_FRAME_BYTES = 3840 * 2160 * 3;
const PNG_SIGNATURE = Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]);

function pngChunk(type, data) {
  const chunk = Buffer.allocUnsafe(data.length + 12);
  chunk.writeUInt32BE(data.length);
  chunk.write(type, 4, 'ascii');
  data.copy(chunk, 8);
  chunk.writeUInt32BE(crc32(chunk.subarray(4, -4)), chunk.length - 4);
  return chunk;
}

async function encodeBgrPng({ width, height, stride = width * 3, pixels }, { maxEdge = Infinity } = {}) {
  if (!Number.isInteger(width) || width < 1 || width > 3840 || !Number.isInteger(height) || height < 1 || height > 2160 ||
      !Number.isInteger(stride) || stride < width * 3 || !Buffer.isBuffer(pixels) || pixels.length < stride * (height - 1) + width * 3 ||
      !(maxEdge >= 1)) throw new Error('BGR24 图像尺寸或数据无效。');
  const scale = Math.min(1, maxEdge / Math.max(width, height));
  const outWidth = Math.max(1, Math.floor(width * scale));
  const outHeight = Math.max(1, Math.floor(height * scale));
  const rowBytes = outWidth * 3 + 1;
  const scanlines = Buffer.allocUnsafe(rowBytes * outHeight);
  for (let y = 0; y < outHeight; y++) {
    const sourceRow = Math.floor(y * height / outHeight) * stride;
    const destination = y * rowBytes;
    scanlines[destination] = 1; // PNG Sub filter
    let red = 0, green = 0, blue = 0;
    for (let x = 0; x < outWidth; x++) {
      const input = sourceRow + 3 * Math.floor(x * width / outWidth);
      const output = destination + 1 + 3 * x;
      scanlines[output] = pixels[input + 2] - red;
      scanlines[output + 1] = pixels[input + 1] - green;
      scanlines[output + 2] = pixels[input] - blue;
      red = pixels[input + 2]; green = pixels[input + 1]; blue = pixels[input];
    }
  }
  const header = Buffer.alloc(13);
  header.writeUInt32BE(outWidth);
  header.writeUInt32BE(outHeight, 4);
  header[8] = 8; // 8 bits per channel
  header[9] = 2; // RGB
  return Buffer.concat([PNG_SIGNATURE, pngChunk('IHDR', header),
    pngChunk('IDAT', await compress(scanlines, { level: 1 })), pngChunk('IEND', Buffer.alloc(0))]);
}

const expired = () => Object.assign(new Error('画面已过期或视频源已切换，请换最新帧。'), { code: 'FRAME_EXPIRED' });

function createFrameStore({ maxAgeMs = 30_000, maxBytes = 128 * 1024 * 1024, now = Date.now } = {}) {
  const history = new Map();
  let sourceId, totalBytes = 0, frameId = 0, latestId, pinnedId, held;

  const remove = (id, frame) => {
    history.delete(id);
    totalBytes -= frame.pixels.length;
    if (pinnedId === id) pinnedId = undefined;
    if (latestId === id) latestId = undefined;
  };
  const expire = () => {
    for (const [id, frame] of history) if (now() - frame.ts >= maxAgeMs) remove(id, frame);
  };
  const find = ({ frameId: id, sourceId: requestedSource } = {}) => {
    expire();
    let frame = history.get(id ?? latestId);
    if (!frame && held && (id === undefined || held.frameId === id)) frame = held;
    if (!frame || (requestedSource !== undefined && requestedSource !== frame.sourceId)) throw expired();
    return frame;
  };
  const copy = frame => Object.freeze({ ...frame, pixels: Buffer.from(frame.pixels) });
  return {
    setSource(id) {
      if (id === sourceId) return;
      sourceId = id;
      history.clear();
      totalBytes = 0;
      latestId = pinnedId = held = undefined;
    },
    add(raw) {
      if (!sourceId || sourceId !== raw.sourceId) throw expired();
      if (!Buffer.isBuffer(raw.pixels) || raw.pixels.length > maxBytes) throw new Error('视频帧超过桌面缓存容量。');
      expire();
      while (totalBytes + raw.pixels.length > maxBytes) {
        const oldest = [...history].find(([id]) => id !== pinnedId) ?? history.entries().next().value;
        remove(...oldest);
      }
      const frame = { ...raw, frameId: ++frameId, ts: now(), pixels: Buffer.from(raw.pixels) };
      history.set(frame.frameId, frame);
      latestId = frame.frameId;
      totalBytes += frame.pixels.length;
      return { frameId: frame.frameId, ts: frame.ts };
    },
    get(ref) { return copy(find(ref)); },
    latest() {
      expire();
      const frame = history.get(latestId);
      return frame ? copy(frame) : null;
    },
    pin(ref) { pinnedId = find(ref).frameId; },
    hold(ref) { held = copy(find(ref)); },
    releaseHold() { held = undefined; },
  };
}

function invalidFrame(message = '视频帧格式无效。') {
  return Object.assign(new Error(message), { code: 'FRAME_FORMAT' });
}

async function readRuntimeFrame(video, { fetchFrame = fetch, signal, after = '0' } = {}) {
  const url = new URL('/frame', video.baseUrl);
  url.search = new URLSearchParams({ session: video.session, after }).toString();
  const response = await fetchFrame(url, {
    headers: { Authorization: `Bearer ${video.token}` }, signal, redirect: 'error',
  });
  if (response.status !== 200) {
    await response.body?.cancel();
    if (response.status === 204 || response.status === 503) return null;
    if (response.status === 409) throw Object.assign(new Error('视频源会话已更换。'), { code: 'SESSION_CHANGED' });
    throw new Error(`视频帧读取失败（HTTP ${response.status}）。`);
  }
  const sourceId = response.headers.get('x-frame-session');
  const sequence = response.headers.get('x-frame-sequence');
  const sourceTimestampNs = response.headers.get('x-frame-timestamp-ns');
  const width = Number(response.headers.get('x-frame-width'));
  const height = Number(response.headers.get('x-frame-height'));
  const stride = Number(response.headers.get('x-frame-stride'));
  const format = response.headers.get('x-frame-format');
  const expected = stride * height;
  if (sourceId !== video.session || !/^[1-9]\d{0,18}$/.test(sequence ?? '') || BigInt(sequence) <= BigInt(after) ||
      width !== video.width || height !== video.height || stride !== width * 3 || format !== 'BGR24' ||
      expected < 1 || expected > MAX_FRAME_BYTES || Number(response.headers.get('content-length')) !== expected || !response.body) {
    await response.body?.cancel();
    throw invalidFrame();
  }
  const pixels = Buffer.allocUnsafe(expected);
  const reader = response.body.getReader();
  let offset = 0;
  try {
    for (;;) {
      const { done, value } = await reader.read();
      if (done) break;
      if (offset + value.length > expected) {
        await reader.cancel();
        throw invalidFrame();
      }
      pixels.set(value, offset);
      offset += value.length;
    }
  } finally {
    reader.releaseLock();
  }
  if (offset !== expected) throw invalidFrame();
  return { sourceId, sequence, sourceTimestampNs, sourceWidth: width, sourceHeight: height, width, height, stride, format, pixels };
}

module.exports = { createFrameStore, encodeBgrPng, readRuntimeFrame };
