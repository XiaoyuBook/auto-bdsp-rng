import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { SampleBackend } from './backend';

beforeEach(() => vi.stubGlobal('Image', class {}));
afterEach(() => vi.unstubAllGlobals());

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

// SPEC-14/31：只有普通定点的撞闪槽要求固定闪帧。取名和测种允许同名普通表达式。
it('按槽位区分 _闪帧 的用途', async () => {
  const backend = new SampleBackend();
  const path = '两用.txt';
  for (const rhs of ['10', '+10', '1 + 1', '"普通文字"', '1000001']) {
    await backend.request('scripts.save', { path, text: `_闪帧 = ${rhs} # 普通参数\nA 1` });
    const tid = backend.tidPreflight({ ...backend.tid, scripts: { seed: path, naming: path } });
    expect(tid.find((item) => item.id === 'tidNaming')?.status).toBe('ok');
    const hunt = backend.huntPreflight({ ...backend.hunt, start: 'script', scripts: { ...backend.hunt.scripts, seed: path, shiny: path } });
    expect(hunt.find((item) => item.id === 'seed')?.status).toBe('ok');
    expect(hunt.find((item) => item.id === 'shiny')?.status, rhs).toBe(['10', '+10'].includes(rhs) ? 'ok' : 'missing');
  }
});
