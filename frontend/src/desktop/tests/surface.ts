import { createRoot } from 'react-dom/client';
import { vi } from 'vitest';

// Node 环境只模拟 ReactDOM 需要的宿主节点和画布。图片就绪由测试逐帧触发。
export function mountSurface(hash = '') {
  const drawImage = vi.fn();
  const context = {
    setTransform: vi.fn(), clearRect: vi.fn(), fillRect() {}, drawImage,
    beginPath() {}, moveTo() {}, lineTo() {}, stroke() {}, strokeRect() {}, setLineDash() {},
    fillText() {}, measureText: (text: string) => ({ width: 7 * text.length }),
  };
  const doc = Object.assign(new EventTarget(), { hidden: false });
  const nodes: HTMLElement[] = [];
  const element = (tag: string) => {
    const attrs = new Map<string, string>();
    const node = Object.assign(new EventTarget(), {
      ownerDocument: doc, nodeType: 1, tagName: tag.toUpperCase(), nodeName: tag.toUpperCase(),
      options: [], style: { setProperty() {}, removeProperty() {} },
      setAttribute(k: string, v: string) { attrs.set(k, v); },
      getAttribute: (k: string) => attrs.get(k) ?? null,
      removeAttribute(k: string) { attrs.delete(k); },
      setAttributeNS() {},
      appendChild(child: { parentNode: HTMLElement | null }) { child.parentNode = node; },
      removeChild(child: { parentNode: HTMLElement | null }) { child.parentNode = null; },
      insertBefore(child: { parentNode: HTMLElement | null }) { child.parentNode = node; },
      getContext: () => context, focus() {}, setPointerCapture() {},
      getBoundingClientRect: () => ({ x: 0, y: 0, left: 0, top: 0, width: 384, height: 216 }),
      scrollHeight: 1000, clientHeight: 100, scrollTop: 0,
    }) as unknown as HTMLElement;
    nodes.push(node);
    return node;
  };
  Object.assign(doc, {
    body: Object.assign(element('body'), { classList: { remove() {} } }),
    createElement: element,
    createElementNS: (_: string, tag: string) => element(tag),
    createTextNode: (text: string) => ({ nodeType: 3, nodeValue: text }),
  });
  vi.stubGlobal('IS_REACT_ACT_ENVIRONMENT', true);
  vi.stubGlobal('document', doc);
  vi.stubGlobal('location', { hash });
  vi.stubGlobal('window', Object.assign(new EventTarget(), {
    document: doc, setTimeout, clearTimeout, innerWidth: 1280, innerHeight: 720,
    HTMLIFrameElement: class {},
    matchMedia: () => Object.assign(new EventTarget(), { matches: true }),
  }));
  vi.stubGlobal('ResizeObserver', class {
    constructor(private notify: (entries: { contentRect: { width: number; height: number } }[]) => void) {}
    observe() { this.notify([{ contentRect: { width: 384, height: 216 } }]); }
    disconnect() {}
  });
  const images: HTMLImageElement[] = [];
  vi.stubGlobal('Image', class {
    constructor() { images.push(this as unknown as HTMLImageElement); }
  });
  const container = document.createElement('div');
  // 事件交给 ReactDOM 的委托监听器，目标使用实际挂载的节点。
  function dispatch(target: HTMLElement, type: string, fields: Record<string, unknown> = {}) {
    const event = Object.assign(new Event(type, { bubbles: true }), fields);
    Object.defineProperty(event, 'target', { value: target });
    container.dispatchEvent(event);
  }
  return { root: createRoot(container), images, drawImage, context, nodes, dispatch };
}
