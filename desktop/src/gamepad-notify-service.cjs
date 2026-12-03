const { randomUUID } = require('node:crypto');
const fs = require('node:fs');
const path = require('node:path');
const { createQqNotify } = require('./qq-notify-service.cjs');

const PROJECT = 'XiaoyuBook/auto-bdsp-rng';
const RELEASE_PAGE = `https://github.com/${PROJECT}/releases`;
const RELEASE_API = `https://api.github.com/repos/${PROJECT}/releases?per_page=100`;
const BUTTONS = new Set('A B X Y L R ZL ZR MINUS PLUS LCLICK RCLICK HOME CAPTURE UP DOWN LEFT RIGHT UP_LEFT UP_RIGHT DOWN_LEFT DOWN_RIGHT'.split(' '));
const DEFAULT_MAPPING = Object.freeze({
  l: 'A', k: 'B', i: 'X', j: 'Y', q: 'L', e: 'R', '1': 'ZL', '3': 'ZR',
  arrowup: 'UP', arrowdown: 'DOWN', arrowleft: 'LEFT', arrowright: 'RIGHT',
  h: 'HOME', enter: 'PLUS', backspace: 'MINUS', c: 'CAPTURE',
});

function normalizeMapping(mapping) {
  if (!mapping || typeof mapping !== 'object' || Array.isArray(mapping)) throw new Error('按键映射无效。');
  const entries = Object.entries(mapping);
  if (entries.length > 128) throw new Error('按键映射数量过多。');
  const result = {};
  for (const [rawKey, button] of entries) {
    const key = rawKey.toLowerCase();
    const supportedKey = /^[ -~]$|^(?:arrow(?:up|down|left|right)|enter|backspace|delete|insert|home|end|pageup|pagedown|f(?:[1-9]|1[0-2]))$/.test(key);
    if (!supportedKey || !BUTTONS.has(button) || Object.hasOwn(result, key)) {
      throw new Error('映射包含不支持或重复的按键。');
    }
    result[key] = button;
  }
  return result;
}

function readJson(file, fallback, validate) {
  try {
    return validate(JSON.parse(fs.readFileSync(file, 'utf8')));
  } catch (error) {
    if (error.code === 'ENOENT' || error instanceof SyntaxError || !error.code) return fallback;
    throw error;
  }
}

function saveJson(file, value) {
  fs.mkdirSync(path.dirname(file), { recursive: true });
  const temporary = path.join(path.dirname(file), `.${randomUUID()}.tmp`);
  let ownsTemp = false;
  try {
    const handle = fs.openSync(temporary, 'wx', 0o600);
    ownsTemp = true;
    try {
      fs.writeFileSync(handle, `${JSON.stringify(value, null, 2)}\n`, 'utf8');
    } finally {
      fs.closeSync(handle);
    }
    fs.renameSync(temporary, file);
  } finally {
    if (ownsTemp) fs.rmSync(temporary, { force: true });
  }
}

function normalizeNotify({ enabled } = {}) {
  if (typeof enabled !== 'boolean') throw new Error('通知设置无效。');
  return { enabled };
}

function stableVersion(tag) {
  if (typeof tag !== 'string') return null;
  return /^v?((?:0|[1-9]\d{0,8})\.(?:0|[1-9]\d{0,8})\.(?:0|[1-9]\d{0,8}))$/.exec(tag)?.[1] ?? null;
}

function compareVersions(left, right) {
  const a = left.split('.').map(Number);
  const b = right.split('.').map(Number);
  return a[0] - b[0] || a[1] - b[1] || a[2] - b[2];
}

function latestDesktopRelease(releases) {
  if (!Array.isArray(releases)) throw new Error('发布服务返回了无效的结果。');
  let best;
  for (const release of releases) {
    if (!release || release.draft || release.prerelease) continue;
    const version = stableVersion(release.tag_name);
    if (!version || !Array.isArray(release.assets) || !release.assets.some(asset =>
      asset?.name?.toLowerCase() === `auto-bdsp-rng-${version}-win-x64.zip`)) continue;
    if (!best || compareVersions(version, best.version) > 0) {
      best = { version, tag: release.tag_name, notes: typeof release.body === 'string' ? release.body : '' };
    }
  }
  return best;
}

function createGamepadNotify({ devices, userData, app, Notification, shell, fetchRelease = globalThis.fetch,
  notificationTimeoutMs = 4_000, updateTimeoutMs = 8_000, canUseManual = () => true,
  safeStorage, nativeImage, frames, log, qqOptions }) {
  const keymapFile = path.join(userData, 'controller-keymap.json');
  const notifyFile = path.join(userData, 'notifications.json');
  const qqFile = path.join(userData, 'qq-notifications.json');
  const qq = createQqNotify({ safeStorage, nativeImage, frames, log, ...qqOptions,
    read: () => readJson(qqFile, {}, value => value), save: value => saveJson(qqFile, value),
  });
  let mapping = readJson(keymapFile, DEFAULT_MAPPING, value => normalizeMapping(value.mapping));
  let settings = readJson(notifyFile, { enabled: false }, normalizeNotify);
  let releasePage = RELEASE_PAGE;
  let updateCheck;

  function release() {
    return devices.request('controller.release', {});
  }

  function onDeviceLost(role) {
    // devices clears manual input and resets the controller on serial disconnect.
    if (role === 'video') void release().catch(() => {});
  }

  function showNotification(title, body) {
    return new Promise(resolve => {
      let notification;
      let timer;
      const finish = (result) => {
        clearTimeout(timer);
        notification?.removeListener('show', shown);
        notification?.removeListener('failed', failed);
        resolve(result);
      };
      const shown = () => finish({ ok: true });
      const failed = (_event, error) => finish({ ok: false, error: error || '系统通知发送失败。' });
      try {
        if (!Notification?.isSupported()) {
          finish({ ok: false, error: '当前系统不支持桌面通知。' });
          return;
        }
        notification = new Notification({ title, body });
        notification.once('show', shown);
        notification.once('failed', failed);
        timer = setTimeout(() => failed(undefined, '未收到系统通知的显示确认。'), notificationTimeoutMs);
        notification.show();
      } catch (error) {
        failed(undefined, error.message);
      }
    });
  }

  function onEvent(event) {
    const remote = qq.onEvent(event);
    if (!settings.enabled) return remote;
    if (event.type === 'run.stopped' && event.report.code !== 'user' && event.report.code !== 'completed') {
      void showNotification(event.report.title, event.report.detail);
    } else if (event.type === 'naming.result' && event.result.status === 'done') {
      const id = String(event.result.targetTid).padStart(6, '0');
      void showNotification('取名完成', `目标 TID ${id}`);
    }
    return remote;
  }

  async function fetchUpdate() {
    const current = app.getVersion();
    try {
      const version = stableVersion(current);
      if (!version) throw new Error('当前桌面应用版本无效。');
      const signal = AbortSignal.timeout(updateTimeoutMs);
      const response = await fetchRelease(RELEASE_API, {
        signal,
        redirect: 'error',
        headers: { Accept: 'application/vnd.github+json', 'User-Agent': 'Auto-BDSP-RNG-Desktop' },
      });
      if (!response.ok) throw new Error(`发布服务返回 HTTP ${response.status}。`);
      const release = latestDesktopRelease(await response.json());
      releasePage = release ? `${RELEASE_PAGE}/tag/${release.tag}` : RELEASE_PAGE;
      if (!release) return { current, latest: current, hasUpdate: false, notes: '暂未发布桌面版 Windows 安装包。' };
      return { current, latest: release.version, hasUpdate: compareVersions(release.version, version) > 0, notes: release.notes };
    } catch (error) {
      releasePage = RELEASE_PAGE;
      const message = error.name === 'TimeoutError' ? '连接发布服务超时。' : error.message;
      return { current, latest: current, hasUpdate: false, notes: `检查更新失败：${message}`, error: message };
    }
  }

  function checkUpdate() {
    if (!updateCheck) updateCheck = fetchUpdate().finally(() => { updateCheck = undefined; });
    return updateCheck;
  }

  async function request(command, payload = {}) {
    switch (command) {
      case 'controller.key': {
        const { key, pressed } = payload;
        if (!BUTTONS.has(key) || typeof pressed !== 'boolean') throw new Error('按键或按键状态无效。');
        if (pressed && !canUseManual()) throw new Error('伊机控正在被自动任务使用。');
        return devices.request(command, { key, pressed });
      }
      case 'controller.release': return release();
      case 'controller.getKeymap': return { mapping: { ...mapping } };
      case 'controller.saveKeymap': {
        const next = normalizeMapping(payload.mapping);
        saveJson(keymapFile, { mapping: next });
        mapping = next;
        return { mapping: { ...mapping } };
      }
      case 'notify.test': return showNotification('Auto BDSP RNG', '这是一条测试通知。');
      case 'notify.getSettings': return { ...settings };
      case 'notify.saveSettings': {
        const next = normalizeNotify(payload);
        saveJson(notifyFile, next);
        settings = next;
        return { ...settings };
      }
      case 'notify.getQqSettings': return qq.publicSettings();
      case 'notify.saveQqSettings': return qq.saveSettings(payload);
      case 'notify.verifyQq': return qq.verify();
      case 'notify.testQq': return qq.test();
      case 'notify.startQqBinding': return qq.startBinding(payload);
      case 'notify.getQqBinding': return qq.getBinding();
      case 'notify.cancelQqBinding': return qq.cancelBinding();
      case 'notify.openQqGuide':
        await shell.openExternal(`https://github.com/${PROJECT}/blob/main/docs/QQ_BOT_SETUP.md`);
        return { ok: true };
      case 'app.getInfo': return { name: app.getName(), version: app.getVersion(), isPackaged: app.isPackaged };
      case 'app.checkUpdate': return checkUpdate();
      case 'app.openRelease':
        await shell.openExternal(releasePage);
        return { ok: true };
      case 'app.openGuide':
        await shell.openExternal(`https://github.com/${PROJECT}/blob/main/docs/USAGE.md`);
        return { ok: true };
      case 'app.openLogs': {
        const directory = path.join(userData, 'logs');
        fs.mkdirSync(directory, { recursive: true });
        const error = await shell.openPath(directory);
        if (error) throw new Error(error);
        return { ok: true };
      }
      default: throw new Error(`未知的手柄、通知或应用指令：${command}`);
    }
  }

  return { request, release, onDeviceLost, onEvent, close: qq.close };
}

module.exports = { createGamepadNotify };
