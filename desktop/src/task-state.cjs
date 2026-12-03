const { mkdir, readFile, writeFile, rename, rm } = require('node:fs/promises');
const path = require('node:path');
const { randomUUID } = require('node:crypto');

function jsonState(directory, file) {
  const filename = path.join(directory, file);
  let queue = Promise.resolve();
  async function read() {
    await queue;
    try { return JSON.parse(await readFile(filename, 'utf8')); }
    catch (error) { if (error.code === 'ENOENT') return undefined; throw error; }
  }
  function write(value) {
    const text = JSON.stringify(value, null, 2);
    if (!text || Buffer.byteLength(text) > 4 * 1024 * 1024) throw new Error('任务配置无效或文件过大。');
    const pending = queue.then(async () => {
      await mkdir(directory, { recursive: true });
      const tmp = `${filename}.${randomUUID()}.tmp`;
      try {
        await writeFile(tmp, text, { encoding: 'utf8', flag: 'wx' });
        await rename(tmp, filename);
      } finally { await rm(tmp, { force: true }); }
    });
    queue = pending.catch(() => {});
    return pending;
  }
  return { read, write };
}

function createDelaySamples(directory) {
  const storage = jsonState(directory, 'delay-samples.json');
  let pending = Promise.resolve();
  return {
    async loadDelay(species) {
      await pending;
      return (await storage.read())?.[species] ?? [];
    },
    saveDelay(species, values) {
      const candidates = [...new Set(values.filter(value => Number.isSafeInteger(value) && value >= 0))].sort((a, b) => a - b);
      if (!candidates.length) return;
      const operation = pending.then(async () => {
        const all = await storage.read() ?? {};
        const previous = all[species] ?? [];
        const round_number = (previous.at(-1)?.round_number ?? 0) + 1;
        all[species] = [...previous.slice(-199), { candidates, round_number, observed_at: new Date().toISOString(), excluded: false }];
        await storage.write(all);
      });
      pending = operation.catch(() => {});
      return operation;
    },
  };
}
module.exports = { jsonState, createDelaySamples };
