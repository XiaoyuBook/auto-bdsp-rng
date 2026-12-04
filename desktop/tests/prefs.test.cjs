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
  const storage = jsonState(directory, 'preferences.json');
  const services = [];
  t.after(async () => {
    try {
      await Promise.all(services.map(prefs => prefs.close()));
    } finally {
      try {
        await rm(directory, { force: true, recursive: true, maxRetries: 5, retryDelay: 25 });
      } catch (error) {
        t.diagnostic(`Preferences test directory: ${directory}`);
        throw error;
      }
    }
  });
  return { directory, create(options) {
    const prefs = createPreferences({ storage, ...options });
    services.push(prefs);
    return prefs;
  } };
}

test('desktop options and video selection survive restart and update both windows', async t => {
  const { create } = await fixture(t);
  const events = [];
  const prefs = create({ emit: event => events.push(event) });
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

  const restarted = create();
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
  const { directory, create } = await fixture(t);
  const file = path.join(directory, 'preferences.json');
  await writeFile(file, JSON.stringify({ previewShowRegions: false, previewAlwaysOnTop: 'false',
    zoomFactor: 4, monitorWidth: 14, video: { id: 'incorrect' }, mainBounds: { width: -1 } }));
  const prefs = create();
  assert.deepEqual(await prefs.request('prefs.get'), {
    previewAlwaysOnTop: true, previewShowRegions: false, zoomFactor: null, monitorCollapsed: true,
  });
  assert.equal(prefs.getVideo(), undefined);
  await assert.rejects(prefs.request('prefs.save', { previewAlwaysOnTop: false, mainBounds: primary.workArea }), /mainBounds/);
  assert.equal(JSON.parse(await readFile(file, 'utf8')).previewAlwaysOnTop, 'false');
  await writeFile(file, '{');
  const errors = [];
  const recovered = create({ onError: error => errors.push(error) });
  assert.equal((await recovered.request('prefs.get')).previewShowRegions, true);
  assert.equal(errors.length, 1);
  await recovered.request('prefs.save', { previewShowRegions: false });
  assert.equal(JSON.parse(await readFile(file, 'utf8')).previewShowRegions, false);
});

test('preview preferences use an independent validated patch and survive restart', async t => {
  const { create } = await fixture(t);
  const prefs = create();
  const main = new MockWindow();
  const preview = new MockWindow();
  await prefs.load();
  prefs.attachWindow(main);
  prefs.attachWindow(preview, { isPreview: true });
  assert.deepEqual(await prefs.getPreviewPreferences(), { alwaysOnTop: true, showOverlay: true });
  await Promise.all([
    prefs.savePreviewPreferences({ alwaysOnTop: false }),
    prefs.request('prefs.save', { zoomFactor: 0.8 }),
    prefs.savePreviewPreferences({ showOverlay: false }),
  ]);
  for (const payload of [null, { showOverlay: 'false' }, { zoomFactor: 1 }, { video: {}, alwaysOnTop: true }]) {
    await assert.rejects(prefs.savePreviewPreferences(payload), /Invalid preview preference/);
  }
  assert.deepEqual(await prefs.getPreviewPreferences(), { alwaysOnTop: false, showOverlay: false });
  assert.equal(preview.onTop, false);
  assert.equal(main.onTop, undefined);
  assert.equal(preview.zoom, 0.8);
  await prefs.close();
  assert.deepEqual(await create().getPreviewPreferences(), { alwaysOnTop: false, showOverlay: false });
});

test('closing drains writes accepted before preference loading and cancels future bounds captures', async () => {
  const loading = Promise.withResolvers();
  const lockedWrite = Promise.withResolvers();
  const firstWrite = Promise.withResolvers();
  const written = [];
  const prefs = createPreferences({ storage: {
    read: () => loading.promise,
    async write(value) {
      firstWrite.resolve(value);
      await lockedWrite.promise;
      written.push(value);
    },
  } });
  const main = new MockWindow();
  prefs.attachWindow(main);
  main.emit('resize');
  const save = prefs.request('prefs.save', { monitorCollapsed: false });
  const stopping = prefs.close();
  assert.equal(prefs.close(), stopping);
  loading.resolve(undefined);
  assert.equal((await firstWrite.promise).monitorCollapsed, false);
  assert.equal(await Promise.race([stopping, Promise.resolve('writing')]), 'writing');
  lockedWrite.resolve();
  await stopping;
  assert.deepEqual(await save, prefs.get());
  assert.equal(written.length, 2);
  assert.deepEqual(written.at(-1).mainBounds, main.bounds);
  main.bounds.width = 800;
  main.emit('resize');
  main.emit('close');
  await assert.rejects(prefs.savePreviewPreferences({ showOverlay: false }), /preferences are closed/);
  assert.equal(written.length, 2);
});
