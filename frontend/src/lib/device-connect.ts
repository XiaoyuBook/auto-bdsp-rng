import type { Backend, Devices } from '../contract/types';

// 设备快捷连接。后端连接伊机控时会做握手，只有真正的伊机控才会连接成功，
// 所以「自动连接」逐个串口尝试即可，不需要另外识别设备。

type Requester = Pick<Backend, 'request'>;

/** 开发用的虚拟手柄端口，放到最后尝试，避免抢在真实设备前面。 */
export const VIRTUAL_EASYCON_PORT = 'VIRTUAL-EASYCON';

/** 尝试顺序：优先端口（上次使用的）在前，其余保持原有顺序，虚拟端口最后；去重并去掉空白项。 */
export function easyConProbeOrder(ports: readonly string[], preferred?: string): string[] {
  const seen = new Set<string>();
  const order: string[] = [];
  for (const port of [preferred, ...ports]) {
    if (!port || !port.trim() || seen.has(port)) continue;
    seen.add(port);
    order.push(port);
  }
  return [...order.filter((port) => port !== VIRTUAL_EASYCON_PORT), ...order.filter((port) => port === VIRTUAL_EASYCON_PORT)];
}

export interface ProbeResult {
  /** 连接成功的端口；全部失败时为 undefined。 */
  port?: string;
  /** 已尝试且失败的端口及原因，按尝试顺序。 */
  failed: { port: string; error: string }[];
}

/** 按顺序逐个连接，第一个握手成功的端口即为伊机控，之后不再尝试。 */
export async function probeEasyCon(
  backend: Requester,
  ports: readonly string[],
  preferred?: string,
  skip: readonly string[] = [],
): Promise<ProbeResult> {
  const failed: ProbeResult['failed'] = [];
  for (const port of easyConProbeOrder(ports, preferred)) {
    if (skip.includes(port)) continue;
    try {
      await backend.request('devices.connectEasyCon', { port });
      return { port, failed };
    } catch (error) {
      failed.push({ port, error: errorMessage(error) });
    }
  }
  return { failed };
}

/** 没找到伊机控时给用户看的说明。 */
export function probeFailureText(result: ProbeResult): string {
  if (!result.failed.length) return '没有发现可用串口，请确认伊机控已插好后点「刷新」。';
  return `没有找到伊机控：已尝试 ${result.failed.map((item) => item.port).join('、')}，都没有握手应答。`;
}

export interface QuickConnectResult {
  video: 'connected' | 'skipped' | { error: string };
  easycon: 'connected' | 'skipped' | { error: string };
  /** 伊机控实际连上的端口（上次端口或自动找到的端口）。 */
  port?: string;
}

/**
 * 连接上次使用的视频源和伊机控。已连接的设备不动。
 * 视频源按后端保存的上次设备重连；伊机控先连上次端口，失败或没有记录时自动逐个串口查找。
 * `refresh` 在自动查找前刷新串口列表并返回最新设备状态。
 */
export async function quickConnect(
  backend: Requester,
  devices: Devices,
  refresh: () => Promise<Devices>,
): Promise<QuickConnectResult> {
  const result: QuickConnectResult = { video: 'skipped', easycon: 'skipped' };
  if (devices.video.status !== 'connected') {
    try {
      await backend.request('devices.reconnectVideo', {});
      result.video = 'connected';
    } catch (error) {
      result.video = { error: errorMessage(error) };
    }
  }
  if (devices.easycon.status !== 'connected') {
    let lastError = '';
    try {
      await backend.request('devices.reconnectEasyCon', {});
      result.easycon = 'connected';
      return result;
    } catch (error) {
      lastError = errorMessage(error);
    }
    let latest = devices;
    try {
      latest = await refresh();
    } catch {
      // 刷新失败时沿用已有的串口列表继续查找，查找失败会如实报告。
    }
    // 重连失败时后端已把上次端口记为当前端口；没有上次记录则两者都为空，全部端口都要试。
    const failedPort = latest.easycon.port ?? devices.easycon.port;
    const probe = await probeEasyCon(backend, latest.ports, undefined, failedPort ? [failedPort] : []);
    if (probe.port) {
      result.easycon = 'connected';
      result.port = probe.port;
    } else {
      result.easycon = { error: probe.failed.length ? probeFailureText(probe) : lastError || probeFailureText(probe) };
    }
  }
  return result;
}

/** 快捷连接的结果摘要；全部跳过时返回空串。 */
export function quickConnectSummary(result: QuickConnectResult): { text: string; ok: boolean } {
  const parts: string[] = [];
  let ok = true;
  if (result.video === 'connected') parts.push('视频源已连接');
  else if (result.video !== 'skipped') { ok = false; parts.push(`视频源：${result.video.error}`); }
  if (result.easycon === 'connected') parts.push(result.port ? `伊机控已连接 ${result.port}` : '伊机控已连接');
  else if (result.easycon !== 'skipped') { ok = false; parts.push(`伊机控：${result.easycon.error}`); }
  return { text: parts.join('；'), ok };
}

function errorMessage(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}
