import { useEffect, useRef, type MouseEvent, type PointerEvent } from 'react';

type Point = { x: number; y: number };
type Gesture = { pointer: number; button: number; origin: Point; dragId: string; moved: boolean; sent?: Point };
type Actions = {
  point(event: PointerEvent<HTMLElement>): Point;
  move(dx: number, dy: number, dragId: string): void | Promise<void>;
  reset(): void | Promise<void>;
  toggle(): void;
  close(): void;
  lostCapture?(): void;
};

let nextDrag = 0;

/** 两种浮窗共用手势。仅右键产生从按下点累计的位移，单位为逻辑像素。 */
export function usePadGestures(actions: Actions, visible = true) {
  const current = useRef<Gesture | null>(null);
  const pending = useRef<Point | null>(null);
  const frame = useRef<number | null>(null);
  const motion = useRef(Promise.resolve());
  const generation = useRef(0);
  const latest = useRef(actions);
  latest.current = actions;

  const stopFrame = () => {
    if (frame.current !== null) cancelAnimationFrame(frame.current);
    frame.current = null;
  };
  const cancel = () => {
    stopFrame();
    pending.current = null;
    current.current = null;
    generation.current++;
  };
  useEffect(() => {
    if (!visible) return;
    window.addEventListener('blur', cancel);
    return () => {
      window.removeEventListener('blur', cancel);
      cancel();
    };
  }, [visible]);

  const enqueue = (action: () => void | Promise<void>) => {
    const epoch = generation.current;
    // 已发送的收尾位移必须先结束，后一次右键单击才可复位。
    motion.current = motion.current.then(() => {
      if (generation.current === epoch) return action();
    }).catch(() => {});
  };
  const flush = () => {
    stopFrame();
    const gesture = current.current;
    const delta = pending.current;
    pending.current = null;
    if (!gesture || !delta || (gesture.sent?.x === delta.x && gesture.sent.y === delta.y)) return;
    gesture.sent = delta;
    enqueue(() => latest.current.move(delta.x, delta.y, gesture.dragId));
  };
  const track = (gesture: Gesture, event: PointerEvent<HTMLElement>) => {
    const { x, y } = latest.current.point(event);
    const delta = { x: Math.trunc(x - gesture.origin.x), y: Math.trunc(y - gesture.origin.y) };
    if (delta.x || delta.y) gesture.moved = true;
    if (gesture.moved) pending.current = delta;
  };

  return {
    onPointerDown(event: PointerEvent<HTMLElement>) {
      if (current.current || event.button < 0 || event.button > 2) return;
      event.preventDefault();
      const right = event.button === 2;
      current.current = {
        pointer: event.pointerId,
        button: event.button,
        origin: right ? actions.point(event) : { x: 0, y: 0 },
        dragId: right ? `${Date.now()}-${++nextDrag}` : '',
        moved: false,
      };
      event.currentTarget.setPointerCapture(event.pointerId);
    },
    onPointerMove(event: PointerEvent<HTMLElement>) {
      const gesture = current.current;
      if (!gesture || gesture.pointer !== event.pointerId || gesture.button !== 2) return;
      if (!(event.buttons & 2)) { cancel(); return; }
      track(gesture, event);
      if (pending.current && frame.current === null) frame.current = requestAnimationFrame(flush);
    },
    onPointerUp(event: PointerEvent<HTMLElement>) {
      const gesture = current.current;
      if (!gesture || gesture.pointer !== event.pointerId || gesture.button !== event.button) return;
      if (gesture.button === 2) {
        track(gesture, event);
        flush();
      }
      current.current = null;
      if (event.currentTarget.hasPointerCapture(event.pointerId)) event.currentTarget.releasePointerCapture(event.pointerId);
      if (gesture.button === 0) actions.toggle();
      else if (gesture.button === 1) { cancel(); actions.close(); }
      else if (!gesture.moved) enqueue(() => latest.current.reset());
    },
    onPointerCancel(event: PointerEvent<HTMLElement>) {
      if (current.current && current.current.pointer === event.pointerId) cancel();
    },
    onLostPointerCapture(event: PointerEvent<HTMLElement>) {
      // 其他触点的捕获丢失不能取消正在进行的手势或请求宿主归中。
      if (!current.current || current.current.pointer !== event.pointerId) return;
      cancel();
      actions.lostCapture?.();
    },
    onContextMenu(event: MouseEvent<HTMLElement>) { event.preventDefault(); },
    onAuxClick(event: MouseEvent<HTMLElement>) { event.preventDefault(); },
  };
}
