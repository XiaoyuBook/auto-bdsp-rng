import { createElement } from 'react';
import { renderToStaticMarkup } from 'react-dom/server';
import { beforeEach, describe, expect, it, vi } from 'vitest';
import type { QqBinding, QqRecipient } from '../contract/types';
import { QqNotifyPanel } from '../ui/QqNotifyPanel';
import { qqBindingCode } from './qq';

const { effect, request } = vi.hoisted(() => ({
  effect: vi.fn<(run: () => (() => void) | void, dependencies?: unknown[]) => void>(),
  request: vi.fn(),
}));

vi.mock('react', async (original) => ({ ...(await original<typeof import('react')>()), useEffect: effect }));
vi.mock('../store', () => ({ api: () => ({ request }), setState: vi.fn(), setUi: vi.fn(), useStore: (select: (s: { ui: { record: boolean } }) => unknown) => select({ ui: { record: false } }) }));

beforeEach(() => {
  effect.mockClear();
  request.mockReset();
});

describe('SPEC-16 QQ 绑定面板', () => {
  it.each<QqRecipient>(['user', 'group'])('重新打开面板时显示查询状态刚落盘的 %s 接收方', async (kind) => {
    let bound = false;
    let settle = () => {};
    const settingsReads: boolean[] = [];
    request.mockImplementation(async (command: string) => {
      if (command === 'notify.getQqBinding') {
        return new Promise((resolve) => {
          // 状态查询可能先完成持久化，再向面板报告已绑定。
          settle = () => {
            bound = true;
            resolve({ ok: true, status: 'bound', kind, remainingSeconds: 0, generation: 1 });
          };
        });
      }
      expect(command).toBe('notify.getQqSettings');
      settingsReads.push(bound);
      return { userBound: kind === 'user' && bound, groupBound: kind === 'group' && bound };
    });

    renderToStaticMarkup(createElement(QqNotifyPanel, { desktop: true }));
    const cleanup = effect.mock.calls[0][0]();
    try {
      settle();
      await vi.waitFor(() => expect(settingsReads).toEqual([true]), { timeout: 100 });
    } finally {
      cleanup?.();
    }
  });

  it.each<QqRecipient>(['user', 'group'])('%s 只展示网关当前有效的六位码及剩余整秒', (kind) => {
    const snapshot = { ok: true, status: 'waiting', kind, code: '123456', remainingSeconds: 1, generation: 1, expiresAt: 1 } as const;
    // Unix 时间已过期的反例仍需显示网关单调时钟报告的最后一秒。
    expect(qqBindingCode(snapshot)).toEqual({ kind, code: '123456', remainingSeconds: 1, renewed: false });
    for (const status of ['idle', 'connecting', 'bound', 'cancelled', 'failed'] as const satisfies QqBinding['status'][]) {
      expect(qqBindingCode({ ...snapshot, status })).toBeNull();
    }
    for (const code of ['', '12345', '1234567', '12a456', '１２３４５６']) {
      expect(qqBindingCode({ ...snapshot, code })).toBeNull();
    }
    expect(qqBindingCode({ ...snapshot, remainingSeconds: 0 })).toBeNull();
    for (const [generation, code] of [[2, '654321'], [3, '999999']] as const) {
      for (const remainingSeconds of [1, 15, 60]) {
        expect(qqBindingCode({ ...snapshot, code, remainingSeconds, generation })).toEqual({
          kind, code, remainingSeconds, renewed: true,
        });
      }
    }
  });
});
