const assert = require('node:assert/strict');
const fs = require('node:fs');
const path = require('node:path');
const { test } = require('node:test');
const { RuntimeClient } = require('../runtime-client.cjs');
const { runNative } = require('../script-native.cjs');

const desktop = path.resolve(__dirname, '..');
const staged = path.join(desktop, 'runtime');
const checkpointScript = '$items = [1, 2]\nPRINT "native"\nA DOWN\nWAIT 500\nPRINT "old"';
const ordinaryCheckpointScript = 'PRINT "before"\nA DOWN\nWAIT 1000\nPRINT "old"';
function editedVisionScript(takeBranch, printResult = false, text = checkpointScript) {
  return text.replace('PRINT "old"', [
    `IF ${takeBranch ? 'TRUE' : 'FALSE'}`, '$text = @宝可表',
    ...(printResult ? ['PRINT $text'] : []), 'ENDIF', 'PRINT "new"',
  ].join('\n'));
}

function runtimeCheckout() {
  const manifest = path.join(staged, 'runtime-build.json');
  if (!fs.existsSync(manifest)) return null;
  const { checkoutRevision, patch } = JSON.parse(fs.readFileSync(manifest, 'utf8'));
  return path.join(desktop, '.runtime-build', `${checkoutRevision.slice(0, 12)}-${patch?.sha256.slice(0, 20) || 'unpatched'}`);
}

function frameFixture() {
  const checkout = runtimeCheckout();
  if (!checkout) return null;
  const publisher = path.join(checkout, 'runtime', 'build', 'Release', 'script-frame-source.exe');
  const fixtures = path.join(checkout, 'tests', 'fixtures');
  if (!fs.existsSync(publisher)) return null;
  const reference = require(path.join(fixtures, 'script-host-video-reference.json'));
  const row = reference.cases.find(item => item.id === 'label/valid-method5');
  return { publisher, image: path.join(fixtures, row.image), label: row.labels['标签中文'], scriptValue: 100 };
}

async function publishFrame(t, fixture) {
  // The publisher uses the native shared-memory format and a pinned known image.
  const publisher = new RuntimeClient({ executable: fixture.publisher, role: 'script-frame-source' });
  t.after(() => publisher.close());
  return { publisher, video: await publisher.call('start', { path: fixture.image }) };
}

if (require.main === module) {
  const frame = frameFixture();
  assert.ok(frame, 'Run desktop runtime:prepare --build before the native video suite.');
  require(path.join(runtimeCheckout(), 'tests', 'script-host-video-cpp.cjs'));

  for (const [mode, text, firstLog, waitLine, waitMs] of [
    ['ordinary', ordinaryCheckpointScript, 'before', 3, 1000],
    ['advanced', checkpointScript, 'native', 4, 500],
  ]) test(`native ${mode} script reads the first frame at the hot-edited expression`, async t => {
    const output = path.join(desktop, '.test-output');
    fs.mkdirSync(output, { recursive: true });
    const root = fs.mkdtempSync(path.join(output, 'native-vision-'));
    t.after(() => fs.rmSync(root, { recursive: true, force: true }));
    fs.mkdirSync(path.join(root, 'ImgLabel'));
    fs.writeFileSync(path.join(root, 'ImgLabel', '宝可表.IL'), JSON.stringify(frame.label));

    for (const scenario of [
      { name: 'skipped branch', takeBranch: false, frameReads: 0, videoRequests: 0 },
      { name: 'matched image', takeBranch: true, frameReads: 1, videoRequests: 1, publish: true },
      { name: 'missing video', takeBranch: true, frameReads: 0, videoRequests: 1, error: /连接视频源/ },
      { name: 'stale frame', takeBranch: true, frameReads: 0, videoRequests: 1, publish: true, error: /frame is stale/ },
    ]) await t.test(scenario.name, async child => {
      const source = scenario.publish ? await publishFrame(child, frame) : null;
      if (source && scenario.error) await source.publisher.call('stale');
      const name = '入口.ecs';
      const paused = Promise.withResolvers();
      const logs = [];
      const visualDiagnostics = [];
      const images = [];
      const requests = [];
      let pauseSent = false;
      const run = runNative(path.join(staged, 'poke-runtime.exe'), {
        text, name, rootDirectory: root, scriptDir: root,
        manualPause: true, deferVideo: true, requestVideo: true, diagnostics: true,
      }, {
        request(method) {
          requests.push(method);
          return method === 'script.video' ? source?.video ?? {} : {};
        },
        progress(event) {
          if (!pauseSent && event.line === waitLine && event.action.startsWith('等待 ')) {
            pauseSent = true;
            run.pause();
          }
        },
        paused: paused.resolve,
        log: message => logs.push(message.trim()),
        diagnostic: event => { if (event.kind === 'video.frame') visualDiagnostics.push(event); },
        imageResult: event => images.push(event),
      });
      child.after(async () => { run.stop(); await run.done.catch(() => {}); });
      const point = await Promise.race([paused.promise, run.done.then(() => assert.fail('Script completed without pausing'))]);
      assert.equal(point.line, waitLine);
      assert.ok(point.waitLeftMs > 0 && point.waitLeftMs <= waitMs);
      assert.deepEqual(requests, ['script.acquire', 'controller.key', 'script.neutral']);
      assert.equal(visualDiagnostics.length, 0);
      assert.deepEqual(await run.resume(editedVisionScript(scenario.takeBranch, scenario.publish, text)), { ok: true });
      if (scenario.error) {
        await assert.rejects(run.done, error => {
          assert.equal(error.source, name);
          assert.equal(error.line, waitLine + 2);
          assert.match(error.message, scenario.error);
          return true;
        });
      } else await run.done;
      assert.deepEqual(logs, scenario.error ? [firstLog] : scenario.publish ? [firstLog, '100', 'new'] : [firstLog, 'new']);
      assert.deepEqual(requests, ['script.acquire', 'controller.key', 'script.neutral', 'script.restore',
        ...Array(scenario.videoRequests).fill('script.video')]);
      assert.equal(visualDiagnostics.length, scenario.frameReads);
      assert.deepEqual(images.map(event => [event.labelName, event.scriptValue]),
        scenario.frameReads ? [['宝可表', frame.scriptValue]] : []);
      if (scenario.frameReads) assert.equal(visualDiagnostics[0].location.line, waitLine + 2);
      child.diagnostic(`waitLeftMs=${point.waitLeftMs}, frameReads=${visualDiagnostics.length}, videoRequests=${scenario.videoRequests}, logs=${JSON.stringify(logs)}`);
    });
  });
}

module.exports = { checkpointScript, ordinaryCheckpointScript, editedVisionScript, frameFixture, publishFrame };
