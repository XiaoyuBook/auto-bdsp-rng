const DEFAULTS = Object.freeze({ previewAlwaysOnTop: true, previewShowRegions: true, zoomFactor: null, monitorCollapsed: false });
const minimum = { width: 720, height: 480 };
const videoApis = new Set(['auto', 'mf', 'dshow', 'obs']);
const boolean = value => typeof value === 'boolean';
const valid = {
  previewAlwaysOnTop: boolean,
  previewShowRegions: boolean,
  zoomFactor: value => value === null || (Number.isFinite(value) && value >= 0.5 && value <= 1.25),
  monitorCollapsed: boolean,
  monitorWidth: value => value === null || (Number.isInteger(value) && value >= 200 && value <= 1000),
};
const plainObject = value => value !== null && typeof value === 'object' && !Array.isArray(value);
const validText = value => typeof value === 'string' && !!value.trim() && value.length <= 2048;

function videoSelection(value) {
  if (!plainObject(value) || !videoApis.has(value.api) || !validText(value.device) || !validText(value.id)) return;
  return { device: value.device, id: value.id, api: value.api };
}

function windowBounds(value) {
  if (!plainObject(value)) return;
  const { x, y, width, height } = value;
  if (![x, y, width, height].every(v => Number.isInteger(v) && Math.abs(v) <= 100_000) || width <= 0 || height <= 0) return;
  return { x, y, width, height };
}

function fitMainBounds(saved, displays) {
  if (!saved) return;
  const areas = displays.map(display => windowBounds(display.workArea)).filter(Boolean);
  if (!areas.length) return;
  const overlap = area => Math.max(0, Math.min(saved.x + saved.width, area.x + area.width) - Math.max(saved.x, area.x)) *
    Math.max(0, Math.min(saved.y + saved.height, area.y + area.height) - Math.max(saved.y, area.y));
  const work = areas.reduce((best, area) => overlap(area) > overlap(best) ? area : best);
  const width = Math.min(work.width, Math.max(minimum.width, saved.width));
  const height = Math.min(work.height, Math.max(minimum.height, saved.height));
  if (!overlap(work)) {
    return { x: work.x + Math.floor((work.width - width) / 2), y: work.y + Math.floor((work.height - height) / 2), width, height };
  }
  const x = Math.max(work.x, Math.min(saved.x, work.x + work.width - width));
  const y = Math.max(work.y, Math.min(saved.y, work.y + work.height - height));
  return { x, y, width, height };
}

function createPreferences({ storage, emit = () => {}, onError = () => {}, boundsDebounceMs = 250 }) {
  let state = { ...DEFAULTS };
  let loading, main, timer, closing, pending = Promise.resolve();
  const windows = new Map();

  function load() {
    return loading ??= (async () => {
      try {
        const saved = await storage.read();
        if (!plainObject(saved)) return;
        for (const [key, validate] of Object.entries(valid)) {
          if (validate(saved[key])) state[key] = saved[key];
        }
        state.video = videoSelection(saved.video);
        state.mainBounds = windowBounds(saved.mainBounds);
      } catch (error) { onError(error); }
    })();
  }

  function get() {
    return Object.fromEntries(Object.keys(valid).filter(key => key !== 'monitorWidth' || state[key] != null).map(key => [key, state[key]]));
  }

  function getVideo() { return state.video && { ...state.video }; }
  function getMainBounds(displays) { return fitMainBounds(state.mainBounds, displays); }

  function change(update, apply = () => {}) {
    if (closing) return Promise.reject(new Error('Desktop preferences are closed.'));
    const writing = pending.then(async () => {
      await load();
      if (Object.entries(update).every(([key, value]) => JSON.stringify(state[key]) === JSON.stringify(value))) return;
      const next = { ...state, ...update };
      await storage.write(next);
      state = next;
      apply();
    });
    pending = writing.catch(onError);
    return writing;
  }

  function saveVideo(value) {
    const video = videoSelection(value);
    if (!video) throw new Error('无效的视频设备偏好。');
    return change({ video });
  }

  function applyWindow(window, isPreview) {
    if (window.isDestroyed()) return;
    if (isPreview) window.setAlwaysOnTop(state.previewAlwaysOnTop);
    const zoom = state.zoomFactor ?? 1;
    window.webContents.setZoomFactor(zoom);
    if (!isPreview && typeof window.setTitleBarOverlay === 'function') {
      const height = Math.max(30, Math.round(42 * zoom));
      const symbolColor = typeof window.isFocused === 'function' && !window.isFocused() ? '#5a6575' : '#8c98a8';
      try { window.setTitleBarOverlay({ color: '#0e1218', symbolColor, height }); } catch {}
    }
  }

  async function request(command, payload = {}) {
    if (command === 'prefs.get') { await load(); await pending; return get(); }
    if (command !== 'prefs.save' || !plainObject(payload)) throw new Error('无效的桌面偏好请求。');
    for (const [key, value] of Object.entries(payload)) {
      if (!Object.hasOwn(valid, key) || !valid[key](value)) throw new Error(`无效的桌面偏好：${key}`);
    }
    await change(payload, () => {
      for (const [window, isPreview] of windows) applyWindow(window, isPreview);
      emit({ type: 'prefs.changed', preferences: get() });
    });
    return get();
  }

  function previewPreferences() {
    return { alwaysOnTop: state.previewAlwaysOnTop, showOverlay: state.previewShowRegions };
  }

  async function getPreviewPreferences() {
    await load();
    await pending;
    return previewPreferences();
  }

  async function savePreviewPreferences(payload) {
    if (!plainObject(payload)) throw new Error('Invalid preview preferences.');
    const update = {};
    const keys = { alwaysOnTop: 'previewAlwaysOnTop', showOverlay: 'previewShowRegions' };
    for (const [key, value] of Object.entries(payload)) {
      if (!Object.hasOwn(keys, key) || !boolean(value)) throw new Error(`Invalid preview preference: ${key}`);
      update[keys[key]] = value;
    }
    await change(update, () => {
      if (Object.hasOwn(update, 'previewAlwaysOnTop')) {
        for (const [window, isPreview] of windows) {
          if (isPreview && !window.isDestroyed()) window.setAlwaysOnTop(state.previewAlwaysOnTop);
        }
      }
      emit({ type: 'prefs.changed', preferences: get() });
    });
    return previewPreferences();
  }

  function captureBounds(window) {
    clearTimeout(timer);
    if (closing || window.isDestroyed()) return;
    const mainBounds = windowBounds(window.getNormalBounds());
    if (mainBounds) void change({ mainBounds }).catch(() => {});
  }

  function attachWindow(window, { isPreview = false, displays = () => [] } = {}) {
    windows.set(window, isPreview);
    applyWindow(window, isPreview);
    // Chromium can reset a per-origin zoom on the first navigation.
    window.webContents.on('did-finish-load', () => applyWindow(window, isPreview));
    if (!isPreview) {
      main = window;
      const bounds = getMainBounds(displays());
      if (bounds) window.setBounds(bounds);
      const changed = () => {
        if (closing || window.isMinimized() || window.isMaximized() || window.isFullScreen()) return;
        clearTimeout(timer);
        timer = setTimeout(() => captureBounds(window), boundsDebounceMs);
        timer.unref();
      };
      window.on('move', changed);
      window.on('resize', changed);
      window.on('close', () => captureBounds(window));
    }
    window.once('closed', () => {
      windows.delete(window);
      if (main === window) main = undefined;
    });
  }

  function close() {
    if (closing) return closing;
    if (main) captureBounds(main);
    clearTimeout(timer);
    // All writes enter pending synchronously, including writes waiting for the initial load.
    closing = Promise.all([pending, loading]).then(() => {});
    return closing;
  }

  return { load, get, getVideo, saveVideo, getMainBounds, attachWindow, request,
    getPreviewPreferences, savePreviewPreferences, close };
}

module.exports = { createPreferences, fitMainBounds };
