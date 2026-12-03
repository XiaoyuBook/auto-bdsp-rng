import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { SampleBackend } from '../sample/backend';
import { huntShinyThreshold, shinyThresholdText } from './hunt';
import { qqResultText } from './qq';

beforeEach(() => vi.stubGlobal('Image', class {}));
afterEach(() => { vi.restoreAllMocks(); vi.unstubAllGlobals(); });

describe('定点任务配置', () => {
  it('首次启用御三家用 66 帧，显式配置仍生效', async () => {
    const backend = new SampleBackend();
    const config = await backend.request('hunt.getConfig', {});
    config.target.species = 387;
    expect(config.delay.base).toBe(100);
    config.starterAuto = true;
    const checkDelay = async () => (await backend.request('hunt.preflight', { config })).find((item) => item.id === 'delay');
    expect(await checkDelay()).toMatchObject({ status: 'ok', delay: { base: 66, nextEstimate: 66 } });
    config.starterDelay = { ...config.delay, base: 70, nextEstimate: 70 };
    expect(await checkDelay()).toMatchObject({ status: 'ok', delay: { base: 70, nextEstimate: 70 } });
    config.starterAuto = false;
    expect(await checkDelay()).toMatchObject({ status: 'ok', delay: { base: 100 } });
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
    const checks = await backend.request('hunt.preflight', { config: reopened });
    expect(checks.some((item) => item.id === 'shinyDialog')).toBe(false);
    expect(checks.some((item) => item.id === 'reverseOcr')).toBe(true);
  });
});

describe('通知渠道', () => {
  it('独立保存系统和 QQ 设置，绑定后报告测试结果', async () => {
    const now = vi.spyOn(Date, 'now');
    const backend = new SampleBackend();
    await backend.request('notify.saveSettings', { enabled: true });
    const { hasSecret: _, userBound: _user, groupBound: _group, ...settings } = await backend.request('notify.getQqSettings', {});
    const saved = await backend.request('notify.saveQqSettings', { ...settings, appId: 'example', secret: 'test-value' });
    expect(saved.hasSecret).toBe(true);
    expect(saved).not.toHaveProperty('secret');
    expect(await backend.request('notify.testQq', {})).toMatchObject({ ok: false, error: expect.any(String) });
    now.mockReturnValue(10_000);
    expect(await backend.request('notify.startQqBinding', { kind: 'user' })).toMatchObject({ status: 'waiting', code: expect.any(String) });
    now.mockReturnValue(15_000);
    expect(await backend.request('notify.getQqBinding', {})).toMatchObject({ status: 'bound' });
    expect(await backend.request('notify.testQq', {})).toMatchObject({ ok: true, deliveries: [{ kind: 'user', ok: true }] });
    expect(await backend.request('notify.getSettings', {})).toEqual({ enabled: true });
  });

  it('保留接收方部分失败的原因', () => {
    const text = qqResultText({ ok: false, deliveries: [{ kind: 'user', ok: true }, { kind: 'group', ok: false, error: '机器人没有群聊权限' }] }, '成功', '发送测试失败');
    expect(text).toContain('私聊：发送成功');
    expect(text).toContain('群聊：机器人没有群聊权限');
  });
});
