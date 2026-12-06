import { expect, it } from 'vitest';
import { liveFrameIdentity } from './live-preview';
import { frameIdentity } from '../lib/frames';

it('预览解析独立的帧号和顺序号，OCR 请求传递完整 u64 字符串', () => {
  const headers = new Headers({ 'X-Frame-Key': '18446744073709551612', 'X-Frame-Seq': '9007199254740993' });
  const identity = liveFrameIdentity(headers)!;
  expect(identity).toEqual({ frameId: '18446744073709551612', frameSequence: '9007199254740993' });
  const frame = { ...identity, sourceId: '8', sourceWidth: 2, sourceHeight: 2, ts: 0, url: 'blob:fixture' };
  expect(frameIdentity(frame)).toEqual({ frameId: '18446744073709551612', sourceId: '8' });
  headers.set('X-Frame-Key', '18446744073709551616');
  expect(liveFrameIdentity(headers)).toBeNull();
  headers.delete('X-Frame-Key');
  expect(liveFrameIdentity(headers)).toBeNull();
});
