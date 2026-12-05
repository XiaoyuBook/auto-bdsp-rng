// 启动页只使用宿主命令和生产预览协议。
const request = (command, payload = {}) => window.__TAURI__.core.invoke('host_request', { command, payload });
const byId = (id) => document.getElementById(id);
const frame = byId('frame');
const origin = 'http://bdsp-preview.localhost';
let generation;
let frozen = false;
let shown;
let revision = 0;

function clearFrame() {
  frame.hidden = true;
  frame.removeAttribute('src');
  if (shown) URL.revokeObjectURL(shown);
  shown = undefined;
}

function show(url) {
  clearFrame();
  shown = url;
  frame.src = url;
  frame.hidden = false;
}

async function refresh() {
  try {
    if (generation && !frozen && !document.hidden) {
      const token = revision;
      const response = await fetch(`${origin}/live/${generation}`);
      if (response.ok) {
        const blob = await response.blob();
        if (token === revision) {
          show(URL.createObjectURL(blob));
          byId('status').textContent = `帧 ${response.headers.get('X-Frame-Seq') ?? ''}`;
        }
      } else if (response.status === 409 && token === revision) {
        generation = undefined;
        clearFrame();
      }
    }
  } finally {
    window.setTimeout(() => refresh().catch(() => {}), 100);
  }
}

function bind(id, action) {
  byId(id).addEventListener('click', () => Promise.resolve().then(action).catch((err) => {
    byId('status').textContent = String(err);
  }));
}

if (location.hash === '#/pad') {
  byId('player').hidden = true;
  byId('overlay').hidden = false;
  bind('close', () => request('controller.closeGamepad'));
  const drag = byId('drag');
  let origin;
  drag.addEventListener('pointerdown', (event) => {
    origin = { x: event.screenX, y: event.screenY, id: String(event.timeStamp) };
    drag.setPointerCapture(event.pointerId);
  });
  drag.addEventListener('pointermove', (event) => {
    if (origin) request('pad.move', { dx: event.screenX - origin.x, dy: event.screenY - origin.y, dragId: origin.id }).catch(() => {});
  });
  drag.addEventListener('lostpointercapture', () => { origin = undefined; });
} else {
  bind('start', async () => {
    ({ generation } = await request('demo.start'));
    revision += 1;
    frozen = false;
  });
  bind('stop', async () => {
    await request('demo.stop');
    revision += 1;
    generation = undefined;
    clearFrame();
    byId('status').textContent = '已停止';
  });
  bind('freeze', async () => {
    const { url } = await request('demo.freeze');
    revision += 1;
    frozen = true;
    show(url);
    byId('status').textContent = '定格';
  });
  bind('resume', async () => {
    ({ generation } = await request('demo.generation'));
    revision += 1;
    frozen = false;
  });
  bind('preview', () => request('preview.open'));
  bind('pad', () => request('controller.openGamepad'));
  if (location.hash === '#/preview') {
    request('demo.generation').then((value) => { generation = value.generation; }).catch(() => {});
  }
  refresh().catch(() => {});
}
