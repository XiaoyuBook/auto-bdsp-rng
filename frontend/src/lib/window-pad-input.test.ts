/// <reference types="vite/client" />
import { expect, it, vi } from 'vitest';
import input from '../../../tauri-shell/src/host/window_input.js?raw';

type Capture = { revision: number; generation: number; epoch: number; keys: number[] };
const capture = (revision = 1, keys = [27, 67, 76], generation = 1) => ({ revision, generation, epoch: revision, keys });
function fixture(label?: string, hash = '') {
  const listeners = new Map<string, (event: any) => void>();
  const add = (type: string, fn: (event: any) => void, useCapture?: boolean) => {
    if (type === 'keydown' || type === 'keyup' || type === 'pointercancel') expect(useCapture).toBe(true);
    listeners.set(type, fn);
  };
  let resolve!: (value: Capture) => void;
  const pull = new Promise<Capture>(r => { resolve = r; });
  const invoke = vi.fn((name: string, _args?: { command: string; payload: object }) => name === 'host_pad_capture_state' ? pull : Promise.resolve());
  const win = { __TAURI_INTERNALS__: { invoke, metadata: { currentWindow: { label } } }, location: { hash }, addEventListener: add, __bdspPadCapture: (_: Capture) => {} };
  new Function('window', 'document', input)(win, { addEventListener: add });
  return { invoke, listeners, resolve, push: (v: Capture) => win.__bdspPadCapture(v),
    key(down: boolean, vk: number, code: string, repeat = false, isTrusted = true) {
      const ev = { keyCode: vk, code, repeat, isTrusted,
        get key() { throw new Error('拦截映射键无需读取用户输入的文字'); },
        preventDefault: vi.fn(), stopImmediatePropagation: vi.fn() };
      listeners.get(down ? 'keydown' : 'keyup')?.(ev);
      expect(ev.preventDefault.mock.calls.length).toBe(ev.stopImmediatePropagation.mock.calls.length);
      return ev.preventDefault.mock.calls.length !== 0;
    },
  };
}

// PAD-01 的现场反例是主窗连续轻按十次 Esc。逐次检查，避免第十下才关闭也能通过。
it.each([false, true])('PAD-01 每次主动开窗后的第一下 Esc 就请求关闭当前浮窗，IME=%s', ime => {
  for (const label of ['main', 'pad']) {
    for (const taps of [1, 2, 10]) {
      const f = fixture(label);
      const closes = () => f.invoke.mock.calls.filter(([, args]) => args?.command === 'closePadOnEscape');
      for (const generation of [1, 2]) {
        const active = capture(generation * 2, [27, 67, 76], generation);
        f.push(active);
        for (let tap = 0; tap < taps; tap++) {
          const vk = ime ? 229 : 27;
          expect(f.key(true, vk, 'Escape')).toBe(true);
          expect(closes(), `${label} 第 ${generation} 次开窗，第 ${tap + 1} 下`).toHaveLength(generation);
          expect(closes().at(-1)).toEqual(['host_input', { command: 'closePadOnEscape',
            payload: { generation, epoch: active.epoch } }]);
          expect(f.key(true, vk, 'Escape', true)).toBe(true);
          expect(f.key(false, vk, 'Escape')).toBe(false);
          expect(closes()).toHaveLength(generation);
        }
        f.push(capture(active.revision + 1, [], generation));
        expect(f.key(true, 27, 'Escape')).toBe(false);
        expect(closes()).toHaveLength(generation);
      }
    }
  }
});

it('主窗放行未绑定字母，忽略脚本生成的按键，诊断只报告验收键类别', () => {
  const f = fixture('main'); f.push(capture());
  for (const [vk, code] of [[76, 'KeyL'], [67, 'KeyC']] as const) {
    expect(f.key(true, vk, code)).toBe(true);
    expect(f.key(true, vk, code, true)).toBe(true);
    expect(f.key(false, vk, code)).toBe(true);
  }
  expect(f.key(true, 80, 'KeyP')).toBe(false);
  expect(f.key(true, 76, 'KeyL', false, false)).toBe(false);
  expect(f.invoke.mock.calls.slice(1)).toEqual([['host_input', { command: 'padKeydown', payload: { shortcut: false } }]]);
});

it.each(['epoch', 'generation'])('首个 Esc 关闭失败可重试，%s 换代后可再次关闭', async boundary => {
  const f = fixture(); f.push(capture());
  let reject!: (error: Error) => void;
  const rejected = new Promise<void>((_, r) => { reject = r; });
  f.invoke.mockImplementation((_name, args) => args?.command === 'closePadOnEscape' ? rejected : Promise.resolve());
  const count = () => f.invoke.mock.calls.filter(([, args]) => args?.command === 'closePadOnEscape').length;
  f.key(true, 27, 'Escape', true); expect(count()).toBe(0);
  f.key(true, 27, 'Escape'); expect(count()).toBe(1);
  f.push({ ...capture(2), epoch: 1 }); // 同一会话中的普通状态更新不重置关闭标记。
  f.key(true, 27, 'Escape'); expect(count()).toBe(1);
  reject(new Error('测试关闭失败')); await Promise.resolve();
  f.invoke.mockResolvedValue(undefined);
  f.key(true, 27, 'Escape'); expect(count()).toBe(2);
  f.push({ ...capture(3), generation: boundary === 'generation' ? 2 : 1, epoch: boundary === 'epoch' ? 2 : 1 });
  f.key(true, 27, 'Escape'); expect(count()).toBe(3);
});

it('预览窗口拦截映射键，Esc 关闭和诊断由原生处理', () => {
  for (const [label, hash] of [['preview', ''], [undefined, '#/preview']] as const) {
    const f = fixture(label, hash); f.push(capture());
    expect(f.key(true, 27, 'Escape')).toBe(true);
    expect(f.key(false, 27, 'Escape')).toBe(false);
    expect(f.key(true, 76, 'KeyL')).toBe(true);
    expect(f.invoke.mock.calls).toEqual([['host_pad_capture_state']]);
  }
});

it('浮窗将 pointercancel 交给手势处理，其他窗口仍直接请求宿主取消', () => {
  for (const [label, hash, shouldCancel] of [
    ['main', '', true], ['preview', '', true], [undefined, '#/preview', true],
    ['other', '', true], ['main', '#/pad', true], ['pad', '#/preview', false], [undefined, '#/pad', false],
  ] as const) {
    const f = fixture(label, hash);
    f.listeners.get('pointercancel')!({ pointerId: 2 });
    expect(f.invoke.mock.calls.slice(1), `label=${label} hash=${hash}`).toEqual(shouldCancel
      ? [['host_input', { command: 'cancel', payload: {} }]] : []);
  }
});

it('只用最新快照拦截绑定键，待机恢复网页输入', async () => {
  const f = fixture();
  expect(f.invoke).toHaveBeenCalledWith('host_pad_capture_state');
  expect(f.key(true, 27, 'Escape')).toBe(false);
  f.push(capture(3)); f.resolve(capture(1, [])); await Promise.resolve();
  expect(f.key(true, 27, 'Escape')).toBe(true);
  f.push(capture(4, [76]));
  expect(f.key(true, 27, 'Escape')).toBe(false);
  expect(f.key(true, 76, 'KeyL')).toBe(true);
  f.push(capture(5, []));
  expect(f.key(true, 76, 'KeyL')).toBe(false);
});

it('IME 229 按物理键位置匹配，常规输入使用 Windows VK', () => {
  const samples: [number, string][] = [[65,'KeyA'],[38,'ArrowUp'],[49,'Digit1'],[187,'Equal'],[189,'Minus'],[107,'NumpadAdd'],[109,'NumpadSubtract'],[97,'Numpad1'],[13,'Enter'],[32,'Space'],[191,'Slash']];
  for (const [vk, code] of samples) for (const bound of [true, false]) {
    const f = fixture(); f.push(capture(1, bound ? [vk] : []));
    for (const native of [vk, 229]) for (const down of [true, false]) expect(f.key(down, native, code)).toBe(bound);
    expect(f.key(true, 229, 'Unidentified')).toBe(false);
    expect(f.key(true, 80, code)).toBe(false);
  }
});
