'use strict';

const fs = require('node:fs');
const path = require('node:path');
const Module = require('node:module');
const assert = require('node:assert/strict');
const [electron, edge] = process.argv.slice(2);
const input = JSON.parse(fs.readFileSync(0, 'utf8'));

// 复用归档单测的虚拟设备工厂。测试案例本体由 node --test 单独核对。
function archivedHarness(root, testPath, stop, exports) {
  const filename = path.join(root, 'desktop/tests', testPath);
  const source = fs.readFileSync(filename, 'utf8');
  const boundary = source.indexOf(stop);
  assert.ok(boundary > 0);
  const harness = new Module(filename, module);
  harness.filename = filename;
  harness.paths = Module._nodeModulePaths(path.dirname(filename));
  harness._compile(`${source.slice(0, boundary)}\nmodule.exports = ${exports};`, filename);
  return harness.exports;
}

async function main() {
  const { makeHarness, end, eventList, seed, deferred, createSession, createRecordsLogs } = archivedHarness(edge,
    'tid-service.test.cjs', "test('target pool", '{ makeHarness, end, eventList, seed, deferred, createSession, createRecordsLogs }');
  const tid = [];
  for (const lag of [null, 'searchLag', 'sleepLag', 'prepareLag', 'firstInputLag']) {
    const options = lag ? { [lag]: 60_000 } : {};
    const { service, events, calls, stopped } = makeHarness(options);
    await end(service);
    const report = await stopped;
    const [result] = eventList(events, 'naming.result', 'result');
    const { runId, ...stable } = result;
    const namingWrites = calls.filter(call => call.kind === 'naming').length;
    assert.equal(namingWrites, lag ? 0 : 1);
    tid.push({ options, code: report.code, namingStarts: namingWrites, result: stable,
      calls: calls.map(({ kind, round, at }) => ({ kind, round, atMs: at })) });
  }

  const session = createSession('0.1.0');
  const records = createRecordsLogs({ queryLogs: session.queryLogs });
  const captureStarted = deferred();
  const finishCapture = deferred();
  const history = makeHarness({
    onEvent(event) { records.onEvent(event); session.publish(event); },
    async capture(_count, args, now) {
      if (args.round === 1) return { ...seed, adv: 3, measuredAt: now };
      captureStarted.resolve();
      await finishCapture.promise;
      return { ...seed, measuredAt: now };
    },
  });
  const manual = await history.service.request('tid.table.generate', { ...seed, range: 6 });
  const { runId } = await end(history.service, { loop: { kind: 'count', count: 2 } });
  const page = async scope => (await history.service.request('tid.rows', { ...scope, offset: 0, limit: 30 })).total;
  await captureStarted.promise;
  const beforeClearRound1 = await page({ runId, round: 1 });
  const cleared = await records.request('records.clear', {});
  history.service.clearRows();
  if (cleared.cleared > 0) session.clearRecords();
  finishCapture.resolve();
  const terminal = await history.stopped;
  const afterClear = {
    oldRoundRows: await page({ runId, round: 1 }),
    activeRoundRows: await page({ runId, round: 2 }),
    manualRows: await page({ tableId: manual.tableId }),
  };
  const historyClear = { beforeClearRound1, cleared, afterClear, finalRound: terminal.round,
    naming: eventList(history.events, 'naming.result', 'result').map(({ round, status }) => [round, status]) };
  await records.close();
  await history.service.shutdown();

  const { fixture } = archivedHarness(edge, 'gamepad-notify.test.cjs',
    'const release =', '{ fixture }');
  const gamepad = [];
  for (const interrupt of [false, true]) {
    const commands = [];
    const cleanups = [];
    let sample;
    let releaseWrite;
    const blocked = new Promise(resolve => { releaseWrite = resolve; });
    const { service } = await fixture({ after: fn => cleanups.push(fn) }, {
      keyboardSource: (_keys, emit) => {
        sample = (...keys) => emit(new Set(keys));
        return () => {};
      },
      isAppFocused: () => false,
      devices: { async request(cmd, payload) {
        commands.push([cmd, payload]);
        if (commands.length === 1) await blocked;
      } },
    });
    const settle = () => new Promise(resolve => setImmediate(resolve));
    try {
      await service.request('controller.setKeyboard', { enabled: true });
      sample();
      sample('h');
      await settle();
      sample('h');
      sample();
      sample('h');
      sample();
      const takeover = interrupt ? service.disableKeyboardForTakeover() : undefined;
      releaseWrite();
      await takeover;
      await settle();
      const afterTakeover = commands.length;
      if (interrupt) {
        sample('h');
        sample();
        await settle();
        assert.equal(commands.length, afterTakeover);
      }
      const reenabled = [];
      if (interrupt) {
        await service.request('controller.setKeyboard', { enabled: true });
        sample();
        sample('h');
        sample();
        await settle();
        reenabled.push(...commands.splice(afterTakeover));
        assert.equal(reenabled.length, 2);
      }
      gamepad.push({ interrupt, commands, afterTakeover, reenabled });
    } finally {
      for (const cleanup of cleanups) await cleanup();
    }
  }

  const { calculateIvs } = require(path.join(electron, 'desktop/iv-calculator.cjs'));
  const ivInputs = [
    { species: 25, level: 100, nature: null, stats: [195, 147, 100, 110, 120, 200], evs: [0, 0, 0, 0, 0, 0], characteristic: null },
    { species: 25, level: 50, nature: '爽朗', stats: [110, 62, 48, 64, 63, 156], evs: [3, 0, 0, 12, 1, 252] },
    { species: 25, nature: '勤奋', observations: [{ level: 50, stats: [95, 60, 45, 55, 55, 95] }], characteristic: '经常睡午觉', hiddenPower: '格斗' },
  ];
  const iv = [];
  for (const payload of ivInputs) {
    const calls = [];
    const rows = await calculateIvs({ async call(method, params) {
      calls.push([method, params]);
      return { baseStats: [35, 55, 40, 50, 50, 90], possible: false, ivs: [[], [], [], [], [], []] };
    } }, payload);
    iv.push({ input: payload, rows, calls });
  }
  const { createHuntSearch } = require(path.join(electron, 'desktop/src/hunt-search.cjs'));
  const requests = [];
  const search = createHuntSearch({ client: { async call(_method, payload) {
    requests.push(payload);
    return input.staticRows;
  } }, config: { target: { species: 387, groups: input.groups } },
  nativeConfig: { parameters: { max_advances: 9, reverse_lookup_window: 1 } }, profile: { version: 'BD' } });
  const filtered = await search({ seed: { pair: input.seed }, batchStart: 0 }, new AbortController().signal);
  const reverseInputs = [];
  const reverse = createHuntSearch({ client: { async call(_method, payload) {
    reverseInputs.push(payload);
    return [];
  } }, config: { target: { species: 144, groups: [] } },
  nativeConfig: { parameters: { reverse_lookup_window: 1 } }, profile: { version: 'SP' } });
  await reverse({ seed: { pair: input.seed }, reverse: { target: { raw_target_advances: 100 } } },
    new AbortController().signal);
  process.stdout.write(JSON.stringify({ tid, historyClear, gamepad, iv, filter: { requests, filtered }, reverseInputs }));
}

main().catch(error => { console.error(error); process.exitCode = 1; });
