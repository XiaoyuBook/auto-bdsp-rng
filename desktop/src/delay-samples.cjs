const { mkdir, readFile, rename, rm, writeFile } = require('node:fs/promises');
const path = require('node:path');
const { randomUUID } = require('node:crypto');

function classifyDelaySamples(config, samples) {
  let remaining = config.strategy === 'last' ? 1 : config.window_size;
  const allowAmbiguous = config.strategy !== 'last' && config.multi_candidate_policy === 'weighted';
  const statuses = new Array(samples.length);
  for (let i = samples.length - 1; i >= 0; i--) {
    const { candidates, excluded } = samples[i];
    if (excluded) statuses[i] = 'excluded';
    else if (!candidates.length) statuses[i] = 'empty';
    else if (config.strategy === 'fixed') statuses[i] = 'fixed_strategy';
    else if (candidates.length > 1 && !allowAmbiguous) statuses[i] = 'ambiguous';
    else if (remaining > 0) { statuses[i] = 'used'; remaining--; }
    else statuses[i] = 'outside_window';
  }
  return statuses;
}

function delayWindow(config, samples) {
  const statuses = classifyDelaySamples(config, samples);
  return samples.filter((_sample, index) => statuses[index] === 'used');
}

function createDelaySamples(directory, { now = Date.now } = {}) {
  const speciesDirectory = path.join(directory, 'delay-samples');
  const legacyFile = path.join(directory, 'delay-samples.json');
  let pending = Promise.resolve();

  function filename(species) {
    if (!Number.isSafeInteger(species) || species < 1 || species > 493) throw new Error('Delay 物种无效。');
    return path.join(speciesDirectory, `${species}.json`);
  }

  async function read(file) {
    try { return JSON.parse(await readFile(file, 'utf8')); }
    catch (error) { if (error.code === 'ENOENT') return undefined; throw error; }
  }

  async function readSpecies(species) {
    return await read(filename(species)) ?? (await read(legacyFile))?.[species] ?? [];
  }

  function update(species, change) {
    const file = filename(species);
    const operation = pending.then(async () => {
      const samples = await readSpecies(species);
      const next = change(samples);
      await mkdir(speciesDirectory, { recursive: true });
      const tmp = `${file}.${randomUUID()}.tmp`;
      try {
        await writeFile(tmp, JSON.stringify(next), { encoding: 'utf8', flag: 'wx' });
        await rename(tmp, file);
      } finally { await rm(tmp, { force: true }); }
      return { ok: true };
    });
    pending = operation.catch(() => {});
    return operation;
  }

  async function drainDelaySamples() {
    let observed;
    do {
      observed = pending;
      await observed;
    } while (observed !== pending);
  }

  return {
    drainDelaySamples,
    async loadDelay(species) {
      await pending;
      return readSpecies(species);
    },
    saveDelay(species, values) {
      if (!Array.isArray(values)) throw new Error('Delay 样本无效。');
      const candidates = [...new Set(values.filter(value => Number.isSafeInteger(value) && value >= 0))].sort((a, b) => a - b);
      if (!candidates.length) return;
      return update(species, samples => [...samples, {
        candidates, round_number: (samples.at(-1)?.round_number ?? 0) + 1,
        observed_at: new Date(now()).toISOString(), excluded: false,
      }]);
    },
    setDelaySampleExcluded(species, round, excluded) {
      if (!Number.isSafeInteger(round) || round < 1 || typeof excluded !== 'boolean') throw new Error('Delay 样本轮次或状态无效。');
      return update(species, samples => {
        const index = samples.findIndex(sample => sample.round_number === round);
        if (index < 0) throw new Error('Delay 样本不存在。');
        samples[index] = { ...samples[index], excluded };
        return samples;
      });
    },
    clearDelaySamples(species) {
      return update(species, () => []);
    },
  };
}

module.exports = { createDelaySamples, classifyDelaySamples, delayWindow };
