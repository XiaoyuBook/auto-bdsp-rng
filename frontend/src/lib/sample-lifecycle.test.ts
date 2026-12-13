import { afterEach, beforeEach, expect, it, vi } from 'vitest';
import { SampleBackend } from '../sample/backend';

beforeEach(() => {
  vi.useFakeTimers();
  vi.stubGlobal('Image', class {});
  vi.stubGlobal('window', { setTimeout, setInterval });
});

afterEach(() => {
  vi.clearAllTimers();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

it('释放样例实例后，延迟设备回调不再向旧订阅发事件', async () => {
  const backend = new SampleBackend();
  const events: unknown[] = [];
  const unsubscribe = backend.subscribe((event) => events.push(event));

  // 该请求安排一个 900ms 后的连接回调，模拟组件卸载时仍在途的异步加载。
  await backend.request('devices.connectVideo', { device: '测试采集卡', api: 'mf' });
  expect(events).toHaveLength(1);

  // 生命周期约束：卸载必须撤销旧实例的监听和延迟任务，不能把事件写入新窗口状态。
  backend.dispose();
  unsubscribe();
  await vi.advanceTimersByTimeAsync(1000);

  expect(events).toHaveLength(1);
});

it('释放后再连接监听器也不会重新激活旧样例实例', async () => {
  const backend = new SampleBackend();
  backend.dispose();
  const events: unknown[] = [];
  const unsubscribe = backend.subscribe((event) => events.push(event));

  await backend.request('devices.connectEasyCon', { port: 'COM9' });
  await vi.advanceTimersByTimeAsync(1000);
  unsubscribe();

  expect(events).toEqual([]);
});

// 旧实例卸载后，已排队请求和随后到达的操作都不能再创建定时器。
it.each([true, false])('释放样例能撤销连接和录制，提前卸载 %s', async (early) => {
  const backend = new SampleBackend();
  if (early) backend.dispose();
  await backend.request('devices.connectVideo', { device: '测试采集卡', api: 'mf' });
  await backend.request('scripts.record', { action: 'start' });
  if (!early) backend.dispose();
  expect(vi.getTimerCount()).toBe(0);
});
