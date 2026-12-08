// 手柄动作由宿主设备事件驱动。WebView 根据当前映射拦截网页输入，并处理前台关闭快捷键。
(() => {
  let state = { revision: -1, generation: 0, epoch: 0, keys: new Set() };
  let closeRequested = false;
  window.__bdspPadCapture = next => {
    if (!next || !Number.isSafeInteger(next.revision) || next.revision <= state.revision
      || !Number.isSafeInteger(next.generation) || !Number.isSafeInteger(next.epoch) || !Array.isArray(next.keys)) return;
    if (next.generation !== state.generation || next.epoch !== state.epoch) closeRequested = false;
    state = { ...next, keys: new Set(next.keys) };
  };

  // IME 将 keyCode 标为 VK_PROCESSKEY 时按物理位置识别，沿用常规按键的绑定。
  const imeVK = {
    Escape: 27, Backspace: 8, Tab: 9, Enter: 13, NumpadEnter: 13, Space: 32,
    PageUp: 33, PageDown: 34, End: 35, Home: 36, ArrowLeft: 37, ArrowUp: 38, ArrowRight: 39, ArrowDown: 40,
    Insert: 45, Delete: 46, NumpadMultiply: 106, NumpadAdd: 107, NumpadSubtract: 109, NumpadDecimal: 110, NumpadDivide: 111,
    Semicolon: 186, Equal: 187, Comma: 188, Minus: 189, Period: 190, Slash: 191, Backquote: 192,
    BracketLeft: 219, Backslash: 220, BracketRight: 221, Quote: 222, IntlBackslash: 226,
  };
  function virtualKey(event) {
    if (event.keyCode !== 229) return event.keyCode;
    const code = event.code;
    if (/^Key[A-Z]$/.test(code)) return code.charCodeAt(3);
    if (/^Digit[0-9]$/.test(code)) return code.charCodeAt(5);
    if (/^Numpad[0-9]$/.test(code)) return 96 + Number(code.slice(6));
    return imeVK[code];
  }

  const request = (command, payload) => window.__TAURI_INTERNALS__.invoke('host_input', { command, payload });
  function isWindow(name) {
    const label = window.__TAURI_INTERNALS__.metadata?.currentWindow?.label;
    return label ? label === name : window.location?.hash === `#/${name}`;
  }
  function key(event, down) {
    if (!event.isTrusted) return;
    const vk = virtualKey(event);
    const preview = isWindow('preview');
    if (state.keys.has(vk) && (down || vk !== 27)) {
      event.preventDefault();
      event.stopImmediatePropagation();
      if (!preview && vk === 27 && down && !event.repeat && !closeRequested) {
        closeRequested = true;
        const { generation, epoch } = state;
        void request('closePadOnEscape', { generation, epoch }).catch(() => {
          if (generation === state.generation && epoch === state.epoch) closeRequested = false;
        });
      }
    }
    // 每次真实轻点仅按类别计数，持续按住产生的自动重复不计入诊断。
    if (!preview && state.keys.size && down && !event.repeat && (event.code === 'KeyL' || event.code === 'Escape')) {
      void request('padKeydown', { shortcut: event.code === 'Escape' }).catch(() => {});
    }
  }
  document.addEventListener('keydown', event => key(event, true), true);
  document.addEventListener('keyup', event => key(event, false), true);
  document.addEventListener('pointercancel', () => {
    // 浮窗手势按所属 pointerId 取消，避免其他触点误清宿主拖动基点。
    if (!isWindow('pad')) void request('cancel', {}).catch(() => {});
  }, true);
  void window.__TAURI_INTERNALS__.invoke('host_pad_capture_state').then(window.__bdspPadCapture).catch(() => {});
})();
