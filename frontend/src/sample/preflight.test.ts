import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { BackendEvent, PreflightResult } from '../contract/types';
import * as format from '../lib/format';
import { OCR_METHOD } from '../lib/labels';
import { missingRequired } from '../store';
import { SampleBackend } from './backend';

beforeEach(() => {
  // 测试环境没有样例帧，走图片加载失败的就绪路径，配置和标签列表仍可正常读取。
  vi.stubGlobal('Image', class {
    onerror?: () => void;
    set src(_url: string) { this.onerror?.(); }
  });
  vi.useFakeTimers();
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

const rows = (result: PreflightResult) => Array.isArray(result) ? result : result.items;

it('SPEC-15：重连清理样例单槽，旧来源迟到释放不影响新抓拍和静帧重拍', async () => {
  const backend = new SampleBackend();
  const old = await backend.request('devices.captureSnapshot', { sourceId: 'sample-0' });
  await backend.request('devices.reconnectVideo', {});
  expect(backend['snapshot']).toBeUndefined();
  await vi.advanceTimersToNextTimerAsync();
  await expect(backend.request('devices.captureSnapshot', { sourceId: old.sourceId })).rejects.toThrow('FRAME_EXPIRED');
  const fresh = await backend.request('devices.captureSnapshot', {});
  expect(fresh.sourceId).not.toBe(old.sourceId);
  await backend.request('devices.releaseSnapshot', { sourceId: old.sourceId!, frameId: old.frameId });
  expect(backend['snapshot']).toEqual(fresh);
  await backend.request('devices.releaseSnapshot', { sourceId: fresh.sourceId!, frameId: String(fresh.frameId) });
  expect(backend['snapshot']).toBeUndefined();
  expect(await backend.request('devices.captureSnapshot', {})).toMatchObject({ sourceId: fresh.sourceId, frameId: fresh.frameId });
  await backend.request('devices.disconnectVideo', {});
  expect(backend['snapshot']).toBeUndefined();
  await expect(backend.request('devices.captureSnapshot', {})).rejects.toThrow('FRAME_EXPIRED');
});

// SPEC-02/05/09/19/32：版本、同步、过场等待与判闪准入交给桌面检查，样例仍能演示选择和补齐。
it('样例仅提示版本独占和同步限制，缺过场配置仍能补齐', async () => {
  const backend = new SampleBackend();
  const saved = await backend.request('hunt.getConfig', {});
  const config = { ...saved, target: { species: 483, groups: [{}, { natures: ['未知'] }] }, profile: { version: 'SP' as const, tid: 1, sid: 2 },
    syncMode: 'sync' as const, escapeContinue: true, shinyThresholdSec: 0, transitionReserve: 1,
    scripts: { ...saved.scripts, advance: null, shiny: '达克莱伊.txt', transition: '达克莱伊过场.txt' } };
  const items = rows(await backend.request('hunt.preflight', { config }));
  expect(missingRequired(items)).toEqual([]);
  expect(items).toContainEqual(expect.objectContaining({ status: 'warn', detail: '样例仅演示操作，实际检查以桌面端为准' }));
  const missing = rows(await backend.request('hunt.preflight', { config: { ...config, transitionConfigId: undefined } }));
  expect(missingRequired(missing)).toMatchObject([{ id: 'transitionConfig', detail: '请选择过场配置' }]);
});

// SPEC-08/09/26：样例只回显显式修改的 Delay，普通与托管的同物种策略、其他物种及校准阈值各自保存。
it('整份草稿、单项 Delay 和校准分别保存，重开保留未编辑的策略', async () => {
  const backend = new SampleBackend();
  const saved = await backend.request('hunt.getConfig', {});
  const config = { ...saved, starterAuto: true, target: { species: 387, groups: [{}] } };
  const delayUpdates = [
    { species: 387, starter: false, delay: { ...saved.delay, base: 57 } },
    { species: 387, starter: true, delay: { ...saved.delay, base: 74 } },
    { species: 390, starter: true, delay: { ...saved.delay, base: 78 } },
  ];
  const full = await backend.request('hunt.saveConfig', { config, delayUpdates });
  expect(full.delaysBySpecies?.[387]).toMatchObject({ base: 57, nextEstimate: 57 });
  expect(full.starterDelaysBySpecies?.[387]).toMatchObject({ base: 74, nextEstimate: 74 });
  expect(full.starterDelaysBySpecies?.[390]).toMatchObject({ base: 78, nextEstimate: 78 });
  const delay = { ...saved.delay, base: 71, nextEstimate: 71 };
  const next = await backend.request('hunt.saveConfig', { delayUpdate: { species: 387, starter: true, delay } });
  expect(next).toEqual({ ...full, starterDelaysBySpecies: { ...full.starterDelaysBySpecies, 387: delay } });
  const calibrated = await backend.request('hunt.saveConfig', { calibrationThresholdSec: 6.25 });
  expect(calibrated).toEqual({ ...next, starterShinyThresholdSec: 6.25 });
  expect(await backend.request('hunt.getConfig', {})).toEqual(calibrated);
});

// SPEC-30：文字标签只回放固定结果，换期望文字仍使用同一条读数。过期画面和失效草稿不可用于新操作。
it('文字标签的固定回执与期望文字无关，保留帧和模板草稿身份检查', async () => {
  const backend = new SampleBackend();
  const { frameId, sourceId } = await backend.request('devices.captureSnapshot', {});
  const rect = { x: 10, y: 10, w: 100, h: 50 };
  const label = { name: '对白', method: OCR_METHOD, text: '野生的阿尔宙斯出现了！', range: rect, target: rect };
  const test = (text: string) => backend.request('labels.test', { label: { ...label, text }, frameId, sourceId });
  const reading = await test(label.text);
  expect(reading).toMatchObject({ text: expect.any(String), score: expect.any(Number) });
  expect(await test('宝可梦')).toEqual(reading);
  await expect(backend.request('labels.test', { label, frameId, sourceId: '过期' })).rejects.toThrow('FRAME_EXPIRED');
  await expect(backend.request('labels.test', { label, frameId: 2, sourceId })).rejects.toThrow('FRAME_EXPIRED');
  const before = await backend.request('labels.list', {});
  await expect(backend.request('labels.save', { label, mode: 'create', templateDraftId: '过期' })).rejects.toThrow('模板草稿已失效');
  expect(await backend.request('labels.list', {})).toEqual(before);
});

// SPEC-21：固定样例保留表格操作。按完整结果排序、跨页定位，复制单行后仍能导出整张表。
it('独立表按总和跨页定位，复制与导出使用同一份查询结果', async () => {
  const backend = new SampleBackend();
  const copy = vi.spyOn(format, 'copyText').mockResolvedValue(true);
  const download = vi.spyOn(format, 'downloadText').mockImplementation(() => {});
  const { jobId } = await backend.request('static.generate', { query: {
    species: 493, seed0: '1', seed1: '2', initialAdv: 0, extraAdv: 511, offset: 0, lead: 'none', filter: {},
  } });
  const query = { jobId, limit: 200, sort: { key: 'ivsum', dir: -1 } } as const;
  const last = await backend.request('static.page', { ...query, offset: 400 });
  expect(last.total).toBe(512);
  expect(last.rows).toHaveLength(112);
  const row = last.rows.at(-1)!;
  const first = await backend.request('static.page', { ...query, offset: 0, findPrefix: row.ec });
  expect(first.foundIndex).toBe(last.total - 1);
  const sum = (values: number[]) => values.reduce((a, b) => a + b);
  expect(sum(first.rows[0].ivs)).toBeGreaterThan(sum(row.ivs));
  expect(await backend.request('static.copy', { jobId, adv: row.adv })).toEqual({ rows: 1 });
  expect(copy.mock.calls[0][0].split('\t')[0]).toBe(String(row.adv));
  await expect(backend.request('static.export', { jobId, format: 'csv' })).resolves.toMatchObject({ rows: last.total });
  const lines = download.mock.calls[0][1].split(/\r?\n/);
  expect(lines).toHaveLength(last.total + 1);
  expect(lines.some((line) => line.includes(row.ec))).toBe(true);
});

// SPEC-05/09/22/31：正文仅供编辑。各场景只回显本次选择和修订，预检不能保存草稿或启动任务。
it.each(['setup', 'fresh', 'capture', 'waiting', 'shiny', 'ocr', 'guard', 'starter', 'starterUnknown', 'tid', 'tidDone'] as const)(
  '%s 预检关联本次请求，脚本内容不改变回执', async (scene) => {
    const backend = new SampleBackend();
    backend.boot(scene);
    const hunt = await backend.request('hunt.getConfig', {});
    const tid = await backend.request('tid.getConfig', {});
    const path = '我的/编辑中.txt';
    const config = { ...hunt, scripts: { ...hunt.scripts, shiny: path, advance: path } };
    const delayUpdates = [{ species: hunt.target.species, starter: hunt.starterAuto, delay: { ...hunt.delay, base: 100 } }];
    const tidDraft = { ...tid, targets: [42], scripts: { seed: path, naming: path } };
    const events: BackendEvent[] = [];
    backend.subscribe((event) => events.push(event));
    let first: PreflightResult[] | undefined;
    for (const [configRevision, text] of ['', '_目标帧数 = ++1\n_闪帧 = 1 + 1', '_目标帧数 = 10\n_闪帧 = 60'].entries()) {
      await backend.request('scripts.save', { path, text });
      expect(await backend.request('scripts.read', { path })).toEqual({ text });
      expect(await backend.request('scripts.list', {})).toContainEqual(expect.objectContaining({ path }));
      events.length = 0;
      const meta = { configRevision, requestId: `${scene}-${configRevision}`, deviceGeneration: { video: 2, controller: 3 } };
      const checks = [
        await backend.request('hunt.preflight', { ...meta, config, delayUpdates }),
        await backend.request('tid.preflight', { ...meta, config: tidDraft }),
      ];
      for (const check of checks) {
        expect(check).toMatchObject(meta);
        expect(missingRequired(rows(check)).map((item) => item.id)).toEqual(scene === 'fresh' ? ['video', 'easycon'] : []);
        expect(rows(check)).toContainEqual(expect.objectContaining({
          required: false, status: 'warn', detail: '样例仅演示操作，实际检查以桌面端为准',
        }));
      }
      expect(events).toEqual([
        { type: 'preflight', task: 'hunt', ...meta, items: rows(checks[0]) },
        { type: 'preflight', task: 'tid', ...meta, items: rows(checks[1]) },
      ]);
      first ??= checks;
      expect(checks.map(rows)).toEqual(first.map(rows));
      expect(await backend.request('hunt.getConfig', {})).toEqual(hunt);
      expect(await backend.request('tid.getConfig', {})).toEqual(tid);
    }
    backend.dispose();
  },
);

// SPEC-03/05/22：场景刷新和编辑页请求提供相同的补齐动作。连接后只剩未选的撞闪脚本。
it.each(['setup', 'fresh'] as const)('%s 刷新与主动预检一致，缺项可就地补齐', async (scene) => {
  const backend = new SampleBackend();
  const events: BackendEvent[] = [];
  backend.subscribe((event) => events.push(event));
  backend.boot(scene);
  const refreshed = events.filter((e) => e.type === 'preflight');
  const hunt = await backend.request('hunt.getConfig', {});
  const tid = await backend.request('tid.getConfig', {});
  const checks = rows(await backend.request('hunt.preflight', { config: hunt }));
  const tidChecks = rows(await backend.request('tid.preflight', { config: tid }));
  expect(refreshed).toEqual([{ type: 'preflight', task: 'hunt', items: checks }, { type: 'preflight', task: 'tid', items: tidChecks }]);
  const devices = scene === 'fresh' ? [{ kind: 'connectVideo' }, { kind: 'connectEasyCon' }] : [];
  expect(missingRequired(checks).map((item) => item.fix)).toEqual([...devices, { kind: 'pickScript', slot: 'shiny' }]);
  expect(missingRequired(tidChecks).map((item) => item.fix)).toEqual(devices);
  if (scene === 'fresh') {
    const { cameras, ports } = await backend.request('devices.list', {});
    await backend.request('devices.connectVideo', { device: cameras[0], api: 'auto' });
    await backend.request('devices.connectEasyCon', { port: ports[0] });
    await vi.runAllTimersAsync();
  }
  const connected = rows(await backend.request('hunt.preflight', { config: hunt }));
  expect(missingRequired(connected).map((item) => item.id)).toEqual(['shiny']);
  const empty = rows(await backend.request('tid.preflight', { config: { ...tid, targets: [], scripts: { ...tid.scripts, naming: null } } }));
  expect(missingRequired(empty).map((item) => item.fix)).toEqual([{ kind: 'addTarget' }, { kind: 'pickScript', slot: 'tidNaming' }]);
});

// SPEC-9C/LOCK：缺项和任务占用都不能让定点草稿或 Delay 覆盖已保存的配置。
it.each(['hunt', 'starter', 'tid'] as const)('%s 补齐后可启动和停止，拒绝第二次启动后仍可编辑', async (kind) => {
  const backend = new SampleBackend();
  const saved = await backend.request('hunt.getConfig', {});
  const tid = await backend.request('tid.getConfig', {});
  const draft = { ...saved, range: 12345 };
  const delayUpdates = [{ species: saved.target.species, starter: false, delay: { ...saved.delay, base: 72 } }];
  await expect(backend.request('hunt.start', { config: draft, delayUpdates })).rejects.toThrow('启动条件未满足');
  expect(await backend.request('hunt.getConfig', {})).toEqual(saved);
  const config = kind === 'starter'
    ? { ...saved, starterAuto: true, target: { species: 387, groups: [{}] } }
    : { ...saved, scripts: { ...saved.scripts, shiny: '达克莱伊.txt' } };
  const { runId } = kind === 'tid'
    ? await backend.request('tid.start', { config: tid })
    : await backend.request('hunt.start', { config });
  const accepted = await backend.request('hunt.getConfig', {});
  await expect(backend.request('hunt.start', { config: { ...config, range: draft.range }, delayUpdates })).rejects.toThrow('已有任务');
  expect(await backend.request('hunt.getConfig', {})).toEqual(accepted);
  await vi.runAllTimersAsync();
  const rounds = () => backend.request('records.rounds', { runId });
  expect(await rounds()).toMatchObject([{ kind, outcome: 'running', frozen: { scriptWaitFrames: kind === 'hunt' ? 36 : 0 } }]);
  await backend.request('task.stop', { runId });
  await vi.runAllTimersAsync();
  expect(await rounds()).toMatchObject([{ kind, outcome: 'stopped' }]);
  if (kind === 'tid') {
    await backend.request('tid.saveConfig', { config: { ...tid, targets: [42] } });
    expect((await backend.request('tid.getConfig', {})).targets).toEqual([42]);
  } else {
    await backend.request('hunt.saveConfig', { config: { ...config, range: draft.range } });
    expect((await backend.request('hunt.getConfig', {})).range).toBe(draft.range);
  }
});

// SPEC-9C/LOOP：无效的顶层请求不得改写配置、清理记录或触发事件。
it('顶层参数无效时保留样例状态', async () => {
  const backend = new SampleBackend();
  backend.boot('guard');
  const hunt = await backend.request('hunt.getConfig', {});
  const tid = await backend.request('tid.getConfig', {});
  const rounds = await backend.request('records.rounds', {});
  const events: BackendEvent[] = [];
  backend.subscribe((event) => events.push(event));
  for (const command of ['hunt.saveConfig', 'tid.saveConfig', 'static.savePreset', 'records.clear'] as const) {
    for (const payload of [null, [], '']) {
      await expect(backend.request(command, payload as never)).rejects.toThrow('请求参数必须是对象');
    }
  }
  expect(events).toEqual([]);
  expect(await backend.request('hunt.getConfig', {})).toEqual(hunt);
  expect(await backend.request('tid.getConfig', {})).toEqual(tid);
  expect(await backend.request('records.rounds', {})).toEqual(rounds);
  expect(await backend.request('static.presets', {})).toEqual([]);
});

// SPEC-05/31：选择器读取目录中的参数，脚本编辑器可以独立读写正文。
it('保留随包脚本和选择器参数，编辑不改变列表中的固定样例', async () => {
  const backend = new SampleBackend();
  const files = await backend.request('scripts.list', {});
  for (const path of ['bdsp过帧.txt', 'bdsp过帧(优化）.txt', '神奥图鉴过帧.txt']) {
    expect((await backend.request('scripts.read', { path })).text).toContain('_目标帧数 =');
  }
  const path = '达克莱伊.txt';
  expect(files.find((file) => file.path === path)?.params).toEqual({ _闪帧: 60 });
  await backend.request('scripts.save', { path, text: '_闪帧 = 1 + 1' });
  expect(await backend.request('scripts.read', { path })).toEqual({ text: '_闪帧 = 1 + 1' });
  expect(await backend.request('scripts.list', {})).toEqual(files);
});

// SPEC-21：样例保留旧译名和编号，编辑其他方案时仍应能重开原始条件。
it('定点与独立表原样回显旧名称和显式编号', async () => {
  const backend = new SampleBackend();
  const filter = { natures: [' 胆小 '], characteristics: [' 喜欢跑步 '] };
  const byId = { characteristicIds: [15], characteristics: ['旧客户端残留'] };
  const config = { ...backend.hunt, target: { species: 493, groups: [filter, byId] } };
  await backend.request('hunt.saveConfig', { config });
  expect((await backend.request('hunt.getConfig', {})).target).toEqual(config.target);
  const preset = { name: '合法', filter: { characteristics: filter.characteristics }, groups: [byId] };
  expect(await backend.request('static.savePreset', preset)).toEqual([preset]);
});

// SPEC-21/9C：保留方案顺序，同名覆盖和删除只作用于选中项。
it('独立表方案按名称原位更新，重开与删除保留其他项', async () => {
  const backend = new SampleBackend();
  const first = { name: '名'.repeat(80), filter: {}, groups: Array.from({ length: 32 }, () => ({})) };
  const second = { name: '第二项', filter: { natures: ['胆小'] } };
  await backend.request('static.savePreset', first);
  await backend.request('static.savePreset', second);
  const edited = { ...first, filter: { natures: ['固执'] } };
  expect(await backend.request('static.savePreset', { ...edited, name: ` ${first.name} ` })).toEqual([edited, second]);
  expect(await backend.request('static.presets', {})).toEqual([edited, second]);
  expect(await backend.request('static.deletePreset', { name: first.name })).toEqual([second]);
  expect(await backend.request('static.presets', {})).toEqual([second]);
});

// SPEC-21：旧档案的逐组目标回显为一张目标卡，已有新卡时优先读新卡，清空条件组仍提示补齐。
it.each(['legacy', 'mixed'] as const)('%s 目标列表可重开，空条件草稿不覆盖原目标', async (variant) => {
  const backend = new SampleBackend();
  const { target, ...other } = await backend.request('hunt.getConfig', {});
  const targets = target.groups.map((filter) => ({ species: target.species, filter }));
  const input = variant === 'legacy' ? { ...other, targets } : { ...other, target, targets: [{ species: 387, filter: {} }] };
  backend.hunt = input as typeof backend.hunt;
  const saved = await backend.request('hunt.getConfig', {});
  expect(saved.target).toEqual(target);
  expect(saved).not.toHaveProperty('targets');
  const config = { ...saved, target: { species: target.species, groups: [] }, scripts: { ...saved.scripts, shiny: '阿尔宙斯.txt' } };
  const checks = rows(await backend.request('hunt.preflight', { config }));
  expect(missingRequired(checks)).toMatchObject([{ id: 'target', fix: { kind: 'addTarget' } }]);
  await expect(backend.request('hunt.start', { config })).rejects.toThrow('启动条件未满足');
  expect(await backend.request('hunt.getConfig', {})).toEqual(saved);
});

// SPEC-15/30：保存操作必须明确指定新建或更新，否则会绕过同名原件的保护。
it.each([undefined, { update: null }])('保存方式为 %j 时保留 Seed 配置和标签原件', async (mode) => {
  const backend = new SampleBackend();
  const seeds = await backend.request('config.listSeed', {});
  const labels = await backend.request('labels.list', {});
  const config = { ...seeds[0], threshold: 0.91 };
  const label = { ...labels[0], method: OCR_METHOD, text: '编辑中' };
  await expect(backend.request('config.saveSeed', { config, mode: mode as never })).rejects.toThrow('原配置未修改');
  await expect(backend.request('labels.save', { label, mode: mode as never })).rejects.toThrow('原配置未修改');
  expect(await backend.request('config.listSeed', {})).toEqual(seeds);
  expect(await backend.request('labels.list', {})).toEqual(labels);
});

// SPEC-15/22/27：页面直接读取的画布矩形、目标池和脚本等对象不能被残缺请求覆盖。
it('错误选框和残缺任务保留可重开的样例数据', async () => {
  const backend = new SampleBackend();
  const regions = await backend.request('ocr.regions', {});
  const tid = await backend.request('tid.getConfig', {});
  await expect(backend.request('ocr.setRegion', { id: 'hp', rect: [0, 0, 2, 2] as never })).rejects.toThrow('原配置未修改');
  for (const config of [{}, { ...tid, scripts: undefined }, { ...tid, loop: ['count', 2] }]) {
    await expect(backend.request('tid.saveConfig', { config: config as never })).rejects.toThrow('原配置未修改');
  }
  expect(await backend.request('ocr.regions', {})).toEqual(regions);
  expect(await backend.request('tid.getConfig', {})).toEqual(tid);
});
