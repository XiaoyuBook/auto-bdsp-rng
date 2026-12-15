import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import type { BackendEvent, PreflightResult } from '../contract/types';
import { missingRequired } from '../store';
import { SampleBackend } from './backend';

beforeEach(() => {
  vi.stubGlobal('Image', class {});
  vi.useFakeTimers();
});
afterEach(() => {
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

const rows = (result: PreflightResult) => Array.isArray(result) ? result : result.items;

// SPEC-02/05/09/19/32：版本、同步、过场等待与判闪准入交给桌面检查，样例仍能演示选择和补齐。
it('版本与同步等复杂条件仅提示，过场配置缺项仍能定位', async () => {
  const backend = new SampleBackend();
  const saved = await backend.request('hunt.getConfig', {});
  const config = { ...saved, target: { species: 483, groups: [{}] }, profile: { version: 'SP' as const, tid: 1, sid: 2 },
    syncMode: 'sync' as const, escapeContinue: true, shinyThresholdSec: 0, transitionReserve: 1,
    scripts: { ...saved.scripts, advance: null, shiny: '达克莱伊.txt', transition: '达克莱伊过场.txt' } };
  const items = rows(await backend.request('hunt.preflight', { config }));
  expect(missingRequired(items)).toEqual([]);
  expect(items).toContainEqual(expect.objectContaining({ status: 'warn', detail: '样例仅演示操作，实际检查以桌面端为准' }));
  const missing = rows(await backend.request('hunt.preflight', { config: { ...config, transitionConfigId: undefined } }));
  expect(missingRequired(missing)).toMatchObject([{ id: 'transitionConfig', detail: '请选择过场配置' }]);
});

// SPEC-05/09/22/31：正文仅供编辑。各场景只回显本次选择和修订，预检不能保存草稿或启动任务。
it.each(['setup', 'fresh', 'capture', 'waiting', 'ocr', 'guard', 'starter', 'starterUnknown', 'tid', 'tidDone'] as const)(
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

// SPEC-09/10/22/9C：位置数组和对象形式的枚举不能被当成有效起点、轮次或失败处理策略。
it('预览保留原配置，拒绝误解为有效选项的错误结构', async () => {
  const backend = new SampleBackend();
  const hunt = structuredClone(backend.hunt);
  const tid = structuredClone(backend.tid);
  const shared = [{ loop: ['count', 2] }, { loop: ['infinite'] }, { start: { capture: null } }];
  for (const wrong of shared) {
    const config = { ...tid, ...wrong } as unknown as typeof tid;
    for (const cmd of ['tid.saveConfig', 'tid.preflight', 'tid.start'] as const) {
      await expect(backend.request(cmd, { config })).rejects.toThrow('原配置未修改');
      expect(backend.tid).toEqual(tid);
    }
  }
  for (const wrong of [...shared, { target: [387, [{}]] }, { syncMode: 'oops' },
    { correction: { ...hunt.correction, onFail: 'oops' } }, { delay: { ...hunt.delay, strategy: { fixed: null } } },
    { delay: { ...hunt.delay, multiCandidatePolicy: { ignore: null } } }]) {
    const config = { ...hunt, ...wrong } as unknown as typeof hunt;
    for (const cmd of ['hunt.saveConfig', 'hunt.preflight', 'hunt.start'] as const) {
      await expect(backend.request(cmd, { config, delayUpdates: [] })).rejects.toThrow('原配置未修改');
      expect(backend.hunt).toEqual(hunt);
    }
  }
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

// SPEC-21/9C、接口 5a：任一组的能力值非法都必须阻止保存和执行，不能用另一组掩盖。
it('能力值六项的范围与空值在自动和独立定点一致', async () => {
  const backend = new SampleBackend();
  const saved = structuredClone(backend.hunt);
  for (const key of ['statMin', 'statMax']) {
    for (const value of [null, 0, 1, 999, 1000, -1, 1.5]) {
      const filter = { [key]: [null, null, null, null, null, value] };
      const config = { ...saved, target: { ...saved.target, groups: [{}, filter] } };
      const ok = value === null || value === 1 || value === 999;
      if (ok) {
        const checks = rows(await backend.request('hunt.preflight', { config }));
        expect(checks.find((item) => item.id === 'target')?.status).toBe('ok');
        continue;
      }
      await expect(backend.request('hunt.preflight', { config })).rejects.toThrow('能力值');
      await expect(backend.request('hunt.saveConfig', { config, delayUpdates: [] })).rejects.toThrow('能力值');
      await expect(backend.request('hunt.start', { config })).rejects.toThrow();
      expect(backend.hunt).toEqual(saved);
      await expect(backend.request('static.savePreset', { name: '越界', filter: {}, groups: [filter] })).rejects.toThrow('能力值');
      await expect(backend.request('static.generate', { query: { species: 493, seed0: '1', seed1: '2', initialAdv: 0, extraAdv: 0, offset: 0, lead: 'none', filter } })).rejects.toThrow('能力值');
    }
  }
});

// SPEC-9C/21：旧档中的标量会让条件卡片调用不存在的数组方法，体型越界也不能先被规范化成不限。
it('预检、保存、启动和独立定点在读取坏条件前给出原因', async () => {
  const backend = new SampleBackend();
  const saved = structuredClone(backend.hunt);
  for (const bad of [{ statMin: 0 }, { ivMax: '坏数据' }, { height: [0, 256] }, { weight: [2, 1] },
    { ivMin: [32, 0, 0, 0, 0, 0] }, { natures: [1] }, { characteristics: '错' }, { characteristicIds: [30] },
    { ability: 3 }, { ability: '1' }, { gender: [] }, { shiny: 'unknown' }]) {
    const filter = bad as unknown as import('../contract/types').TargetFilter;
    const config = { ...saved, target: { ...saved.target, groups: [filter] } };
    await expect(backend.request('hunt.saveConfig', { config, delayUpdates: [] })).rejects.toThrow('原配置未修改');
    await expect(backend.request('hunt.preflight', { config })).rejects.toThrow('原配置未修改');
    await expect(backend.request('hunt.start', { config })).rejects.toThrow('原配置未修改');
    await expect(backend.request('static.savePreset', { name: '损坏', filter })).rejects.toThrow('条件');
    expect(backend.hunt).toEqual(saved);
  }
});

// SPEC-09/9C：数组里的首项可能合法，后项损坏也必须整批拒绝，不能发出估算事件。
it('预览在保存、预检和启动前检查具名 Delay 更新及单项混用', async () => {
  const backend = new SampleBackend();
  const config = structuredClone(backend.hunt);
  const delay = { ...config.delay, strategy: 'fixed' as const, base: 74, nextEstimate: 74 };
  const update = { species: 387, starter: true, delay };
  const events: string[] = [];
  backend.subscribe((event) => events.push(event.type));
  for (const bad of [
    { delayUpdate: [387, true, delay] }, { delayUpdate: update, config }, { config, delayUpdates: null },
    { config, delayUpdates: [update, [390, true, delay]] }, { config, delayUpdates: [{ ...update, delay: [] }] },
    { config, starterDelayUpdates: { 390: ['fixed', 74, 74, 5] } },
  ]) {
    for (const cmd of ['hunt.saveConfig', 'hunt.preflight', 'hunt.start'] as const) {
      await expect(backend.request(cmd, bad as never)).rejects.toThrow('原配置未修改');
      expect(backend.hunt).toEqual(config);
    }
  }
  expect(events).not.toContain('delay.estimate');
  expect(events).not.toContain('run.preparing');
  await backend.request('hunt.saveConfig', { delayUpdate: update });
  expect(backend.hunt.starterDelaysBySpecies?.[387]?.base).toBe(74);
});

// SPEC-03/15/21/27/30：结构不合法时不能先写样例对象、记录草稿或进入图像匹配。
it('预览拒绝数组代替源像素框、标签、Seed 设置与静态档案', async () => {
  const backend = new SampleBackend();
  const seeds = structuredClone(backend.seedConfigs);
  const regions = structuredClone(backend.ocrRegions);
  const tuple = [0, 0, 2, 2];
  const seed = seeds[0];
  const frame = { frameId: 1, configId: seed.id };
  const label = { name: '位置数组', method: 107, range: tuple, target: seed.roi, text: '宝可梦' };
  for (const [cmd, bad] of [
    ['ocr.setRegion', { id: 'hp', rect: tuple }], ['config.captureTemplate', { ...frame, rect: tuple }],
    ['config.previewRoi', { ...frame, roi: tuple, threshold: 0.8 }],
    ['config.saveSeed', { mode: 'update', config: { ...seed, roi: tuple } }],
    ['config.saveSeed', { mode: { update: null }, config: seed }],
    ['config.saveSeed', { mode: 'update', config: { ...seed, advanced: [] } }],
    ['labels.captureTemplate', { ...frame, rect: tuple }], ['labels.save', { mode: 'create', label }],
    ['labels.test', { ...frame, label }], ['static.generate', { query: { filter: {}, profile: ['BD', 1, 2] } }],
    ['static.savePreset', { name: '位置数组', filter: {}, groups: [tuple] }],
  ] as const) {
    await expect(backend.request(cmd, bad as never)).rejects.toThrow();
    expect(backend.ocrRegions).toEqual(regions);
    expect(backend.seedConfigs).toEqual(seeds);
  }
  expect(await backend.request('static.presets', {})).toEqual([]);
});

// SPEC-21/9C：第二组坏名称也必须整体拦截，普通和托管不可先替换已保存的目标。
it('样例按生效名称校验自动目标与独立表的公共和附加条件', async () => {
  const backend = new SampleBackend();
  const saved = structuredClone(backend.hunt);
  const query = { species: 493, seed0: '1', seed1: '2', initialAdv: 0, extraAdv: 0, offset: 0, lead: 'none' as const };
  for (const bad of [
    { natures: ['固执', '未知'] }, { characteristics: ['喜欢跑步', '未知'], characteristicIds: [] },
    { characteristics: [' '] }, { characteristicIds: [15], natures: ['未知'] },
  ]) {
    for (const starterAuto of [false, true]) {
      const config = { ...saved, starterAuto, target: { species: starterAuto ? 387 : 493, groups: [{}, bad] } };
      for (const cmd of ['hunt.preflight', 'hunt.saveConfig', 'hunt.start'] as const) {
        await expect(backend.request(cmd, { config })).rejects.toThrow('原配置未修改');
      }
      expect(backend.hunt).toEqual(saved);
    }
    for (const entry of [{ filter: bad }, { filter: {}, groups: [bad] }]) {
      await expect(backend.request('static.savePreset', { name: '损坏', ...entry })).rejects.toThrow('条件');
      await expect(backend.request('static.generate', { query: { ...query, ...entry } })).rejects.toThrow('条件');
    }
    expect(await backend.request('static.presets', {})).toEqual([]);
  }
});

// SPEC-21：旧版译名与编号按原优先级读取。独立表的性格按原文精确匹配，自动定点会忽略首尾空白。
it('样例保留旧个性原文，显式编号优先且不改变独立表性格匹配', async () => {
  const backend = new SampleBackend();
  const filter = { natures: [' 胆小 '], characteristics: [' 喜欢跑步 '] };
  const byId = { characteristicIds: [15], characteristics: ['旧客户端残留'] };
  const config = { ...backend.hunt, target: { species: 493, groups: [filter, byId] } };
  await backend.request('hunt.saveConfig', { config });
  expect(backend.hunt.target).toEqual(config.target);
  await expect(backend.request('static.savePreset', { name: '空白', filter })).rejects.toThrow('性格');
  const preset = { name: '合法', filter: { characteristics: filter.characteristics }, groups: [byId] };
  expect(await backend.request('static.savePreset', preset)).toEqual([preset]);
});

// SPEC-21：独立表附加组用 32 位匹配掩码。保留原顺序替换同名项，不改变普通与托管的组数规则。
it('独立表方案名称和附加组遵循网关的保存与生成边界', async () => {
  const backend = new SampleBackend();
  const groups = Array.from({ length: 32 }, () => ({}));
  const first = { name: '名'.repeat(80), filter: {}, groups };
  const second = { name: '第二项', filter: { natures: ['胆小'] } };
  const query = { species: 493, seed0: '1', seed1: '2', initialAdv: 0, extraAdv: 0, offset: 0, lead: 'none' as const, filter: {} };
  expect(await backend.request('static.generate', { query: { ...query, groups } })).toBeTruthy();
  await backend.request('static.savePreset', first);
  await backend.request('static.savePreset', second);
  const edited = { ...first, filter: { natures: ['固执'] } };
  expect.soft(await backend.request('static.savePreset', { ...edited, name: ` ${first.name} ` })).toEqual([edited, second]);
  const tooMany = [...groups, {}];
  await expect.soft(backend.request('static.generate', { query: { ...query, groups: tooMany } })).rejects.toThrow('组');
  for (const invalid of [{ ...first, groups: tooMany }, { ...first, name: ' ' }, { ...first, name: '名'.repeat(81) }]) {
    await expect.soft(backend.request('static.savePreset', invalid)).rejects.toThrow();
  }
  expect(await backend.request('static.presets', {})).toEqual([edited, second]);
});
