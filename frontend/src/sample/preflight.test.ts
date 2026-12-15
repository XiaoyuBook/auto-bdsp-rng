import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { SampleBackend } from './backend';

beforeEach(() => vi.stubGlobal('Image', class {}));
afterEach(() => vi.unstubAllGlobals());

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

// SPEC-02/05/19：使用与生产网关相同的文件名和边界。预检与模拟启动都不能放过失效路径。
it.each([
  ['advance', '录屏.txt'], ['advance', '已移走.txt'], ['shiny', '已移走.txt'],
  ['transition', '已移走.txt'], ['escape', '已移走.txt'], ['reverse', '已移走.txt'],
  ['seed', '已移走.txt'],
])('阻止已选择的无效脚本 %s / %s', async (slot, path) => {
  const backend = new SampleBackend();
  const config = { ...backend.hunt, escapeContinue: true, range: 60, maxWait: 60,
    scripts: { ...backend.hunt.scripts, shiny: '达克莱伊.txt', [slot]: path } };
  const issue = backend.huntPreflight(config).filter((row) => row.status === 'missing' && row.required);
  expect(issue.map((row) => row.id)).toEqual([slot]);
  expect(issue[0].fix).toEqual({ kind: 'pickScript', slot });
  await expect(backend.request('hunt.start', { config })).rejects.toThrow('启动条件未满足');
  expect(backend.hunt.scripts.shiny).toBeNull();
});

it('过场预留只比较扣掉本轮 Delay 和脚本等待的最晚触发帧', () => {
  const backend = new SampleBackend();
  for (const [range, reserve, required] of [[60, 10, true], [10, 10, false], [60, 0, false]] as const) {
    for (const [shiny, flash] of [['录屏.txt', 0], ['达克莱伊.txt', 60]] as const) {
      for (const base of [0, 5]) {
        const rows = backend.huntPreflight({ ...backend.hunt, range: range + flash + base, maxWait: 500,
          transitionReserve: reserve, escapeContinue: true, delay: { ...backend.hunt.delay, base, nextEstimate: base },
          scripts: { shiny, advance: null, transition: reserve ? '达克莱伊过场.txt' : '已移走.txt', seed: 'BDSP测种.txt' } });
        expect(rows.filter((item) => item.required && item.status === 'missing').map((item) => item.id)).toEqual(required ? ['advance'] : []);
      }
    }
  }
});

// SPEC-05/09：执行副本能看到局部变量之后的声明。预览不将编辑器的顶部参数列表当成依据。
it('三份过帧脚本、简单自定义声明及全范围体型', async () => {
  const backend = new SampleBackend();
  const status = (advance: string, upper = 254) => backend.huntPreflight({ ...backend.hunt,
    target: { species: 491, groups: [{ height: [0, upper] }] }, syncMode: 'noSync', syncNature: '固执',
    scripts: { ...backend.hunt.scripts, advance, shiny: '达克莱伊.txt' } }).find((row) => row.id === 'advance')?.status;
  for (const path of ['bdsp过帧.txt', 'bdsp过帧(优化）.txt', '神奥图鉴过帧.txt']) {
    expect(status(path)).toBe('ok');
    expect((await backend.request('scripts.read', { path })).text).toContain('_目标帧数 =');
  }
  const path = '草稿.txt';
  for (const text of ['# _目标帧数 = 1', 'PRINT _目标帧数', '_目标帧数 = "100"', '_目标帧数 = 1\n_目标帧数 = 2']) {
    await backend.request('scripts.save', { path, text });
    expect(status(path, 255)).toBe('missing');
  }
  await backend.request('scripts.save', { path, text: '$局部 = 1\n_目标帧数 = 20' });
  expect(status(path, 255)).toBe('ok');
  expect(status(path)).toBe('missing');
});

// SPEC-05/09：和桌面端共用十进制边界与物理写入规则。死分支也会占用只读参数名。
it('过帧与游走只读参数需要唯一最外层固定整数', async () => {
  const backend = new SampleBackend();
  for (const [slot, name] of [['advance', '_目标帧数'], ['shiny', '_瞬移精灵槽位']] as const) {
    const path = `${slot}.txt`;
    const check = async (text: string, valid: boolean) => {
      await backend.request('scripts.save', { path, text });
      const config = { ...backend.hunt, syncMode: 'sync' as const, syncNature: '固执',
        target: { species: 481, groups: [{}] }, scripts: { ...backend.hunt.scripts, [slot]: path } };
      const row = backend.huntPreflight(config).find((item) => item.id === slot);
      expect(row?.status, text).toBe(valid ? 'ok' : 'missing');
      if (!valid) expect(row?.detail).toContain(name);
    };
    for (const rhs of ['0', '001', '+ 001', '-10', '- 0002147483648', '+\t2147483647']) {
      await check(`\uFEFF$局部 = 0\r\n  ${name} = ${rhs} # ${name}=2`, true);
    }
    for (const rhs of ['2147483648', '-2147483649', '4294967295', '0x10', '1.0', 'true', '1+2',
      '"100"', '(10)', '[10]', '[10][0]', '$变量', 'RAND(10)', '初始帧()', '++1', '- 1 0']) {
      await check(`${name} = ${rhs}`, false);
    }
    for (const text of [`# ${name}=1\n${name}后=2`, `IF ${name}==1\nA 1\nENDIF`, `${name}+=1`,
      `IF 1\n${name}=10\nENDIF`, `FOR 2\n${name}=10\nBREAK\nNEXT`, `FUNC 入口\n${name}=1\nENDFUNC`,
      `IF 1\n${name}=1\nELSE\n${name}=2\nENDIF`, `WHILE 0\n${name}=1\nEND`,
      `${name}=1\nIF 0\n${name}=2\nENDIF`, `${name}=1\n${name}+=2`]) await check(text, false);
  }
});

// SPEC-05/09：体型双表、游走与过场各自决定是否使用参数。单 $ 后续写回也必须是直接数字。
it('只按生效的模式检查开关写回与瞬移槽位', async () => {
  const backend = new SampleBackend();
  await backend.request('scripts.save', { path: '撞闪.txt', text: '_瞬移精灵槽位=1+1' });
  for (const [body, badSwitch, badUnderground] of [
    ['$$精灵切换开关=0', true, false],
    ['FUNC 切换\n$精灵切换开关=0\nENDFUNC', true, false],
    ['$精灵切换开关=0\nFUNC 补帧\n$地下过帧=-1+5\nENDFUNC', false, true],
    ['$精灵切换开关=0\n$地下过帧+=1', false, true],
    ['$精灵切换开关=0\n$精灵切换开关+=1', true, false],
    ['$精灵切换开关=0\nFUNC 补帧\n$精灵切换开关=0+2\nENDFUNC', true, false],
    ['$精灵切换开关=+ 0\nFUNC 补帧\n$精灵切换开关=- 1\n$地下过帧=+ 001\nENDFUNC', false, false],
  ] as const) {
    const text = `_目标帧数=+ 001\n${body}`;
    await backend.request('scripts.save', { path: '补帧.txt', text });
    for (const syncMode of ['off', 'sync', 'noSync'] as const) for (const species of [481, 488, 483]) {
      for (const upper of [254, 255]) for (const reserve of [0, 10]) {
        const rows = backend.huntPreflight({ ...backend.hunt, syncMode, syncNature: '固执', transitionReserve: reserve,
          target: { species, groups: [{ height: [0, upper] }] },
          scripts: { advance: '补帧.txt', shiny: '撞闪.txt', transition: '达克莱伊过场.txt' } });
        const needsSwitch = syncMode !== 'off' && upper < 255;
        const invalid = (badUnderground && reserve > 0) || (badSwitch && needsSwitch);
        expect(rows.find((r) => r.id === 'advance')?.status, text).toBe(invalid ? 'missing' : 'ok');
        expect(rows.find((r) => r.id === 'shiny')?.status).toBe(syncMode !== 'off' && species !== 483 ? 'missing' : 'ok');
      }
    }
  }
});

// SPEC-14/31：只有普通定点的撞闪槽要求固定闪帧。取名和测种允许同名普通表达式。
it('按槽位区分 _闪帧 的用途', async () => {
  const backend = new SampleBackend();
  const path = '两用.txt';
  for (const [rhs, valid] of [['10', true], ['+10', true], ['+ 001', true], ['0', true], ['1000000', true],
    ['1 + 1', false], ['"普通文字"', false], ['1000001', false], ['-1', false],
    ['60\nFUNC 另一次\n_闪帧=30+2\nENDFUNC', false], ['60\n_闪帧+=1', false],
    ['60\nFUNC 另一次\n_闪帧=+ 010\nENDFUNC', true]] as const) {
    await backend.request('scripts.save', { path, text: `_闪帧 = ${rhs} # 普通参数\nA 1` });
    const tid = backend.tidPreflight({ ...backend.tid, scripts: { seed: path, naming: path } });
    expect(tid.find((item) => item.id === 'tidNaming')?.status).toBe('ok');
    const hunt = backend.huntPreflight({ ...backend.hunt, start: 'script', scripts: { ...backend.hunt.scripts, seed: path, shiny: path } });
    expect(hunt.find((item) => item.id === 'seed')?.status).toBe('ok');
    expect(hunt.find((item) => item.id === 'shiny')?.status, rhs).toBe(valid ? 'ok' : 'missing');
  }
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
      expect(backend.huntPreflight(config).find((item) => item.id === 'target')?.status).toBe(ok ? 'ok' : 'missing');
      if (ok) continue;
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
    expect(backend.huntPreflight(config).find((item) => item.id === 'target')?.status).toBe('missing');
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
      expect(backend.huntPreflight(config).find(i => i.id === 'target')?.status).toBe('missing');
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
