// Run against Vite: node frontend/scripts/verify-tid-static-iv.mjs http://127.0.0.1:5173/
import assert from 'node:assert/strict';
import { createRequire } from 'node:module';
import { mkdtemp, readFile, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { chromium } from 'playwright-core';

const require = createRequire(import.meta.url);
const { createTidService } = require('../../desktop/src/tid-service.cjs');
const { createStaticJobs } = require('../../desktop/static-jobs.cjs');
const { calculateIvs, listIvSpecies } = require('../../desktop/iv-calculator.cjs');
const base = process.argv[2] ?? 'http://127.0.0.1:5173/';
const edge = process.env.EDGE ?? 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe';
const seed = { seed0: '1234567887654321', seed1: '8765432112345678' };
const accepted = { ...seed, mode: 'tid', adv: 0, measuredAt: Date.now() - 5_000 };
const calls = [];
const events = [];
const directory = await mkdtemp(join(tmpdir(), 'bdsp-tid-ui-'));
const exportPath = join(directory, 'ids.csv');
let cancelExport = false;
let storedConfig;
let clipboard = '';
const createTid = () => createTidService({
  emit: (event) => events.push(event),
  loadConfig: () => storedConfig,
  persistConfig: (config) => { storedConfig = config; },
  checkVideo: () => false,
  checkEasyCon: () => false,
  getSeedConfig: () => null,
  getScript: () => null,
  writeClipboard: (text) => { clipboard = text; },
  showSaveDialog: async () => cancelExport ? { canceled: true } : { canceled: false, filePath: exportPath },
});
let tid = createTid();
const staticJobs = createStaticJobs({
  emit: (event) => events.push(event),
  writeClipboard: (text) => { clipboard = text; },
  createClient: () => ({
    async call(_, { initialAdvances, maxAdvances }) {
      return Array.from({ length: maxAdvances + 1 }, (_, index) => ({
        advances: initialAdvances + index, ec: '12345678', pid: '87654321', shiny: 0,
        ivs: [4, 23, 15, 30, 19, 26], stats: [20, 12, 12, 11, 12, 8],
        characteristic: 20, height: 124, weight: 99, nature: 0, ability: 0, gender: 0,
      }));
    },
    terminate() {},
    async close() {},
  }),
});
const browser = await chromium.launch({ executablePath: edge });
try {
  const page = await browser.newPage({ viewport: { width: 1150, height: 900 } });
  const errors = [];
  page.on('pageerror', (error) => { errors.push(error.message); console.error(error); });
  await page.exposeFunction('requestFixture', async (command, payload) => {
    calls.push({ command, payload });
    if (command.startsWith('tid.')) return tid.request(command, payload);
    switch (command) {
      case 'capture.state': return { accepted, live: false };
      case 'prefs.get': return { monitorCollapsed: true, zoomFactor: 1 };
      case 'config.listSeed':
      case 'ocr.regions':
      case 'scripts.list': return [];
      case 'static.generate': return staticJobs.generate(payload);
      case 'static.page': return staticJobs.page(payload);
      case 'static.copy': return staticJobs.copy(payload);
      case 'static.presets': return staticJobs.getPresets();
      case 'static.savePreset': return staticJobs.savePreset(payload);
      case 'static.deletePreset': return staticJobs.deletePreset(payload);
      case 'iv.species': return listIvSpecies();
      case 'iv.calc': return calculateIvs(null, payload);
      default: return {};
    }
  });
  await page.exposeFunction('pollEvents', () => events.splice(0));
  await page.addInitScript(() => {
    window.desktop = {
      request: (command, payload) => window.requestFixture(command, payload),
      subscribe(listener) {
        listener({ type: 'hello', sample: false, version: 'fixture' });
        const timer = setInterval(async () => {
          for (const event of await window.pollEvents()) listener(event);
        }, 40);
        return () => clearInterval(timer);
      },
    };
  });
  const navigate = (name) => page.locator(`[data-nav="${name}"]`).click();
  const button = (name) => page.getByRole('button', { name, exact: true });
  const fill = async (locator, value) => { await locator.fill(String(value)); await locator.press('Enter'); };
  const last = (command) => calls.findLast((call) => call.command === command)?.payload;
  const tidRow = (adv) => page.getByTestId('tid-table').locator(`tr[data-adv="${adv}"]`);
  const staticRow = (index) => page.getByTestId('static-table').locator(`tr[data-i="${index}"]`);

  await page.goto(base);
  await navigate('tid');
  await fill(page.getByTestId('tid-input'), '000007');
  await navigate('ocr');
  await navigate('tid');
  await page.getByTestId('tid-pool').getByText('000007').waitFor();
  await fill(page.getByLabel('搜索范围', { exact: true }), 0);
  await fill(page.getByLabel('delay', { exact: true }), 1_000_000_000);
  await page.getByTestId('tid-save').click();
  await page.getByText('已保存 TID 配置', { exact: true }).waitFor();
  assert.deepEqual(storedConfig.targets, [7]);
  assert.equal(storedConfig.range, 0);
  assert.equal(storedConfig.delay, 1_000_000_000);
  await tid.close();
  tid = createTid();
  await page.reload();
  await navigate('tid');
  await page.getByTestId('tid-pool').getByText('000007').waitFor();
  assert.equal(await page.getByLabel('delay', { exact: true }).inputValue(), '1000000000');

  const targetTable = await tid.request('tid.table.generate', { ...seed, range: 204 });
  const { rows: [target] } = await tid.request('tid.rows', { tableId: targetTable.tableId, offset: 204, limit: 1 });
  const display = String(target.display).padStart(6, '0');
  await fill(page.getByTestId('tid-input'), display);
  await page.getByRole('tab', { name: '独立 ID 表', exact: true }).click();
  await page.getByTestId('tid-table-seed0').fill(seed.seed0);
  await page.getByTestId('tid-table-seed1').fill(seed.seed1);
  await page.getByTestId('tid-table-generate').click();
  await tidRow(0).waitFor();
  assert.equal(await tidRow(0).locator('td').nth(6).innerText(), '—');
  await button('末页').click();
  await tidRow(204).waitFor();
  assert.equal(await page.getByTestId('tid-table').locator('tbody tr[data-adv]').count(), 5);
  await button('首页').click();
  await tidRow(0).waitFor();
  await page.getByLabel('查找 ID 表前缀').fill(display);
  await button('查找').click();
  await tidRow(204).waitFor();
  assert.equal(await tidRow(204).getAttribute('aria-selected'), 'true');
  await page.getByTestId('tid-table').getByRole('button', { name: /Adv/ }).click();
  await tidRow(204).waitFor();
  assert.equal(await page.getByTestId('tid-table').locator('tbody tr').first().getAttribute('data-adv'), '204');
  await button('定位目标').click();
  await tidRow(204).waitFor();
  await button('复制选中').click();
  await page.getByText('已复制 1 条 ID 数据', { exact: true }).waitFor();
  assert.equal(clipboard.split(/\r?\n/)[1].split('\t')[4], display);
  await page.getByRole('tab', { name: /仅目标/ }).click();
  await button('复制全部').click();
  await page.getByText('已复制 205 条 ID 数据', { exact: true }).waitFor();
  const idLines = clipboard.trimEnd().split(/\r?\n/);
  assert.equal(idLines.length, 206);
  assert.equal(idLines[0].split('\t').length, 7);
  assert.equal(idLines[1].split('\t')[0], '0');
  assert.equal(idLines[205].split('\t')[0], '204');
  const exportButton = page.getByTestId('tid-rows').getByRole('button', { name: '导出全部 CSV', exact: true });
  await exportButton.click();
  await page.getByText('已导出 205 条 ID 数据', { exact: true }).waitFor();
  assert.equal(last('tid.table.export').adv, undefined);
  const csv = await readFile(exportPath, 'utf8');
  const csvLines = csv.replace(/^\ufeff/, '').trimEnd().split(/\r?\n/);
  assert.deepEqual(csvLines, idLines.map((line) => line.replaceAll('\t', ',')));
  cancelExport = true;
  await exportButton.click();
  await page.getByTestId('tid-rows').getByText('取消复制或导出').waitFor({ state: 'hidden' });
  assert.equal(await readFile(exportPath, 'utf8'), csv);
  assert.deepEqual(clipboard.trimEnd().split(/\r?\n/), idLines);

  await navigate('capture');
  await button('打开 ID 表').click();
  await tidRow(0).locator('td').nth(6).getByText(/^\d{4}\.\d{2}\.\d{2}/).waitFor();
  assert.equal(last('tid.table.generate').measuredAt, accepted.measuredAt);

  await navigate('static');
  await page.getByTestId('seed0').fill(seed.seed0);
  await page.getByTestId('seed1').fill(seed.seed1);
  await fill(page.getByLabel('追加帧数'), 204);
  await button('保存筛选方案').click();
  await page.getByRole('dialog').getByLabel('方案名称').fill('定点 205');
  await button('保存方案').click();
  await page.getByText('已保存筛选方案「定点 205」').waitFor();
  await button('载入方案').click();
  await page.getByTestId('generate').click();
  await staticRow(0).waitFor();
  await button('末页').click();
  await staticRow(204).waitFor();
  assert.equal(await page.getByTestId('static-table').locator('tbody tr').count(), 5);
  assert.match(await staticRow(204).innerText(), /20 \/ 12 \/ 12 \/ 11 \/ 12 \/ 8/);
  await staticRow(204).click();
  await button('复制选中').click();
  await page.getByText('已复制 1 条候选', { exact: true }).waitFor();
  assert.equal(last('static.copy').adv, 204);
  await button('复制全部').click();
  await page.getByText('已复制 205 条候选', { exact: true }).waitFor();
  assert.equal(last('static.copy').adv, undefined);

  await navigate('iv');
  await page.waitForFunction(() => document.querySelector('[data-testid=iv-species]')?.value);
  await fill(page.getByTestId('iv-species'), '#25');
  assert.equal(await page.getByTestId('iv-species').inputValue(), '皮卡丘');
  await fill(page.getByTestId('iv-nature'), '勤奋');
  await fill(page.getByLabel('观测 1 等级'), 50);
  for (const [index, label] of ['HP', '攻击', '防御', '特攻', '特防', '速度'].entries()) {
    await fill(page.getByLabel(`观测 1 ${label} 能力值`), [95, 60, 45, 55, 55, 95][index]);
  }
  await page.getByTestId('iv-calculate').click();
  const result = page.getByTestId('iv-result').locator('tbody tr');
  await result.waitFor();
  assert.equal((await result.innerText()).match(/0–1/g)?.length, 6);
  assert.match(await result.innerText(), /鉴别 Lv\./);
  await button('添加等级观测').click();
  await page.getByLabel('观测 2 等级').waitFor();
  assert.deepEqual(errors, []);
  console.log('PASS TID draft/save/handoff, 205-row tables, static presets/stats, full IV catalog and Pikachu fixture');
} finally {
  await browser.close();
  await tid.close();
  await staticJobs.close();
  await rm(directory, { recursive: true, force: true });
}
