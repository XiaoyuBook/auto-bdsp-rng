// 只安装在基准窗口。计数器不保留图片、画布、回调或 Blob 引用。
(() => {
  const probe = window.bench = { urls: 0, listeners: 0, paints: 0 };
  const create = URL.createObjectURL;
  const revoke = URL.revokeObjectURL;
  const urls = new Set();
  URL.createObjectURL = function (blob) {
    const url = create.call(this, blob);
    urls.add(url);
    probe.urls = urls.size;
    return url;
  };
  URL.revokeObjectURL = function (url) {
    revoke.call(this, url);
    urls.delete(url);
    probe.urls = urls.size;
  };
  for (const target of [window, document]) {
    const add = target.addEventListener;
    const remove = target.removeEventListener;
    const listeners = new WeakMap();
    const key = (type, options) => `${type}/${!!(options === true || options?.capture)}`;
    target.addEventListener = function (type, listener, options) {
      add.call(this, type, listener, options);
      if (!listener || options?.once || options?.signal) return;
      const types = listeners.get(listener) ?? new Set();
      if (!types.has(key(type, options))) probe.listeners++;
      types.add(key(type, options));
      listeners.set(listener, types);
    };
    target.removeEventListener = function (type, listener, options) {
      remove.call(this, type, listener, options);
      if (listeners.get(listener)?.delete(key(type, options))) probe.listeners--;
    };
  }
  const draw = CanvasRenderingContext2D.prototype.drawImage;
  CanvasRenderingContext2D.prototype.drawImage = function (...args) {
    draw.apply(this, args);
    probe.paints++;
  };
  // 测试交互只来自页面内调用，真实桌面输入不进入业务命令。
  for (const type of ['pointerdown', 'mousedown', 'click', 'keydown']) {
    window.addEventListener(type, event => {
      if (event.isTrusted) {
        event.preventDefault();
        event.stopImmediatePropagation();
      }
    }, true);
  }
})();
