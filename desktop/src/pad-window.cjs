const path = require('node:path');

const PAD_SIZE = 100;

function createPadWindow({
  BrowserWindow,
  screen,
  preload,
  rendererUrl,
  trustedRenderer,
  windows,
  session,
  getPrimaryWindow,
  onClosed = () => {},
}) {
  let pad;
  let lastPosition = null;
  let moveOrigin = null;
  let closing = false;

  const lockSize = (window, size = PAD_SIZE) => {
    window.setResizable(true);
    window.setMinimumSize(0, 0);
    window.setMaximumSize(0, 0);
    window.setContentSize(size, size);
    window.setMinimumSize(size, size);
    window.setMaximumSize(size, size);
    window.setResizable(false);
  };

  const clampPosition = (x, y, size = PAD_SIZE) => {
    const point = { x: Math.round(x + size / 2), y: Math.round(y + size / 2) };
    const display = screen.getDisplayNearestPoint(point) || screen.getPrimaryDisplay();
    const area = display?.workArea;
    if (!area) return { x: Math.round(x), y: Math.round(y) };
    const maxX = Math.max(area.x, area.x + area.width - size);
    const maxY = Math.max(area.y, area.y + area.height - size);
    return {
      x: Math.min(Math.max(Math.round(x), area.x), maxX),
      y: Math.min(Math.max(Math.round(y), area.y), maxY),
    };
  };

  const defaultPosition = (size = PAD_SIZE) => {
    const primary = getPrimaryWindow?.();
    const display = primary && !primary.isDestroyed()
      ? screen.getDisplayMatching(primary.getBounds())
      : screen.getPrimaryDisplay();
    const area = display?.workArea;
    if (!area) return { x: 24, y: 24 };
    return {
      x: Math.round(area.x + area.width / 2 - size / 2),
      y: Math.round(area.y + area.height / 2 - size / 2),
    };
  };

  const positionWindow = (x, y, size = PAD_SIZE) => {
    if (!pad || pad.isDestroyed()) return;
    const clamped = clampPosition(x, y, size);
    pad.setBounds({ x: clamped.x, y: clamped.y, width: size, height: size });
    lastPosition = [clamped.x, clamped.y];
  };

  const disposeWindow = () => {
    const window = pad;
    if (!window || window.isDestroyed()) {
      pad = undefined;
      moveOrigin = null;
      return;
    }
    try { lastPosition = window.getPosition(); } catch {}
    pad = undefined;
    moveOrigin = null;
    window.destroy();
  };

  const ensureWindow = () => {
    if (pad && !pad.isDestroyed()) return pad;
    const window = new BrowserWindow({
      width: PAD_SIZE,
      height: PAD_SIZE,
      show: false,
      frame: false,
      transparent: true,
      resizable: false,
      movable: true,
      focusable: false,
      skipTaskbar: true,
      hasShadow: false,
      backgroundColor: '#00000000',
      alwaysOnTop: true,
      webPreferences: {
        preload: preload || path.join(__dirname, '..', 'preload.cjs'),
        contextIsolation: true,
        nodeIntegration: false,
        sandbox: true,
        backgroundThrottling: false,
      },
    });
    pad = window;
    lockSize(window, PAD_SIZE);
    window.setAlwaysOnTop(true, 'floating');

    const contents = window.webContents;
    const id = contents.id;
    windows.set(id, window);
    const detach = session.attach(message => {
      if (!contents.isDestroyed() && trustedRenderer(contents.getURL())) {
        contents.send('backend:event', message);
      }
    });
    contents.setWindowOpenHandler(() => ({ action: 'deny' }));
    contents.on('will-navigate', (event, url) => { if (!trustedRenderer(url)) event.preventDefault(); });
    contents.on('will-redirect', (event, url) => { if (!trustedRenderer(url)) event.preventDefault(); });
    contents.on('render-process-gone', () => {
      if (pad === window && !window.isDestroyed()) window.destroy();
    });
    window.on('closed', () => {
      detach();
      windows.delete(id);
      if (pad === window) {
        pad = undefined;
        moveOrigin = null;
        if (!closing) onClosed();
      }
    });
    void window.loadURL(`${rendererUrl}#/pad`).catch(() => {
      if (pad === window && !window.isDestroyed()) window.destroy();
    });
    return window;
  };

  const show = () => {
    if (closing) return;
    const window = ensureWindow();
    const [x, y] = lastPosition ?? (() => {
      const p = defaultPosition(PAD_SIZE);
      return [p.x, p.y];
    })();
    lockSize(window, PAD_SIZE);
    positionWindow(x, y, PAD_SIZE);
    window.setAlwaysOnTop(true, 'floating');
    if (!window.isVisible()) window.showInactive();
    return window;
  };

  const hide = () => {
    disposeWindow();
  };

  const moveBy = (dx, dy, dragId) => {
    if (!pad || pad.isDestroyed()) return;
    if (!Number.isFinite(dx) || !Number.isFinite(dy)) return;
    const position = pad.getPosition();
    if (dragId && moveOrigin?.id !== dragId) moveOrigin = { id: dragId, position };
    const origin = dragId ? moveOrigin.position : position;
    positionWindow(origin[0] + dx, origin[1] + dy, PAD_SIZE);
  };

  const resetPosition = () => {
    if (!pad || pad.isDestroyed()) return;
    moveOrigin = null;
    const cursor = screen.getCursorScreenPoint?.();
    const display = (cursor ? screen.getDisplayNearestPoint(cursor) : null) || screen.getPrimaryDisplay();
    const area = display?.workArea;
    if (!area) return;
    positionWindow(area.x + area.width / 2 - PAD_SIZE / 2, area.y + area.height / 2 - PAD_SIZE / 2, PAD_SIZE);
  };

  const close = () => {
    closing = true;
    disposeWindow();
  };

  return {
    getWindow: () => (pad && !pad.isDestroyed() ? pad : undefined),
    isOpen: () => Boolean(pad && !pad.isDestroyed()),
    show,
    hide,
    moveBy,
    resetPosition,
    close,
  };
}

module.exports = { createPadWindow, PAD_SIZE };
