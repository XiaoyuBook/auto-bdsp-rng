'use strict';

const { natures: NATURES, characteristics: CHARACTERISTICS } = require('./static-data/pokefinder-bdsp.json');
const { species: BDSP_SPECIES } = require('./src/iv-species-bdsp.json');
const POWERS = ['格斗', '飞行', '毒', '地面', '岩石', '虫', '幽灵', '钢', '火', '水', '草', '电', '超能力', '冰', '龙', '恶'];
// Public stat order is HP, Attack, Defense, Sp. Attack, Sp. Defense, Speed.
const NATURE_STAT_INDICES = [1, 2, 5, 3, 4];
const CHARACTERISTIC_STAT_INDICES = [0, 1, 2, 5, 3, 4];
const POWER_WEIGHTS = [1, 2, 4, 16, 32, 8];
const ZERO_EVS = [0, 0, 0, 0, 0, 0];
const IVS = Array.from({ length: 32 }, (_, i) => i);

function listIvSpecies() {
  return BDSP_SPECIES.map(([name], i) => ({ id: i + 1, name }));
}

function integerInRange(value, min, max) {
  return Number.isInteger(value) && value >= min && value <= max;
}

function sixIntegersInRange(values, min, max) {
  return Array.isArray(values) && values.length === 6 && Array.from(values).every(value => integerInRange(value, min, max));
}

function invalidArgument(message) {
  return Object.assign(new TypeError(message), { code: 'INVALID_ARGUMENT' });
}

function statValue(species, stat, base, iv, level, evPoints, modifier) {
  if (species === 292 && stat === 0) return 1;
  const scaled = Math.floor(((2 * base + iv + evPoints) * level) / 100);
  return stat === 0 ? scaled + level + 10 : Math.floor(((scaled + 5) * modifier) / 100);
}

function optionalIndex(value, names, label) {
  if (value === undefined || value === null || value === '') return -1;
  if (integerInRange(value, 0, names.length - 1)) return value;
  const index = names.indexOf(value);
  if (index === -1) throw invalidArgument(`${label}无效`);
  return index;
}

function observation({ level, stats, evs } = {}) {
  if (!integerInRange(level, 1, 100)) throw invalidArgument('等级必须为 1–100 的整数');
  if (!sixIntegersInRange(stats, 1, 9999)) throw invalidArgument('六项能力值必须为 1–9999 的整数');
  if (!sixIntegersInRange(evs, 0, 252)) throw invalidArgument('六项努力值必须为 0–252 的整数');
  if (evs.reduce((sum, ev) => sum + ev, 0) > 510) throw invalidArgument('努力值总和不能超过 510');
  return { level, stats, evPoints: evs.map(ev => Math.floor(ev / 4)) };
}

function possibleValues(values, characteristic, hiddenPower) {
  if (values.some(stat => !stat.length)) return undefined;
  if (characteristic === -1 && hiddenPower === -1) return values;
  const bestStat = characteristic === -1 ? -1 : CHARACTERISTIC_STAT_INDICES[Math.floor(characteristic / 5)];
  const maxima = bestStat === -1 ? [31] : values[bestStat].filter(iv => iv % 5 === characteristic % 5);
  const patterns = hiddenPower === -1 ? [0] : Array.from({ length: 64 }, (_, i) => i)
    .filter(pattern => Math.floor(pattern * 15 / 63) === hiddenPower);
  const union = Array.from({ length: 6 }, () => new Set());
  // With EC unknown, a characteristic may name any tied stat at the highest IV.
  // Match its maximum and the Hidden Power parities jointly before projecting each stat.
  for (const maximum of maxima) {
    for (const pattern of patterns) {
      const eligible = values.map((statValues, stat) => statValues.filter(iv =>
        (stat === bestStat ? iv === maximum : iv <= maximum) &&
        (hiddenPower === -1 || (iv % 2) === Number(Boolean(pattern & POWER_WEIGHTS[stat])))));
      if (eligible.some(stat => !stat.length)) continue;
      eligible.forEach((statValues, stat) => statValues.forEach(iv => union[stat].add(iv)));
    }
  }
  return union[0].size ? union.map(values => [...values].sort((a, b) => a - b)) : undefined;
}

function nextDiscriminationLevel(values, latest, statAt, stat) {
  if (values.length < 2) return null;
  for (let level = latest.level + 1; level <= 100; level++) {
    if (statAt(stat, values[0], level, latest.evPoints[stat]) !== statAt(stat, values.at(-1), level, latest.evPoints[stat])) {
      return level;
    }
  }
  return null;
}

async function calculateIvs(client, payload) {
  const { species, nature, level, stats, evs, observations, characteristic, hiddenPower } = payload ?? {};
  if (!integerInRange(species, 1, BDSP_SPECIES.length)) throw invalidArgument('宝可梦图鉴编号必须为 1–493 的整数');
  const natureIndex = NATURES.indexOf(nature);
  if (nature !== null && natureIndex === -1) throw invalidArgument('性格必须是有效的中文性格名称或 null');
  const charIndex = optionalIndex(characteristic, CHARACTERISTICS, '个性');
  const powerIndex = optionalIndex(hiddenPower, POWERS, '觉醒力量');
  const extended = observations !== undefined || charIndex !== -1 || powerIndex !== -1;
  if (observations !== undefined && (!Array.isArray(observations) || observations.length < 1 || observations.length > 100)) {
    throw invalidArgument('能力值观测需要 1–100 组');
  }
  const entries = observations === undefined ? [observation({ level, stats, evs })] : Array.from(observations, entry => {
    if (!entry || typeof entry !== 'object') throw invalidArgument('能力值观测无效');
    return observation({ ...entry, evs: entry.evs ?? evs ?? ZERO_EVS });
  });

  // All BDSP form-0 base stats are bundled for the desktop's offline calculator.
  // The injectable native provider remains supported by existing callers.
  let baseStats = BDSP_SPECIES[species - 1].slice(1);
  if (client) {
    const native = await client.call('iv.calculate', {
      species, nature: nature === null ? 255 : natureIndex,
      entries: entries.map(({ level, stats }) => ({ level, stats })),
    });
    baseStats = native?.baseStats;
    if (!sixIntegersInRange(baseStats, 1, 255)) {
      throw Object.assign(new Error('原生个体值计算返回了无效的种族值'), { code: 'RUNTIME_PROTOCOL_ERROR' });
    }
  }

  const latest = entries.reduce((best, entry) => entry.level >= best.level ? entry : best);
  const candidates = nature === null ? NATURES : [nature];
  const results = [];
  for (const candidate of candidates) {
    const index = nature === null ? NATURES.indexOf(candidate) : natureIndex;
    const increased = NATURE_STAT_INDICES[Math.floor(index / 5)];
    const decreased = NATURE_STAT_INDICES[index % 5];
    const modifiers = baseStats.map((_, stat) => {
      if (increased === decreased) return 100;
      if (stat === increased) return 110;
      if (stat === decreased) return 90;
      return 100;
    });
    const statAt = (stat, iv, lvl, evPoints) => statValue(species, stat, baseStats[stat], iv, lvl, evPoints, modifiers[stat]);
    const compatible = baseStats.map((_, stat) => IVS.filter(iv =>
      entries.every(entry => statAt(stat, iv, entry.level, entry.evPoints[stat]) === entry.stats[stat])));
    const values = possibleValues(compatible, charIndex, powerIndex);
    if (!values) continue;
    const ranges = values.map(stat => [stat[0], stat.at(-1)]);
    results.push({ nature: candidate, ranges, ...(extended && {
      values, nextLevels: values.map((stat, index) => nextDiscriminationLevel(stat, latest, statAt, index)),
    }) });
  }
  return results;
}

module.exports = { calculateIvs, listIvSpecies };
