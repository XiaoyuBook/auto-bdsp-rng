import { describe, expect, it } from 'vitest';
import type { Devices } from '../contract/types';
import { VIRTUAL_EASYCON_PORT, easyConProbeOrder, probeEasyCon, probeFailureText, quickConnect, quickConnectSummary } from './device-connect';

// 可重放的伪随机数（mulberry32）。失败时按打印的种子重放。
function rng(seed: number) {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

const POOL = ['COM1', 'COM3', 'COM4', 'COM7', 'COM12', '/dev/ttyUSB0', VIRTUAL_EASYCON_PORT, '', ' '];

function pick<T>(r: () => number, list: readonly T[]): T {
  return list[Math.floor(r() * list.length)];
}

function genPorts(r: () => number): string[] {
  return Array.from({ length: Math.floor(r() * 7) }, () => pick(r, POOL));
}

/** 模拟后端：只有 `easycon` 指定的端口握手成功；记录所有连接请求。 */
function fakeBackend(opts: { easycon?: string; last?: string; video?: 'ok' | 'fail'; ports?: string[] }) {
  const calls: { cmd: string; payload: any }[] = [];
  const backend = {
    async request(cmd: string, payload: any) {
      calls.push({ cmd, payload });
      if (cmd === 'devices.connectEasyCon') {
        if (payload.port === opts.easycon) return undefined;
        throw new Error(`${payload.port} 无应答`);
      }
      if (cmd === 'devices.reconnectEasyCon') {
        if (!opts.last) throw new Error('请先选择伊机控串口');
        if (opts.last === opts.easycon) return undefined;
        throw new Error(`${opts.last} 无应答`);
      }
      if (cmd === 'devices.reconnectVideo') {
        if (opts.video === 'fail') throw new Error('找不到所选视频设备或 OBS 投影');
        return undefined;
      }
      throw new Error(`unexpected ${cmd}`);
    },
  };
  return { backend: backend as any, calls };
}

function devices(partial: { video?: Devices['video']['status']; easycon?: Devices['easycon']['status']; port?: string; ports?: string[] } = {}): Devices {
  return {
    video: { status: partial.video ?? 'disconnected' },
    easycon: { status: partial.easycon ?? 'disconnected', port: partial.port },
    ports: partial.ports ?? [],
    cameras: [],
  };
}

describe('伊机控自动连接的尝试顺序', () => {
  it('属性：每个非空端口恰好出现一次，优先端口在前，虚拟端口在最后', () => {
    for (let seed = 1; seed <= 500; seed++) {
      const r = rng(seed);
      const ports = genPorts(r);
      const preferred = r() < 0.6 ? pick(r, POOL) : undefined;
      const order = easyConProbeOrder(ports, preferred);
      const expected = new Set([preferred, ...ports].filter((p): p is string => !!p && !!p.trim()));
      expect(new Set(order), `seed ${seed}`).toEqual(expected);
      expect(order.length, `seed ${seed}`).toBe(expected.size);
      const virtualAt = order.indexOf(VIRTUAL_EASYCON_PORT);
      if (virtualAt >= 0) expect(virtualAt, `seed ${seed}`).toBe(order.length - 1);
      if (preferred && preferred.trim() && preferred !== VIRTUAL_EASYCON_PORT) expect(order[0], `seed ${seed}`).toBe(preferred);
    }
  });
});

describe('伊机控自动连接', () => {
  it('属性：连上的一定是真正应答的端口，之后不再尝试；找不到时每个候选都试过一次', async () => {
    for (let seed = 1; seed <= 300; seed++) {
      const r = rng(seed);
      const ports = genPorts(r);
      const real = r() < 0.7 ? pick(r, POOL) : undefined;
      const preferred = r() < 0.5 ? pick(r, POOL) : undefined;
      const { backend, calls } = fakeBackend({ easycon: real });
      const result = await probeEasyCon(backend, ports, preferred);
      const order = easyConProbeOrder(ports, preferred);
      const tried = calls.map((c) => c.payload.port);
      if (real && order.includes(real)) {
        expect(result.port, `seed ${seed}`).toBe(real);
        expect(tried, `seed ${seed}`).toEqual(order.slice(0, order.indexOf(real) + 1));
      } else {
        expect(result.port, `seed ${seed}`).toBeUndefined();
        expect(tried, `seed ${seed}`).toEqual(order);
      }
      expect(result.failed.map((f) => f.port), `seed ${seed}`).toEqual(tried.filter((p) => p !== result.port));
    }
  });

  it('跳过列表里的端口不再尝试', async () => {
    const { backend, calls } = fakeBackend({ easycon: 'COM7' });
    const result = await probeEasyCon(backend, ['COM3', 'COM7'], 'COM3', ['COM3']);
    expect(result.port).toBe('COM7');
    expect(calls.map((c) => c.payload.port)).toEqual(['COM7']);
  });

  it('失败说明列出已试过的端口；没有串口时提示刷新', () => {
    expect(probeFailureText({ failed: [] })).toContain('刷新');
    expect(probeFailureText({ failed: [{ port: 'COM3', error: 'x' }, { port: 'COM4', error: 'y' }] })).toContain('COM3、COM4');
  });
});

describe('连接上次设备', () => {
  it('已连接的设备不动', async () => {
    const { backend, calls } = fakeBackend({ easycon: 'COM3', last: 'COM3' });
    const result = await quickConnect(backend, devices({ video: 'connected', easycon: 'connected', port: 'COM3' }), async () => devices());
    expect(calls).toEqual([]);
    expect(result).toEqual({ video: 'skipped', easycon: 'skipped' });
    expect(quickConnectSummary(result).text).toBe('');
  });

  it('上次端口能连上时直接用，不做查找', async () => {
    const { backend, calls } = fakeBackend({ easycon: 'COM7', last: 'COM7' });
    const result = await quickConnect(backend, devices({ ports: ['COM3', 'COM7'] }), async () => { throw new Error('不应刷新'); });
    expect(calls.map((c) => c.cmd)).toEqual(['devices.reconnectVideo', 'devices.reconnectEasyCon']);
    expect(result).toEqual({ video: 'connected', easycon: 'connected' });
    expect(quickConnectSummary(result)).toEqual({ text: '视频源已连接；伊机控已连接', ok: true });
  });

  it('属性：上次端口连不上或没有记录时自动查找，且不重复尝试上次失败的端口', async () => {
    for (let seed = 1; seed <= 300; seed++) {
      const r = rng(seed);
      const ports = genPorts(r).filter((p) => p.trim());
      const real = r() < 0.7 && ports.length ? pick(r, ports) : undefined;
      const last = r() < 0.6 ? pick(r, ['COM9', ...ports]) : undefined;
      if (last && last === real) continue; // 上次端口可用的情形见上一个用例
      const { backend, calls } = fakeBackend({ easycon: real, last, video: r() < 0.5 ? 'ok' : 'fail' });
      // 后端重连失败后会把上次端口记为当前端口。
      const refreshed = devices({ ports, port: last });
      const result = await quickConnect(backend, devices({ ports }), async () => refreshed);
      const probed = calls.filter((c) => c.cmd === 'devices.connectEasyCon').map((c) => c.payload.port);
      if (last) expect(probed, `seed ${seed}`).not.toContain(last);
      expect(new Set(probed).size, `seed ${seed}`).toBe(probed.length);
      if (real) {
        expect(result.easycon, `seed ${seed}`).toBe('connected');
        expect(result.port, `seed ${seed}`).toBe(real);
      } else {
        expect(result.easycon, `seed ${seed}`).toHaveProperty('error');
        expect(quickConnectSummary(result).ok, `seed ${seed}`).toBe(false);
      }
    }
  });

  it('视频源失败不影响伊机控连接，摘要如实报告', async () => {
    const { backend } = fakeBackend({ easycon: 'COM3', last: 'COM3', video: 'fail' });
    const result = await quickConnect(backend, devices(), async () => devices());
    expect(result.easycon).toBe('connected');
    const summary = quickConnectSummary(result);
    expect(summary.ok).toBe(false);
    expect(summary.text).toContain('视频源：找不到所选视频设备');
    expect(summary.text).toContain('伊机控已连接');
  });

  it('刷新串口失败时沿用已有列表继续查找', async () => {
    const { backend } = fakeBackend({ easycon: 'COM4' });
    const result = await quickConnect(backend, devices({ video: 'connected', ports: ['COM3', 'COM4'] }), async () => { throw new Error('枚举失败'); });
    expect(result).toEqual({ video: 'skipped', easycon: 'connected', port: 'COM4' });
  });
});
