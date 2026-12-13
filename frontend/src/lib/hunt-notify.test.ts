import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { SampleBackend } from '../sample/backend';
import { applyHuntDelayUpdates, huntDelay, huntDelayUpdates, huntShinyThreshold, shinyThresholdText } from './hunt';
import { qqResultText } from './qq';

const items = <T>(result: T[] | { items: T[] }) => Array.isArray(result) ? result : result.items;

beforeEach(() => vi.stubGlobal('Image', class {}));
afterEach(() => { vi.restoreAllMocks(); vi.unstubAllGlobals(); });

describe('定点任务配置', () => {
  it('首次启用御三家用 66 帧，显式配置仍生效', async () => {
    const backend = new SampleBackend();
    const config = await backend.request('hunt.getConfig', {});
    config.target.species = 387;
    expect(config.delay.base).toBe(100);
    config.starterAuto = true;
    const checkDelay = async () => items(await backend.request('hunt.preflight', { config })).find((item) => item.id === 'delay');
    expect(await checkDelay()).toMatchObject({ status: 'ok', delay: { base: 66, nextEstimate: 66 } });
    config.starterDelaysBySpecies = { 387: { ...config.delay, base: 74, nextEstimate: 74 } };
    const saved = await backend.request('hunt.saveConfig', { config, starterDelayUpdates: config.starterDelaysBySpecies });
    expect(saved.starterDelaysBySpecies?.[387]?.base).toBe(74);
    expect(await checkDelay()).toMatchObject({ status: 'ok', delay: { base: 74, nextEstimate: 74 } });
    config.target.species = 390;
    expect(huntDelay(config, true).base).toBe(66);
    expect(await checkDelay()).toMatchObject({ status: 'ok', delay: { base: 66, nextEstimate: 66 } });
    const monkey = await backend.request('hunt.saveConfig', { config, starterDelayUpdates: {} });
    const reopened = await backend.request('hunt.getConfig', {});
    expect(monkey).toEqual(reopened);
    expect(huntDelay(reopened, true, undefined, 387).base).toBe(74);
    expect(huntDelay(reopened, true, undefined, 390).base).toBe(66);
    config.starterAuto = false;
    expect(await checkDelay()).toMatchObject({ status: 'ok', delay: { base: 100 } });
  });

  it('只提交草稿实际改过的策略，未保存的托管回退值不进入专属表', async () => {
    const backend = new SampleBackend();
    const old = await backend.request('hunt.getConfig', {});
    const target = { ...old.target, species: 387 };
    const initialized = await backend.request('hunt.saveConfig', { config: { ...old, target, starterAuto: true }, starterDelayUpdates: {} });
    const turtle = initialized.starterDelaysBySpecies?.[387];
    expect(turtle).toBeUndefined();
    expect(huntDelay(initialized, true).base).toBe(66);
    const stale = { ...old, target, starterDelaysBySpecies: { 387: { ...old.delay, base: 74 } } };
    const saved = await backend.request('hunt.saveConfig', { config: stale, starterDelayUpdates: {} });
    expect(saved.starterDelaysBySpecies?.[387]).toEqual(turtle);
    const delay = { ...old.delay, base: 72 };
    const updates = [{ species: 390, starter: true, delay }];
    const draft = applyHuntDelayUpdates(saved, updates);
    expect(huntDelayUpdates(draft, saved)).toEqual(updates);
    expect(huntDelayUpdates(applyHuntDelayUpdates(draft, [{ species: 390, starter: true, delay: { ...delay, nextEstimate: 99 } }]), draft)).toEqual([]);
  });

  it('普通模式显式保存过的 100 帧在首次启用御三家时保留，并阻止启动', async () => {
    const backend = new SampleBackend();
    const config = await backend.request('hunt.getConfig', {});
    const target = { ...config.target, species: 393 };
    for (const frames of [72, 100]) {
      await backend.request('hunt.saveConfig', {
        config: { ...config, target, starterAuto: false },
        delayUpdates: [{ species: 393, starter: false, delay: { ...config.delay, base: frames } }],
      });
    }
    const saved = await backend.request('hunt.saveConfig', { config: { ...config, target, starterAuto: true }, delayUpdates: [] });
    const checks = items(await backend.request('hunt.preflight', { config: saved }));
    expect(saved.starterDelaysBySpecies?.[393]).toBeUndefined();
    expect(huntDelay(saved, true).base).toBe(100);
    expect(checks.find((item) => item.id === 'delay')).toMatchObject({ required: true, status: 'missing', delay: { base: 100, nextEstimate: 100 } });
  });

  // SPEC-08: 复现表单单独提交判闪阈值后，把 72 帧回退误当作专属草稿。
  it.each([387, 390, 393])('物种 %i 的阈值表单提交不固化 Delay 回退', async (species) => {
    const backend = new SampleBackend();
    const old = await backend.request('hunt.getConfig', {});
    const setNormal = (base: number) => backend.request('hunt.saveConfig', {
      delayUpdate: { species, starter: false, delay: { ...old.delay, base } },
    });
    const normal = await setNormal(72);
    const draft = { ...normal, target: { ...normal.target, species }, starterAuto: true, starterShinyThresholdSec: 6.25 };
    expect(huntDelay(draft, true).base).toBe(72);
    expect(huntDelayUpdates(draft, normal)).toEqual([]);
    const saved = await backend.request('hunt.saveConfig', { config: draft, delayUpdates: [] });
    expect(saved.starterDelaysBySpecies?.[species]).toBeUndefined();
    const reopened = await setNormal(74);
    expect(huntDelay(reopened, true)).toMatchObject({ base: 74, nextEstimate: 74 });
  });

  it('运行页局部保存只修改运行物种的 Delay，并返回更新后的配置', async () => {
    const backend = new SampleBackend();
    const config = await backend.request('hunt.getConfig', {});
    const turtle = { ...config.delay, base: 66, nextEstimate: 66 };
    const monkey = { ...turtle, base: 74, nextEstimate: 74 };
    const saved = await backend.request('hunt.saveConfig', { config, starterDelayUpdates: { 387: turtle, 390: monkey } });
    const updated = await backend.request('hunt.saveConfig', { delayUpdate: { species: 387, starter: true, delay: { ...turtle, base: 72 } } });
    expect(updated).toEqual({ ...saved, starterDelaysBySpecies: { 387: { ...turtle, base: 72, nextEstimate: 72 }, 390: monkey } });
    await expect(backend.request('hunt.saveConfig', { delayUpdate: { species: 387, starter: true, delay: { ...turtle, base: 78 } } })).rejects.toThrow('78');
    expect(await backend.request('hunt.getConfig', {})).toEqual(updated);
  });

  it('显示配置未提供阈值时，表单保留普通与托管独立默认值', async () => {
    const backend = new SampleBackend();
    backend.hunt = { ...backend.hunt, starterAuto: true, starterShinyThresholdSec: undefined };
    const config = await backend.request('hunt.getConfig', {});
    expect(huntShinyThreshold(config, false)).toBe(4);
    expect(huntShinyThreshold(config, true)).toBe(5);
  });

  it('普通任务可设为 0，另行保存御三家阈值及同步性格', async () => {
    const backend = new SampleBackend();
    const config = await backend.request('hunt.getConfig', {});
    expect(huntShinyThreshold(config, false)).toBe(4);
    expect(huntShinyThreshold(config, true)).toBe(5);
    config.shinyThresholdSec = 0;
    config.starterShinyThresholdSec = 6.25;
    config.syncMode = 'noSync';
    config.syncNature = '固执';
    await backend.request('hunt.saveConfig', { config });
    const reopened = await backend.request('hunt.getConfig', {});
    expect(reopened.syncMode).toBe('noSync');
    expect(reopened.syncNature).toBe('固执');
    expect(reopened.target.groups[0].natures).toEqual(['胆小']);
    expect(huntShinyThreshold(reopened, true)).toBe(6.25);
    expect(shinyThresholdText(huntShinyThreshold(reopened, false))).toBe('自动 OCR 判闪已关闭');
    const checks = items(await backend.request('hunt.preflight', { config: reopened }));
    expect(checks.some((item) => item.id === 'shinyDialog')).toBe(false);
    expect(checks.some((item) => item.id === 'reverseOcr')).toBe(true);
  });
});

describe('通知渠道', () => {
  it.each(['user', 'group'] as const)('样例不会伪造 %s 绑定码或绑定结果', async (kind) => {
    const now = vi.spyOn(Date, 'now');
    const backend = new SampleBackend();
    await backend.request('notify.saveSettings', { enabled: true });
    const { hasSecret: _, userBound: _user, groupBound: _group, groupOpenidCount: _count, ...settings } = await backend.request('notify.getQqSettings', {});
    const saved = await backend.request('notify.saveQqSettings', { ...settings, appId: 'example', secret: 'test-value' });
    expect(saved.hasSecret).toBe(true);
    expect(saved).not.toHaveProperty('secret');
    const binding = await backend.request('notify.startQqBinding', { kind });
    expect(binding).toMatchObject({ ok: false, status: 'failed', remainingSeconds: 0 });
    expect(binding.code).toBeUndefined();
    now.mockReturnValue(Date.now() + 10_000);
    expect((await backend.request('notify.getQqBinding', {})).status).not.toBe('bound');
    expect(await backend.request('notify.getQqSettings', {})).toMatchObject({ userBound: false, groupBound: false, groupOpenidCount: 0 });
    expect(await backend.request('notify.getSettings', {})).toEqual({ enabled: true });
  });

  it('保留接收方部分失败的原因', () => {
    const text = qqResultText({ ok: false, deliveries: [{ kind: 'user', ok: true }, { kind: 'group', ok: false, error: '机器人没有群聊权限' }] }, '成功', '发送测试失败');
    expect(text).toContain('私聊：发送成功');
    expect(text).toContain('群聊：机器人没有群聊权限');
  });
});
