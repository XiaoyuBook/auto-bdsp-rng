const { prepareFilter } = require('../static-jobs.cjs');
const { candidateRowId } = require('./candidate-archive.cjs');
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
const BATCH_SIZE = 4096;

function candidate(row, round, species, tags = []) {
  const resolvedSpecies = byKey.get(row.reverseSpecies)?.speciesId ?? species;
  const baseId = resolvedSpecies === species ? `${round}:${row.advances}` : `${round}:${resolvedSpecies}:${row.advances}`;
  const id = tags.includes('synced') ? `${baseId}:sync` : baseId;
  return {
    id, adv: row.advances, species: resolvedSpecies, shiny: shiny[row.shiny],
    nature: natures[row.nature], characteristic: characteristics[row.characteristic], characteristicId: row.characteristic,
    ivs: row.ivs, ability: row.ability, gender: genders[row.gender], ec: hex(row.ec), pid: hex(row.pid),
    height: row.height, weight: row.weight, tags, matchedGroups: row.matchedGroups,
  };
}

function createHuntSearch({ client, config, nativeConfig, profile }) {
  const encounter = byId.get(config.target.species);
  if (!encounter) throw new Error('定点目标不存在。');
  const groupFilters = config.target.groups.map(prepareFilter);
  const settings = nativeConfig.parameters;
  return async function search({ seed, reverse, lead, nature, batchStart, searchId }, signal, onBatch) {
    signal.throwIfAborted();
    const [seed0, seed1] = seed.pair;
    const center = reverse?.target.raw_target_advances;
    const radius = settings.reverse_lookup_window ?? 500;
    const initial = reverse ? Math.max(0, center - radius) : batchStart ?? 0;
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
    const paged = !reverse && batchStart !== undefined;
    if (natureFilter.natures && nativeFilter.natures && !nativeFilter.natures[natureId]) return paged ? { rows: [], next: null } : [];
    const filter = { ...nativeFilter, ...natureFilter };
    const rows = [];
    const source = selectedLead >= 0 && selectedLead < natures.length ? 'sync' : 'no_sync';
    if (paged && (!Number.isSafeInteger(batchStart) || batchStart < 0 || batchStart > end)) return { rows, next: null };
    for (const target of keys) {
      const version = byKey.get(target)?.version;
      if (version === 'BD' || version === 'SP') {
        if (version !== profile.version) continue;
      }
      for (let start = initial; start <= end; start += BATCH_SIZE) {
        signal.throwIfAborted();
        const batch = await client.call('static.generate', {
          seed0, seed1, target, profile, lead: selectedLead, filter, offset: 0,
          initialAdvances: start, maxAdvances: Math.min(BATCH_SIZE - 1, end - start),
        }, 30_000);
        signal.throwIfAborted();
        const matching = [];
        for (const row of batch) {
          if (reverse) matching.push({ ...row, reverseSpecies: target });
          else {
            const matchedGroups = [];
            for (let i = 0; i < groupFilters.length; i++) {
              if (groupFilters[i].matches(row)) matchedGroups.push(i);
            }
            if (matchedGroups.length) matching.push({ ...row, matchedGroups });
          }
        }
        let archiveStart;
        if (!reverse && matching.length) {
          const placement = onBatch?.(matching, source, { searchId });
          archiveStart = placement?.start;
          if (searchId !== undefined && Number.isSafeInteger(archiveStart)) {
            for (const [index, row] of matching.entries()) {
              row.snapshotRowId = candidateRowId({ adv: row.advances, pid: row.pid, ec: row.ec, species: encounter.speciesId,
                source: source === 'sync' ? 'sync' : 'normal' }, archiveStart + index, placement.snapshotId);
            }
          }
        }
        if (paged) return { rows: matching, next: start + BATCH_SIZE <= end ? start + BATCH_SIZE : null,
          ...(Number.isSafeInteger(archiveStart) && { archiveStart }) };
        for (const row of matching) rows.push(row);
      }
    }
    return paged ? { rows, next: null } : rows.sort((a, b) => a.advances - b.advances);
  };
}

module.exports = { candidate, createHuntSearch };
