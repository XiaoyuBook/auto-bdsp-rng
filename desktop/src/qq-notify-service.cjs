const { createHash, randomInt } = require('node:crypto');
const path = require('node:path');
const { encodeBgrPng } = require('../frames.cjs');

const DEFAULTS = Object.freeze({
  appId: '', secret: '', rememberSecret: false, userOpenid: '', groupOpenid: '',
  userEnabled: true, groupEnabled: false, enabled: false,
  onCompleted: true, onFailed: true, onStopped: false, attachImage: true,
});
const LABELS = { user: '私聊', group: '群聊' };
const TEST_MESSAGE = 'QQ 通知测试：请确认同时收到本条文字和测试图片，以验证通知是否正常。';
const LOGO = path.join(__dirname, '../../docs/assets/app-icon.png');

function normalize(payload, previous = DEFAULTS) {
  if (!payload || typeof payload !== 'object' || Array.isArray(payload)) throw new Error('QQ 通知设置无效。');
  const next = { ...previous };
  for (const [key, defaultValue] of Object.entries(DEFAULTS)) {
    if (!Object.hasOwn(payload, key)) continue;
    const value = payload[key];
    if (typeof value !== typeof defaultValue || (typeof value === 'string' && value.length > 512)) {
      throw new Error(`QQ 通知设置无效（${key}）。`);
    }
    next[key] = typeof value === 'string' ? value.trim() : value;
  }
  return next;
}

function credentials(settings) {
  if (!settings.appId || !settings.secret) throw new Error('请填写 AppID 和 AppSecret。');
}

function targets(settings) {
  const result = [];
  for (const kind of Object.keys(LABELS)) {
    if (!settings[`${kind}Enabled`]) continue;
    const openid = settings[`${kind}Openid`];
    if (!openid) throw new Error('请先绑定勾选的接收方。');
    result.push({ kind, openid });
  }
  if (!result.length) throw new Error('请至少勾选一个 QQ 接收方。');
  return result;
}

function digest(algorithm, bytes) {
  return createHash(algorithm).update(bytes).digest('hex');
}

const TID_TERMINALS = Object.freeze({
  named: ['onCompleted', '取名完成', '已完成'],
  noCandidate: ['onCompleted', '搜索结束', '无候选'],
  captureExhausted: ['onFailed', '测种失败', '失败'],
  missedTrigger: ['onFailed', '错过取名触发帧', '失败'],
  userStopped: ['onStopped', '手动停止', '已停止'],
  deviceLost: ['onFailed', '设备连接已中断', '失败'],
  scriptError: ['onFailed', '任务异常', '失败'],
});

function neutralWarning(receipt) {
  if (receipt?.status !== 'unconfirmed' && receipt?.status !== 'failed') return '';
  return [receipt.status === 'failed' ? '控制器中性释放失败。' : '控制器中性状态未确认。', receipt.reason, receipt.guidance]
    .filter(Boolean).join(' ');
}

function tidTerminal(report, kind) {
  if (kind !== 'tid' && report.kind !== 'tid' && !report.runId?.startsWith('TID-')) return null;
  const outcome = report.tidOutcome ?? report.outcome;
  let state = Object.hasOwn(TID_TERMINALS, outcome) ? TID_TERMINALS[outcome] : null;
  if (!state && Object.hasOwn(TID_TERMINALS, report.code)) state = TID_TERMINALS[report.code];
  if (!state && report.code === 'user') state = TID_TERMINALS.userStopped;
  if (!state && report.code === 'completed') {
    if (report.title?.includes('取名')) state = TID_TERMINALS.named;
    else if (report.title?.includes('测种')) state = TID_TERMINALS.captureExhausted;
    else state = TID_TERMINALS.noCandidate;
  }
  return state;
}

function getTerminalEvent(event, kind, now, target) {
  if (event.type === 'naming.result' && event.result?.status === 'done' && kind !== 'tid') {
    return { id: event.result.runId, key: 'onCompleted', title: '取名完成', task: '自动 TID 乱数',
      outcome: '已完成', target: `TID ${String(event.result.targetTid).padStart(6, '0')}`, detail: event.result.detail, now };
  }
  if (event.type !== 'run.stopped' || !event.report?.code) return null;
  const { runId, code, title, detail, evidence, controllerNeutral } = event.report;
  const tid = kind === 'tid' || event.report.kind === 'tid' || runId?.startsWith('TID-');
  const task = tid ? '自动 TID 乱数' : kind === 'starter' ? '御三家乱数' : '自动定点乱数';
  const state = tidTerminal(event.report, kind) ?? (code === 'user' ? ['onStopped', '手动停止', '已停止']
    : ['shinyFound', 'starterShiny', 'reverseGuard', 'completed'].includes(code) ? ['onCompleted', '任务完成', '已完成']
      : ['onFailed', '任务异常', '失败']);
  const targetTid = evidence?.find(item => item.label === '目标 Display TID')?.value;
  return { id: runId, key: state[0], title: state[1], outcome: state[2], task,
    target: targetTid ? `TID ${targetTid}` : target,
    detail: [[title, detail].filter(Boolean).join('：'), neutralWarning(controllerNeutral)].filter(Boolean).join(' '), now };
}

function taskText({ task, title, target, outcome, detail, now }) {
  return [`${task} · ${title}`, target && `目标：${target}`, `结果：${outcome}`,
    detail && `详情：${String(detail).slice(0, 800)}`,
    `结束时间：${new Intl.DateTimeFormat('sv-SE', { dateStyle: 'short', timeStyle: 'medium' }).format(now)}`].filter(Boolean).join('\n');
}

function createQqNotify({ read, save, safeStorage, nativeImage, frames, log, getImage,
  fetchQq = globalThis.fetch, WebSocketClass = globalThis.WebSocket,
  apiBase = 'https://api.sgroup.qq.com', tokenUrl = 'https://bots.qq.com/app/getAppAccessToken',
  requestTimeoutMs = 20_000, bindTimeoutMs = 60_000, now = Date.now }) {
  const stop = new AbortController();
  const testEndpoints = new URL(apiBase).protocol === 'http:';
  const tokens = new Map();
  const runs = new Map();
  const seen = new Set();
  let queued = 0;
  let queue = Promise.resolve();
  let lastError = '';
  let settings = { ...DEFAULTS };
  let binding = { ok: true, status: 'idle' };
  let active;

  try {
    const persisted = read();
    settings = normalize(persisted || {});
    // Only secrets encrypted with the OS credential store are loaded from disk.
    settings.secret = '';
    if (settings.rememberSecret && persisted.protectedSecret) {
      settings.secret = safeStorage.decryptString(Buffer.from(persisted.protectedSecret, 'base64'));
    }
  } catch {
    lastError = '无法读取 QQ 通知设置或解密 AppSecret，请重新填写。';
  }
  try { credentials(settings); targets(settings); }
  catch { settings.enabled = false; }

  function publicSettings() {
    const { secret, ...rest } = settings;
    return { ...rest, hasSecret: Boolean(secret), userBound: Boolean(rest.userOpenid),
      groupBound: Boolean(rest.groupOpenid), lastError };
  }

  function store(next) {
    const { secret, ...persisted } = next;
    if (next.rememberSecret && secret) {
      try {
        if (!safeStorage?.isEncryptionAvailable()) throw new Error();
        persisted.protectedSecret = safeStorage.encryptString(secret).toString('base64');
      } catch {
        throw new Error('无法保护 AppSecret。可取消「记住密钥」，仅在本次打开期间使用。');
      }
    }
    save(persisted);
    if (next.appId !== settings.appId || next.secret !== settings.secret) tokens.clear();
    settings = next;
    lastError = '';
    return publicSettings();
  }

  function saveSettings(payload) {
    const next = normalize(payload, settings);
    if (next.appId !== settings.appId) {
      if (!Object.hasOwn(payload, 'secret')) next.secret = '';
      for (const kind of Object.keys(LABELS)) {
        const key = `${kind}Openid`;
        if (!Object.hasOwn(payload, key)) next[key] = '';
      }
    }
    if (next.enabled) { credentials(next); targets(next); }
    const result = store(next);
    if (active && (next.appId !== active.config.appId || next.secret !== active.config.secret)) cancelBinding();
    return result;
  }

  async function api(url, { method = 'POST', body, token, secret, signal, raw = false } = {}) {
    const headers = {};
    if (body !== undefined) headers['Content-Type'] = raw ? 'application/octet-stream' : 'application/json';
    if (token) headers.Authorization = `QQBot ${token}`;
    const deadline = AbortSignal.timeout(requestTimeoutMs);
    let response, text;
    try {
      response = await fetchQq(url, { method, headers, body: raw || body === undefined ? body : JSON.stringify(body),
        redirect: 'error', signal: AbortSignal.any([deadline, stop.signal, ...(signal ? [signal] : [])]) });
      if (raw && response.ok) { await response.body?.cancel(); return {}; }
      text = await response.text();
    } catch {
      throw new Error(deadline.aborted ? '连接 QQ 接口超时。' : '无法连接 QQ 接口，请检查网络。');
    }
    const redact = value => [secret, token].filter(Boolean).reduce((text, value) => text.replaceAll(value, '[已隐藏]'), value).slice(0, 500);
    if (!response.ok) throw Object.assign(new Error(`QQ 接口 HTTP ${response.status}${text ? `：${redact(text)}` : '。'}`), { status: response.status });
    let result;
    try { result = text ? JSON.parse(text) : {}; }
    catch { throw new Error('QQ 接口返回了无效的 JSON。'); }
    if (!result || typeof result !== 'object' || Array.isArray(result)) throw new Error('QQ 接口返回了无效的数据。');
    if (result.code != null && result.code !== 0 && result.code !== '0') throw new Error(`QQ API 错误：${redact(text)}`);
    return result;
  }

  async function accessToken(config, { force = false, signal } = {}) {
    credentials(config);
    const key = JSON.stringify([config.appId, config.secret]);
    const saved = tokens.get(key);
    if (!force && saved?.expiresAt > now()) return saved.token;
    const response = await api(tokenUrl, { body: { appId: config.appId, clientSecret: config.secret }, secret: config.secret, signal });
    const token = response.access_token;
    if (typeof token !== 'string' || !token || /[\r\n]/.test(token)) throw new Error('QQ 接口未返回有效的 access_token。');
    const lifetime = Number(response.expires_in) || 0;
    if (tokens.size >= 4) tokens.delete(tokens.keys().next().value);
    tokens.set(key, { token, expiresAt: now() + Math.max(0, lifetime - Math.min(60, lifetime / 2)) * 1000 });
    return token;
  }

  function checkedUrl(raw, productionProtocol, testProtocol) {
    let url;
    try { url = new URL(raw); } catch { throw new Error('QQ 接口返回了无效的地址。'); }
    if (url.username || url.password || (url.protocol !== productionProtocol && !(testEndpoints && url.protocol === testProtocol))) {
      throw new Error('QQ 接口返回了无效的地址。');
    }
    return url;
  }

  async function upload(base, token, secret, image) {
    const post = (endpoint, body) => api(`${base}/${endpoint}`, { token, secret, body });
    const prepared = await post('upload_prepare', { file_type: 1, file_size: String(image.length), file_name: 'notification.jpg',
      md5: digest('md5', image), sha1: digest('sha1', image), md5_10m: digest('md5', image.subarray(0, 10_002_432)) });
    const blockSize = Number(prepared.block_size);
    const parts = Array.isArray(prepared.parts) ? [...prepared.parts].sort((a, b) => a.index - b.index) : [];
    if (!prepared.upload_id || !Number.isSafeInteger(blockSize) || blockSize < 1 || parts.length !== Math.ceil(image.length / blockSize)
      || parts.some((part, i) => Number(part.index) !== i + 1)) {
      throw new Error('QQ 图片上传接口返回了无效的分片信息。');
    }
    for (const [i, part] of parts.entries()) {
      const chunk = image.subarray(i * blockSize, (i + 1) * blockSize);
      await api(checkedUrl(part.presigned_url, 'https:', 'http:'), { method: 'PUT', body: chunk, raw: true, secret });
      await post('upload_part_finish', { upload_id: prepared.upload_id, part_index: i + 1,
        block_size: String(chunk.length), md5: digest('md5', chunk) });
    }
    const result = await post('files', { file_type: 1, upload_id: prepared.upload_id });
    if (typeof result.file_info !== 'string' || !result.file_info) throw new Error('QQ 图片合并接口未返回 file_info。');
    return result.file_info;
  }

  async function imageBytes(frame) {
    const native = getImage ? undefined : frame
      ? nativeImage?.createFromBuffer(await encodeBgrPng(frame, { maxEdge: 1600 }))
      : nativeImage?.createFromPath(LOGO);
    const image = getImage ? await getImage(frame) : native && !native.isEmpty() && native.toJPEG(88);
    if (!Buffer.isBuffer(image) || !image.length) throw new Error('QQ 通知图片不可用，请检查软件 Logo 或采集画面。');
    return image;
  }

  async function deliver(config, text, image) {
    const deliveries = [];
    for (const { kind, openid } of targets(config)) {
      const base = `${apiBase}/v2/${kind === 'user' ? 'users' : 'groups'}/${encodeURIComponent(openid)}`;
      let textSent = false;
      try {
        const token = await accessToken(config);
        const post = body => api(`${base}/messages`, { token, secret: config.secret, body });
        await post({ msg_type: 0, content: text });
        textSent = true;
        if (image) await post({ msg_type: 7, media: { file_info: await upload(base, token, config.secret, image) } });
        deliveries.push({ kind, ok: true, message: image ? '文字、图片已提交' : '文字已提交' });
      } catch (error) {
        if (error.status === 401) tokens.delete(JSON.stringify([config.appId, config.secret]));
        deliveries.push({ kind, ok: false, error: `${textSent ? '文字已提交，图片发送失败：' : ''}${error.message}` });
      }
    }
    const fails = deliveries.filter(item => !item.ok);
    return fails.length ? { ok: false, error: fails.map(item => `${LABELS[item.kind]}：${item.error}`).join('；'), deliveries }
      : { ok: true, message: `${deliveries.map(item => LABELS[item.kind]).join('、')}发送成功。`, deliveries };
  }

  async function record(operation, action, runId) {
    let result;
    try { result = await action(); }
    catch (error) { result = { ok: false, error: error.message }; }
    if (!stop.signal.aborted) {
      lastError = result.ok ? '' : result.error;
      log?.({ source: 'QQ 通知', level: result.ok ? 'info' : 'error', message: `${operation}：${result.message ?? result.error}`, runId });
    }
    return result;
  }

  function onEvent(event) {
    if (stop.signal.aborted) return;
    if (event.type === 'run.started') {
      runs.set(event.runId, { kind: event.kind });
      return;
    }
    if (event.type === 'round.started') {
      const { runId, frozen } = event.summary ?? {};
      const run = runs.get(runId);
      if (run && frozen?.species) run.target = `图鉴编号 ${frozen.species}`;
      return;
    }
    const runId = event.report?.runId ?? event.result?.runId;
    const run = runs.get(runId);
    if (event.type === 'run.stopped') runs.delete(runId);
    if (!settings.enabled) return;
    const terminal = getTerminalEvent(event, run?.kind, now(), run?.target);
    if (!terminal || !settings[terminal.key] || (terminal.id && seen.has(terminal.id))) return;
    if (terminal.id) {
      seen.add(terminal.id);
      if (seen.size > 100) seen.delete(seen.values().next().value);
    }
    if (queued >= 20) return record(terminal.title, () => { throw new Error('待发送 QQ 通知过多。'); }, terminal.id);
    const config = settings;
    const frame = config.attachImage ? frames?.latest() : undefined;
    queued++;
    const pending = queue.then(() => {
      if (stop.signal.aborted) return;
      return record(terminal.title, async () => deliver(config, taskText(terminal), config.attachImage ? await imageBytes(frame) : undefined), terminal.id);
    }).finally(() => { queued--; });
    queue = pending.catch(() => {});
    return pending;
  }

  function finishBinding(attempt, status, error) {
    if (attempt !== active) return;
    active = undefined;
    attempt.abort.abort();
    clearTimeout(attempt.deadline);
    clearInterval(attempt.heartbeat);
    attempt.socket?.close();
    binding = { ok: !error, kind: attempt.kind, status, ...(error ? { error } : {}) };
    lastError = error || '';
  }

  function renewCode(attempt) {
    const previous = Number(binding.code) || 100000;
    const code = String(100000 + (previous - 100000 + randomInt(1, 900000)) % 900000);
    binding = { ok: true, status: 'waiting', kind: attempt.kind, code, expiresAt: now() + bindTimeoutMs };
    clearTimeout(attempt.deadline);
    attempt.deadline = setTimeout(() => renewCode(attempt), bindTimeoutMs);
  }

  async function connect(attempt) {
    const { kind, config, abort } = attempt;
    const token = await accessToken(config, { signal: abort.signal });
    const gateway = await api(`${apiBase}/gateway`, { method: 'GET', token, secret: config.secret, signal: abort.signal });
    if (active !== attempt) return;
    const url = checkedUrl(gateway.url, 'wss:', 'ws:');
    if (!testEndpoints && url.hostname !== 'qq.com' && !url.hostname.endsWith('.qq.com')) throw new Error('QQ 网关地址不属于 QQ。');
    const socket = attempt.socket = new WebSocketClass(url);
    let sequence = null;
    let awaitingAck = false;
    const fail = error => finishBinding(attempt, 'failed', error);
    const send = (op, d) => socket.send(JSON.stringify({ op, d }));
    const heartbeat = () => {
      send(1, sequence);
      awaitingAck = true;
    };
    socket.addEventListener('error', () => fail('无法连接 QQ 网关，请检查网络和机器人权限。'));
    socket.addEventListener('close', () => fail('QQ 网关连接已断开，请重新绑定。'));
    socket.addEventListener('message', event => {
      if (attempt !== active) return;
      try {
        const { op, d, s, t } = JSON.parse(event.data);
        if (s != null) sequence = s;
        if (op === 10) {
          const interval = Number(d?.heartbeat_interval);
          if (!Number.isSafeInteger(interval) || interval < 1 || interval > 2_147_483_647) throw new Error('QQ 网关心跳间隔无效。');
          send(2, { token: `QQBot ${token}`, intents: 1 << 25, shard: [0, 1] });
          clearInterval(attempt.heartbeat);
          attempt.heartbeat = setInterval(() => {
            if (awaitingAck) fail('QQ 网关心跳未响应，请重新绑定。');
            else if (socket.readyState === 1) heartbeat();
          }, interval);
        } else if (op === 11) awaitingAck = false;
        else if (op === 1) heartbeat();
        else if (op === 7 || op === 9) fail('QQ 网关鉴权失败或需要重新连接，请检查机器人权限后重试。');
        else if (op === 0 && t === 'READY' && binding.status === 'connecting') renewCode(attempt);
        else if (op === 0 && binding.status === 'waiting') {
          const expected = kind === 'user' ? ['C2C_MESSAGE_CREATE'] : ['GROUP_AT_MESSAGE_CREATE', 'GROUP_MESSAGE_CREATE'];
          if (!expected.includes(t)) return;
          if (now() >= binding.expiresAt) renewCode(attempt);
          if (!new RegExp(`(?<!\\d)${binding.code}(?!\\d)`).test(String(d?.content ?? ''))) return;
          const openid = kind === 'user' ? d.author?.user_openid : d.group_openid;
          if (typeof openid !== 'string' || !openid.trim()) return;
          try { store(normalize({ [`${kind}Openid`]: openid, [`${kind}Enabled`]: true }, settings)); }
          catch { fail('绑定结果未能保存，接收方仍保持原配置，请重试。'); return; }
          finishBinding(attempt, 'bound');
        }
      } catch { fail('QQ 网关返回了无效的消息，请重新绑定。'); }
    });
  }

  function startBinding({ kind } = {}) {
    if (active) return { ...binding, ok: false, error: '已有 QQ 绑定正在进行。' };
    try {
      if (!Object.hasOwn(LABELS, kind)) throw new Error('不支持的 QQ 绑定类型。');
      if (stop.signal.aborted) throw new Error('QQ 通知服务已关闭。');
      credentials(settings);
    } catch (error) {
      binding = { ok: false, status: 'failed', error: error.message };
      lastError = error.message;
      return binding;
    }
    const attempt = active = { kind, config: settings, abort: new AbortController() };
    binding = { ok: true, kind, status: 'connecting' };
    attempt.deadline = setTimeout(() => finishBinding(attempt, 'failed', '连接 QQ 网关超时，请重新绑定。'), requestTimeoutMs);
    void connect(attempt).catch(error => finishBinding(attempt, 'failed', error.message));
    return binding;
  }

  function cancelBinding() {
    if (active) finishBinding(active, 'cancelled');
    return binding;
  }

  return { publicSettings, saveSettings, startBinding, cancelBinding, getBinding: () => binding, onEvent,
    verify() {
      const config = settings;
      return record('凭据验证', async () => {
        await accessToken(config, { force: true });
        return { ok: true, message: '凭据验证成功。可以继续绑定接收方。' };
      });
    },
    test() {
      const config = settings;
      return record('图文测试', async () => {
        credentials(config);
        targets(config);
        return deliver(config, TEST_MESSAGE, await imageBytes());
      });
    },
    close() {
      stop.abort();
      cancelBinding();
      return queue;
    },
  };
}

module.exports = { createQqNotify, tidTerminal, neutralWarning };
