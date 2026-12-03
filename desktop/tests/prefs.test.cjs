const assert = require('node:assert/strict');
const { EventEmitter } = require('node:events');
const { mkdtemp, readFile, rm, writeFile } = require('node:fs/promises');
const { tmpdir } = require('node:os');
const path = require('node:path');
const { test } = require('node:test');
const { createPreferences, fitMainBounds } = require('../src/prefs-service.cjs');
const { jsonState } = require('../src/task-state.cjs');

const primary = { workArea: { x: 0, y: 0, width: 1920, height: 1040 } };
const secondary = { workArea: { x: -1600, y: 0, width: 1600, height: 860 } };

class MockWindow extends EventEmitter {
  constructor(bounds = { x: 0, y: 0, width: 1440, height: 920 }) {
    super();
    this.bounds = bounds;
    this.webContents = new EventEmitter();
    this.webContents.setZoomFactor = value => { this.zoom = value; };
  }
  isDestroyed() { return false; }
  isMinimized() { return false; }
  isMaximized() { return false; }
  isFullScreen() { return false; }
  setAlwaysOnTop(value) { this.onTop = value; }
  setBounds(bounds) { this.bounds = bounds; }
  getNormalBounds() { return this.bounds; }
}

async function fixture(t) {
  const directory = await mkdtemp(path.join(tmpdir(), 'bdsp-prefs-'));
  t.after(() => rm(directory, { force: true, recursive: true }));
  return { directory, storage: jsonState(directory, 'preferences.json') };
}

test('desktop options and video selection survive restart and update both windows', async t => {
  const { storage } = await fixture(t);
  const events = [];
  const prefs = createPreferences({ storage, emit: event => events.push(event) });
  await prefs.load();
  const main = new MockWindow();
  const preview = new MockWindow();
  prefs.attachWindow(main, { displays: () => [primary, secondary] });
  prefs.attachWindow(preview, { isPreview: true });
  assert.equal(preview.onTop, true);
  assert.equal(main.zoom, 1);
  const video = { device: '窗口投影 - Switch', id: 'obs-title:窗口投影 - Switch', api: 'obs' };
  const [_, snapshot] = await Promise.all([
    prefs.saveVideo(video),
    prefs.request('prefs.save', { previewAlwaysOnTop: false, previewShowRegions: false,
      zoomFactor: 0.8, monitorCollapsed: false, monitorWidth: 500 }),
  ]);
  assert.deepEqual(events, [{ type: 'prefs.changed', preferences: snapshot }]);
  assert.equal(preview.onTop, false);
  assert.equal(main.zoom, 0.8);
  assert.equal(preview.zoom, 0.8);
  preview.zoom = 1;
  preview.webContents.emit('did-finish-load');
  assert.equal(preview.zoom, 0.8);
  main.bounds = { x: -1500, y: 50, width: 1200, height: 700 };
  main.emit('resize');
  await prefs.close();

  const restarted = createPreferences({ storage });
  await restarted.load();
  assert.deepEqual(restarted.getVideo(), video);
  assert.deepEqual(await restarted.request('prefs.get'), snapshot);
  const restoredMain = new MockWindow();
  restarted.attachWindow(restoredMain, { displays: () => [primary, secondary] });
  assert.deepEqual(restoredMain.bounds, main.bounds);
  assert.equal(restoredMain.zoom, 0.8);
  const reset = await restarted.request('prefs.save', { zoomFactor: null, monitorWidth: null });
  assert.equal(reset.zoomFactor, null);
  assert.equal(Object.hasOwn(reset, 'monitorWidth'), false);
  assert.equal(restoredMain.zoom, 1);
  assert.deepEqual(restarted.getVideo(), video);
  await restarted.close();
});

test('bounds restore onto an attached display and prevent an offscreen or oversized window', () => {
  assert.deepEqual(fitMainBounds({ x: -1500, y: 80, width: 1360, height: 850 }, [primary, secondary]),
    { x: -1500, y: 10, width: 1360, height: 850 });
  assert.deepEqual(fitMainBounds({ x: -1600, y: 40, width: 1200, height: 700 }, [primary]),
    { x: 360, y: 170, width: 1200, height: 700 });
  assert.deepEqual(fitMainBounds({ x: 1910, y: -20, width: 900, height: 1200 }, [primary]),
    { x: 1020, y: 0, width: 900, height: 1040 });
});

test('older, malformed and invalid preferences load defaults and reject invalid writes', async t => {
  const { directory, storage } = await fixture(t);
  const file = path.join(directory, 'preferences.json');
  await writeFile(file, JSON.stringify({ previewShowRegions: false, previewAlwaysOnTop: 'false',
    zoomFactor: 4, monitorWidth: 14, video: { id: 'incorrect' }, mainBounds: { width: -1 } }));
  const prefs = createPreferences({ storage });
  assert.deepEqual(await prefs.request('prefs.get'), {
    previewAlwaysOnTop: true, previewShowRegions: false, zoomFactor: null, monitorCollapsed: true,
  });
  assert.equal(prefs.getVideo(), undefined);
  await assert.rejects(prefs.request('prefs.save', { previewAlwaysOnTop: false, mainBounds: primary.workArea }), /mainBounds/);
  assert.equal(JSON.parse(await readFile(file, 'utf8')).previewAlwaysOnTop, 'false');
  await writeFile(file, '{');
  const errors = [];
  const recovered = createPreferences({ storage, onError: error => errors.push(error) });
  assert.equal((await recovered.request('prefs.get')).previewShowRegions, true);
  assert.equal(errors.length, 1);
  await recovered.request('prefs.save', { previewShowRegions: false });
  assert.equal(JSON.parse(await readFile(file, 'utf8')).previewShowRegions, false);
});
