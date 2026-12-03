'use strict';

// Standard nature IDs used by PokeFinder and frontend/src/data/game.ts.
const NATURES = [
  '勤奋', '怕寂寞', '勇敢', '固执', '顽皮', '大胆', '坦率', '悠闲', '淘气', '乐天',
  '胆小', '急躁', '认真', '爽朗', '天真', '内敛', '慢吞吞', '冷静', '害羞', '马虎',
  '温和', '温顺', '自大', '慎重', '浮躁',
];
// Nature axes are Attack, Defense, Speed, Sp. Attack, Sp. Defense.
// Map them to the contract's HP, Attack, Defense, Sp. Attack, Sp. Defense, Speed order.
const NATURE_STAT_INDICES = [1, 2, 5, 3, 4];
const SHEDINJA = 292;

function integerInRange(value, min, max) {
  return Number.isInteger(value) && value >= min && value <= max;
}

function sixIntegersInRange(values, min, max) {
  if (!Array.isArray(values) || values.length !== 6) return false;
  for (const value of values) {
    if (!integerInRange(value, min, max)) return false;
  }
  return true;
}

function invalidArgument(message) {
  return Object.assign(new TypeError(message), { code: 'INVALID_ARGUMENT' });
}

function findRange(species, stat, observed, base, level, evPoints, modifier) {
  if (species === SHEDINJA && stat === 0) return observed === 1 ? [0, 31] : null;

  let range = null;
  for (let iv = 0; iv <= 31; iv++) {
    const scaled = Math.floor(((2 * base + iv + evPoints) * level) / 100);
    const value = stat === 0 ? scaled + level + 10 : Math.floor(((scaled + 5) * modifier) / 100);
    if (value === observed) {
      if (range) range[1] = iv;
      else range = [iv, iv];
    }
  }
  return range;
}

async function calculateIvs(client, payload) {
  const { species, level, nature, stats, evs } = payload ?? {};
  if (!integerInRange(species, 1, 493)) throw invalidArgument('宝可梦图鉴编号必须为 1–493 的整数');
  if (!integerInRange(level, 1, 100)) throw invalidArgument('等级必须为 1–100 的整数');
  if (!sixIntegersInRange(stats, 1, 9999)) throw invalidArgument('六项能力值必须为 1–9999 的整数');
  if (!sixIntegersInRange(evs, 0, 252)) throw invalidArgument('六项努力值必须为 0–252 的整数');
  if (evs.reduce((sum, ev) => sum + ev, 0) > 510) throw invalidArgument('努力值总和不能超过 510');
  const natureIndex = NATURES.indexOf(nature);
  if (nature !== null && natureIndex === -1) throw invalidArgument('性格必须是有效的中文性格名称或 null');

  // The native calculator supplies form-0 BDSP base stats even when its zero-EV
  // result is impossible. This contract adds EVs and requires a row per valid nature.
  const native = await client.call('iv.calculate', {
    species,
    nature: nature === null ? 255 : natureIndex,
    entries: [{ level, stats }],
  });
  const baseStats = native?.baseStats;
  if (!sixIntegersInRange(baseStats, 1, 255)) {
    throw Object.assign(new Error('原生个体值计算返回了无效的种族值'), { code: 'RUNTIME_PROTOCOL_ERROR' });
  }

  const evPoints = evs.map((ev) => Math.floor(ev / 4));
  const candidates = nature === null ? NATURES : [nature];
  const results = [];
  for (const candidate of candidates) {
    const index = nature === null ? NATURES.indexOf(candidate) : natureIndex;
    const increased = NATURE_STAT_INDICES[Math.floor(index / 5)];
    const decreased = NATURE_STAT_INDICES[index % 5];
    const ranges = [];
    for (let stat = 0; stat < 6; stat++) {
      let modifier = 100;
      if (increased !== decreased) {
        if (stat === increased) modifier = 110;
        if (stat === decreased) modifier = 90;
      }
      const range = findRange(species, stat, stats[stat], baseStats[stat], level, evPoints[stat], modifier);
      if (!range) break;
      ranges.push(range);
    }
    if (ranges.length === 6) results.push({ nature: candidate, ranges });
  }
  return results;
}

module.exports = { calculateIvs };
