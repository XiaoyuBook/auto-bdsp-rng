const { prepareFilter } = require('../static-jobs.cjs');
const { targets, natures, characteristics } = require('../static-data/pokefinder-bdsp.json');

const byId = new Map(targets.map(target => [target.speciesId, target]));
const byKey = new Map(targets.map(target => [target.speciesKey, target]));
const reverseGroups = [
  ['Articuno', 'Zapdos', 'Moltres'], ['Raikou', 'Entei', 'Suicune'],
  ['Regirock', 'Regice', 'Registeel'], ['Latias', 'Latios'],
];
const shiny = ['none', 'star', 'square'];
const genders = ['male', 'female', 'genderless'];
const hex = value => typeof value === 'string' ? value.toUpperCase().padStart(8, '0') : Number(value).toString(16).toUpperCase().padStart(8, '0');
const MAX_AUTOMATION_ROWS = 200_000;

function candidate(row, round, species, tags = []) {
  const resolvedSpecies = byKey.get(row.reverseSpecies)?.speciesId ?? species;
  const baseId = resolvedSpecies === species ? `${round}:${row.advances}` : `${round}:${resolvedSpecies}:${row.advances}`;
  const id = tags.includes('synced') ? `${baseId}:sync` : baseId;
  return {
    id, adv: row.advances, species: resolvedSpecies, shiny: shiny[row.shiny],
    nature: natures[row.nature], characteristic: characteristics[row.characteristic],
    ivs: row.ivs, ability: row.ability, gender: genders[row.gender], ec: hex(row.ec), pid: hex(row.pid),
    height: row.height, weight: row.weight, tags, matchedGroups: row.matchedGroups,
  };
}

function createHuntSearch({ client, config, nativeConfig, profile }) {
  const encounter = byId.get(config.target.species);
  if (!encounter) throw new Error('定点目标不存在。');
  const groupFilters = config.target.groups.map(prepareFilter);
  const settings = nativeConfig.parameters;
  return async function search({ seed, reverse, lead, nature }, signal) {
    signal.throwIfAborted();
    const [seed0, seed1] = seed.pair;
    const center = reverse?.target.raw_target_advances;
    const radius = settings.reverse_lookup_window ?? 500;
    const initial = reverse ? Math.max(0, center - radius) : 0;
    const end = reverse ? center + radius : settings.max_advances;
    const keys = reverse ? reverseGroups.find(group => group.includes(encounter.speciesKey)) ?? [encounter.speciesKey] : [encounter.speciesKey];
    const natureId = reverse ? natures.indexOf(reverse.nature) : nature;
    if (reverse) {
      ({ sync_nature: lead } = reverse.target.sync_source === 'sync' ? reverse.target : { sync_nature: settings.lead });
    }
    const selectedLead = lead ?? settings.lead ?? 255;
    const natureFilter = Number.isInteger(natureId) && natureId >= 0 ? { natures: natures.map((_name, i) => i === natureId) } : {};
    // A single group can narrow the native scan. Multiple groups are applied
    // together to each returned row so overlaps preserve all matching indices.
    const nativeFilter = !reverse && groupFilters.length === 1 ? groupFilters[0].native : {};
    if (natureFilter.natures && nativeFilter.natures && !nativeFilter.natures[natureId]) return [];
    const filter = { ...nativeFilter, ...natureFilter };
    const rows = [];
    for (const target of keys) {
      const version = byKey.get(target)?.version;
      if (version === 'BD' || version === 'SP') {
        if (version !== profile.version) continue;
      }
      for (let start = initial; start <= end; start += 4096) {
        signal.throwIfAborted();
        const batch = await client.call('static.generate', {
          seed0, seed1, target, profile, lead: selectedLead, filter, offset: 0,
          initialAdvances: start, maxAdvances: Math.min(4095, end - start),
        }, 30_000);
        signal.throwIfAborted();
        for (const row of batch) {
          if (reverse) rows.push({ ...row, reverseSpecies: target });
          else {
            const matchedGroups = groupFilters.flatMap((group, i) => group.matches(row) ? [i] : []);
            if (matchedGroups.length) rows.push({ ...row, matchedGroups });
          }
          if (rows.length > MAX_AUTOMATION_ROWS) throw new Error('自动定点候选超过 200,000 条。请缩小搜索范围或增加条件。');
        }
      }
    }
    return rows.sort((a, b) => a.advances - b.advances);
  };
}

module.exports = { candidate, createHuntSearch };
