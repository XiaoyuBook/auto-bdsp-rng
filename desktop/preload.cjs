const { contextBridge, ipcRenderer } = require('electron');

function subscribe(listener) {
  if (typeof listener !== 'function') throw new TypeError('事件订阅需要监听函数。');
  let disposed = false;
  let sequence;
  const queue = [];
  const receive = message => {
    if (message.sequence <= sequence) return;
    sequence = message.sequence;
    listener(message.event);
  };
  const onEvent = (_ipcEvent, message) => {
    if (sequence === undefined) queue.push(message);
    else receive(message);
  };
  ipcRenderer.on('backend:event', onEvent);
  const dispose = () => {
    disposed = true;
    queue.length = 0;
    ipcRenderer.removeListener('backend:event', onEvent);
  };
  void ipcRenderer.invoke('backend:snapshot').then(snapshot => {
    if (disposed) return;
    sequence = snapshot.sequence;
    for (const event of snapshot.events) listener(event);
    for (const message of queue) receive(message);
    queue.length = 0;
  }, error => {
    if (disposed) return;
    dispose();
    listener({ type: 'hello', sample: false, version: '', runtimeError: `桌面会话不可用：${error.message}` });
  });
  return dispose;
}

contextBridge.exposeInMainWorld('desktop', {
  request: (command, payload) => ipcRenderer.invoke('backend:request', command, payload),
  subscribe,
  openPreview: () => ipcRenderer.invoke('backend:open-preview'),
});
