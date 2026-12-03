'use strict';

const assert = require('node:assert/strict');
const test = require('node:test');
const { calculateIvs, listIvSpecies } = require('../iv-calculator.cjs');

const PIKACHU_BASE = [35, 55, 40, 50, 50, 90];
const DEFAULT = {
  species: 25,
  level: 100,
  nature: null,
  stats: [195, 147, 100, 110, 120, 200],
  evs: [0, 0, 0, 0, 0, 0],
};

function mockRuntime(baseStats = PIKACHU_BASE) {
  const calls = [];
  return {
    calls,
    async call(method, params) {
      calls.push([method, params]);
      return { baseStats, possible: false, ivs: [[], [], [], [], [], []] };
    },
  };
}

const ADAMANT_RANGES = [[15, 15], [19, 19], [15, 15], [18, 18], [15, 15], [15, 15]];

test('checks every unknown nature as a complete six-stat combination in game order', async () => {
  const client = mockRuntime();
  assert.deepEqual(await calculateIvs(client, DEFAULT), [
    { nature: '怕寂寞', ranges: [[15, 15], [19, 19], [27, 27], [5, 5], [15, 15], [15, 15]] },
    { nature: '固执', ranges: ADAMANT_RANGES },
    { nature: '顽皮', ranges: [[15, 15], [19, 19], [15, 15], [5, 5], [29, 29], [15, 15]] },
  ]);
  assert.deepEqual(client.calls, [['iv.calculate', {
    species: 25, nature: 255, entries: [{ level: 100, stats: DEFAULT.stats }],
  }]]);
});

test('uses the native nature ID and only returns the requested nature when possible', async () => {
  const client = mockRuntime();
  assert.deepEqual(await calculateIvs(client, { ...DEFAULT, nature: '固执' }), [
    { nature: '固执', ranges: ADAMANT_RANGES },
  ]);
  assert.deepEqual(client.calls, [['iv.calculate', {
    species: 25, nature: 3, entries: [{ level: 100, stats: DEFAULT.stats }],
  }]]);
  assert.deepEqual(await calculateIvs(client, { ...DEFAULT, nature: '内敛' }), []);
});

test('applies EVs before level and nature rounding, including exact IV bounds', async () => {
  const payload = {
    ...DEFAULT,
    level: 50,
    nature: '爽朗',
    stats: [110, 62, 48, 64, 63, 156],
    evs: [3, 0, 0, 12, 1, 252],
  };
  assert.deepEqual(await calculateIvs(mockRuntime(), payload), [
    { nature: '爽朗', ranges: [[30, 31], [4, 5], [6, 7], [31, 31], [16, 17], [31, 31]] },
  ]);
});

test('handles nonzero EVs and a Nature-lowered stat with two possible IVs', async () => {
  const payload = {
    ...DEFAULT,
    nature: '固执',
    stats: [181, 229, 105, 108, 123, 264],
    evs: [4, 252, 0, 3, 0, 251],
  };
  const expected = [
    { nature: '固执', ranges: [[0, 0], [31, 31], [20, 20], [15, 16], [18, 18], [17, 17]] },
  ];
  assert.deepEqual(await calculateIvs(mockRuntime(), payload), expected);
  assert.deepEqual(await calculateIvs(mockRuntime(), { ...payload, nature: null }), expected);
});

test('returns all five neutral natures when no nature-modified stats fit', async () => {
  const client = mockRuntime([120, 120, 120, 120, 120, 120]);
  const result = await calculateIvs(client, { ...DEFAULT, species: 493, stats: [365, 260, 260, 260, 260, 260] });
  assert.deepEqual(result.map(({ nature }) => nature), ['勤奋', '坦率', '认真', '害羞', '浮躁']);
  for (const { ranges } of result) assert.deepEqual(ranges, Array(6).fill([15, 15]));
});

test('requires 1 HP for Shedinja and leaves its HP IV unconstrained', async () => {
  const client = mockRuntime([1, 90, 45, 30, 30, 40]);
  const payload = {
    ...DEFAULT,
    species: 292,
    nature: '勤奋',
    stats: [1, 200, 110, 80, 80, 100],
    evs: [252, 0, 0, 0, 0, 0],
  };
  assert.deepEqual(await calculateIvs(client, payload), [
    { nature: '勤奋', ranges: [[0, 31], ...Array(5).fill([15, 15])] },
  ]);
  assert.deepEqual(await calculateIvs(client, { ...payload, stats: [2, 200, 110, 80, 80, 100] }), []);
});

test('rejects invalid values before contacting native runtime', async () => {
  const client = mockRuntime();
  for (const patch of [
    { species: 0 }, { species: 494 }, { species: 25.5 }, { level: 0 }, { level: 101 }, { level: '50' },
    { nature: 'Adamant' }, { nature: undefined }, { stats: DEFAULT.stats.slice(1) },
    { stats: [0, 1, 1, 1, 1, 1] }, { stats: [10000, 1, 1, 1, 1, 1] }, { stats: Array(6) },
    { evs: [0, 0, 0, 0, 0] }, { evs: [253, 0, 0, 0, 0, 0] }, { evs: [-1, 0, 0, 0, 0, 0] },
    { evs: [252, 252, 7, 0, 0, 0] }, { evs: [0.1, 0, 0, 0, 0, 0] },
  ]) {
    await assert.rejects(calculateIvs(client, { ...DEFAULT, ...patch }), { code: 'INVALID_ARGUMENT' });
  }
  assert.deepEqual(client.calls, []);
});

test('propagates native errors and rejects missing or malformed native base stats', async () => {
  const nativeError = Object.assign(new Error('runtime disconnected'), { code: 'RUNTIME_DOWN' });
  await assert.rejects(calculateIvs({ call: async () => { throw nativeError; } }, DEFAULT), (error) => error === nativeError);
  await assert.rejects(calculateIvs({ call: async () => ({ possible: false }) }, DEFAULT), { code: 'RUNTIME_PROTOCOL_ERROR' });
  await assert.rejects(calculateIvs(mockRuntime([0, 55, 40, 50, 50, 90]), DEFAULT), { code: 'RUNTIME_PROTOCOL_ERROR' });
});


const PIKACHU_OBSERVATION = { level: 50, stats: [95, 60, 45, 55, 55, 95] };
const PIKACHU = { species: 25, nature: '勤奋', observations: [PIKACHU_OBSERVATION] };

test('offline catalog includes all 493 form-0 BDSP species and Pikachu IVs and next levels', async () => {
  const catalog = listIvSpecies();
  assert.equal(catalog.length, 493);
  assert.deepEqual(catalog.map(row => row.id), Array.from({ length: 493 }, (_, i) => i + 1));
  assert.deepEqual(catalog[24], { id: 25, name: '皮卡丘' });
  assert.deepEqual(catalog[492], { id: 493, name: '阿尔宙斯' });
  assert.deepEqual(await calculateIvs(null, PIKACHU), [{
    nature: '勤奋', ranges: Array(6).fill([0, 1]), values: Array(6).fill([0, 1]),
    nextLevels: [51, 55, 51, 100, 100, 51],
  }]);
  assert.ok((await calculateIvs(null, { ...PIKACHU, nature: null })).some(result => result.nature === '勤奋'));
  assert.deepEqual(await calculateIvs(null, { ...PIKACHU, observations: [
    PIKACHU_OBSERVATION, { level: 51, stats: [97, 61, 45, 56, 56, 97] },
  ] }), [{
    nature: '勤奋', ranges: [[1, 1], [0, 1], [0, 0], [0, 1], [0, 1], [1, 1]],
    values: [[1], [0, 1], [0], [0, 1], [0, 1], [1]], nextLevels: [null, 55, null, 100, 100, null],
  }]);
});

test('characteristic and Hidden Power constrain the same IV tuple before projecting', async () => {
  const [fight] = await calculateIvs(null, { ...PIKACHU, characteristic: '经常睡午觉', hiddenPower: '格斗' });
  assert.deepEqual(fight.values, [[1], [0, 1], [0], [0], [0], [0]]);
  const [dark] = await calculateIvs(null, { ...PIKACHU, characteristic: 1, hiddenPower: 15 });
  assert.deepEqual(dark.values, Array(6).fill([1]));
  assert.deepEqual(await calculateIvs(null, { ...PIKACHU, characteristic: 0, hiddenPower: 15 }), []);
});
