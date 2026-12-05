// 只上报焦点类别、组合态和指针取消。所有按键仍由原生钩子处理。
(() => {
  let typing = false;
  let ime = false;
  let pending = Promise.resolve();
  function send(command, payload = {}) {
    pending = pending.then(() => window.__TAURI_INTERNALS__.invoke('host_input', { command, payload })).catch(() => {});
  }
  function report() {
    send('state', { typingInInput: typing, ime });
  }
  function refreshTyping() {
    const el = document.activeElement;
    const next = Boolean(el && (el.isContentEditable || el.matches(
      'textarea, select, input:not([type=checkbox]):not([type=radio]):not([type=button]):not([type=submit]):not([type=range]), [role=textbox]'
    )));
    if (typing !== next) {
      typing = next;
      report();
    }
  }
  document.addEventListener('focusin', refreshTyping, true);
  document.addEventListener('focusout', () => queueMicrotask(refreshTyping), true);
  document.addEventListener('compositionstart', () => { ime = true; report(); }, true);
  document.addEventListener('compositionend', () => { ime = false; report(); }, true);
  document.addEventListener('pointercancel', () => send('cancel'), true);
  window.addEventListener('blur', () => {
    if (ime) { ime = false; report(); }
    send('cancel');
  });
  window.addEventListener('focus', refreshTyping);
})();
