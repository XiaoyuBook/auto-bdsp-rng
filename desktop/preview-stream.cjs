const http = require('node:http');

const PREVIEW_SCHEME = 'bdsp-preview';
const PREVIEW_PRIVILEGES = {
  standard: true,
  secure: true,
  supportFetchAPI: true,
  corsEnabled: true,
  stream: true,
};

function createPreviewStream({ getVideo, requestImpl = http.request }) {
  const active = new Set();

  function urlFor(video) {
    if (!video?.sourceId) return undefined;
    return `${PREVIEW_SCHEME}://live/${encodeURIComponent(video.sourceId)}`;
  }

  function closeAll() {
    for (const close of [...active]) close();
    active.clear();
  }

  function closeExcept(sourceId) {
    for (const close of [...active]) {
      if (close.sourceId !== sourceId) close();
    }
  }

  function reject(status, message = '') {
    return new Response(message, {
      status,
      headers: { 'Cache-Control': 'no-store', 'Content-Type': 'text/plain; charset=utf-8' },
    });
  }

  async function handle(request) {
    if (request.method && request.method !== 'GET') return reject(405, 'Method Not Allowed');
    let parsed;
    try {
      parsed = new URL(request.url);
    } catch {
      return reject(400, 'Invalid preview URL');
    }
    if (parsed.protocol !== `${PREVIEW_SCHEME}:` || parsed.hostname !== 'live') {
      return reject(404, 'Not Found');
    }
    let session;
    try {
      session = decodeURIComponent(parsed.pathname.replace(/^\/+/, ''));
    } catch {
      return reject(400, 'Invalid session');
    }
    if (!session) return reject(404, 'Missing session');
    const video = getVideo();
    if (!video || !video.baseUrl || !video.token || !video.session) {
      return reject(404, 'No active video');
    }
    if (video.session !== session) {
      return reject(409, 'Video session changed');
    }
    const upstreamUrl = new URL('/preview', video.baseUrl);
    upstreamUrl.search = new URLSearchParams({ session }).toString();

    return new Promise((resolve) => {
      let settled = false;
      let closed = false;
      let upstreamRes = null;
      let streamController = null;

      const finishResolve = (response) => {
        if (settled) return;
        settled = true;
        resolve(response);
      };

      const cleanup = () => {
        if (closed) return;
        closed = true;
        active.delete(cleanup);
        request.signal?.removeEventListener('abort', cleanup);
        if (upstreamRes && !upstreamRes.destroyed) upstreamRes.destroy();
        if (!upstreamReq.destroyed) upstreamReq.destroy();
        if (streamController) {
          try { streamController.close(); } catch {}
          streamController = null;
        }
      };
      cleanup.sourceId = session;

      const upstreamReq = requestImpl(upstreamUrl, {
        method: 'GET',
        headers: {
          Authorization: `Bearer ${video.token}`,
          Accept: 'multipart/x-mixed-replace, image/jpeg, */*',
        },
      });
      upstreamReq.setTimeout(0);
      upstreamReq.on('socket', (socket) => socket.setNoDelay(true));
      active.add(cleanup);

      if (request.signal?.aborted) {
        cleanup();
        finishResolve(reject(499, 'Client Closed Request'));
        return;
      }
      request.signal?.addEventListener('abort', cleanup, { once: true });

      upstreamReq.on('error', () => {
        cleanup();
        finishResolve(reject(502, 'Preview stream unavailable'));
      });

      upstreamReq.on('response', (res) => {
        upstreamRes = res;
        const status = res.statusCode || 502;
        const contentType = res.headers['content-type'] || '';
        if (status !== 200 || !contentType.toLowerCase().startsWith('multipart/x-mixed-replace')) {
          res.resume();
          cleanup();
          finishResolve(reject(status === 200 ? 502 : status, 'Preview stream rejected'));
          return;
        }
        const body = new ReadableStream({
          start(controller) {
            streamController = controller;
            res.on('data', (chunk) => {
              if (closed) return;
              try {
                controller.enqueue(chunk);
                if (controller.desiredSize !== null && controller.desiredSize <= 0) {
                  res.pause();
                }
              } catch {
                cleanup();
              }
            });
            res.on('end', () => {
              cleanup();
            });
            res.on('error', () => {
              cleanup();
            });
            res.on('close', () => {
              cleanup();
            });
          },
          pull() {
            if (!closed && upstreamRes && upstreamRes.isPaused()) {
              upstreamRes.resume();
            }
          },
          cancel() {
            cleanup();
          },
        });

        finishResolve(new Response(body, {
          status: 200,
          headers: {
            'Content-Type': contentType,
            'Cache-Control': 'no-store, no-cache, must-revalidate',
            'Pragma': 'no-cache',
            'Access-Control-Allow-Origin': '*',
          },
        }));
      });

      upstreamReq.end();
    });
  }

  return {
    scheme: PREVIEW_SCHEME,
    privileges: PREVIEW_PRIVILEGES,
    urlFor,
    handle,
    closeAll,
    closeExcept,
    activeCount: () => active.size,
  };
}

module.exports = { PREVIEW_SCHEME, PREVIEW_PRIVILEGES, createPreviewStream };
