import type { PreviewFrame } from '../contract/types';

// 同一来源重进编辑页也会建立新会话。用对象身份区分旧回调，样例和独窗帧无需登记。
const owners = new WeakMap<PreviewFrame, FrameEdit>();

/** 一个编辑画布的原图引用。交付和解码都不能代替实际绘制确认。 */
export class FrameEdit {
  candidate?: PreviewFrame;
  painted?: PreviewFrame;
  decoding = false;
  private readonly used = new Map<string, number>();
  private drained?: () => void;

  accept(frame: PreviewFrame) {
    this.candidate = frame;
    this.decoding = true;
    owners.set(frame, this);
  }

  /** SPEC-27/30：手势和按钮可能共用同一帧，最后一个调用落定才能从清单中删除。 */
  hold(frame: PreviewFrame) {
    const id = String(frame.frameId);
    this.used.set(id, (this.used.get(id) ?? 0) + 1);
    return () => {
      const count = this.used.get(id)! - 1;
      if (count) this.used.set(id, count);
      else this.used.delete(id);
      if (!this.used.size) this.drained?.();
    };
  }

  keep() {
    const ids = new Set(this.used.keys());
    if (this.painted) ids.add(String(this.painted.frameId));
    if (this.candidate) ids.add(String(this.candidate.frameId));
    return [...ids].join(',');
  }

  /** 清帧会撤销绘制资格，静止画面恢复后也需要重新获取首帧。 */
  clear() {
    this.candidate = this.painted = undefined;
    this.decoding = false;
  }

  /** 离页后，已发出的保存或识别仍须等业务回执。 */
  close() {
    this.clear();
    if (this.used.size) return new Promise<void>(resolve => { this.drained = resolve; });
  }
}

/** 在指针、键盘或按钮事件内同步登记，返回本次操作的释放函数。 */
export function holdFrame(frame?: PreviewFrame) {
  return frame && owners.get(frame)?.hold(frame);
}

export function canPaint(frame: PreviewFrame) {
  const owner = owners.get(frame);
  return !owner || owner.candidate === frame || owner.painted === frame;
}

/** 慢解码期间只接收这一张，失败后允许静止源从同一序号重新取图。 */
export function finishDecode(frame: PreviewFrame, success: boolean) {
  const owner = owners.get(frame);
  if (owner?.candidate !== frame) return;
  owner.decoding = false;
  if (!success) owner.candidate = undefined;
}

export function confirmPaint(frame: PreviewFrame) {
  const owner = owners.get(frame);
  if (owner) owner.painted = frame;
}

export function clearPaint(frame: PreviewFrame) {
  const owner = owners.get(frame);
  if (owner?.painted === frame) owner.painted = undefined;
}
