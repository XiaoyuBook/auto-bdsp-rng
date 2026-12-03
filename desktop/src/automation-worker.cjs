const { spawn } = require('node:child_process');

const MAX_LINE_BYTES = 64 * 1024 * 1024;
const STATUSES = new Set(['completed', 'stopped', 'failed']);
const errorMessage = reason => reason?.message || String(reason);

function startWorker(config, {
  executable,
  request = async () => { throw new Error('未知自动流程请求。'); },
  event = () => {},
  signal,
  spawnProcess = spawn,
  startupTimeoutMs = 30_000,
  stopTimeoutMs = 2_000,
  maxLineBytes = MAX_LINE_BYTES,
} = {}) {
  const args = ['--role', 'automation', '--run', '--parent-pid', String(process.pid)];
  const unavailable = (status, message) => {
    const done = Promise.resolve({ status, message });
    return { done, stop: () => done, send: () => false };
  };
  if (signal?.aborted) return unavailable('stopped', errorMessage(signal.reason ?? '用户停止'));

  let child;
  try {
    child = spawnProcess(executable, args, {
      windowsHide: true, stdio: ['pipe', 'pipe', 'pipe'], env: { ...process.env, OPENCV_LOG_LEVEL: 'ERROR' },
    });
  } catch (error) {
    return unavailable('failed', errorMessage(error));
  }

  const requests = new AbortController();
  const pendingRequests = new Set();
  const decoder = new TextDecoder('utf-8', { fatal: true });
  let protocolReady = false;
  let configured = false;
  let closed = false;
  let stopReason;
  let failure;
  let terminal;
  let diagnostic = '';
  let fragments = [];
  let lineLength = 0;
  let closeTimer;
  let resolveDone;
  const done = new Promise(resolve => { resolveDone = resolve; });
  const startupTimer = setTimeout(() => fail('自动流程运行时启动超时。'), startupTimeoutMs);

  function kill() { if (!closed) child.kill(); }

  function scheduleKill() {
    closeTimer ??= setTimeout(kill, stopTimeoutMs);
  }

  function endInput() {
    if (!child.stdin.destroyed && !child.stdin.writableEnded) child.stdin.end();
  }

  function write(message) {
    if (closed || child.stdin.destroyed || child.stdin.writableEnded) return false;
    child.stdin.write(JSON.stringify(message) + '\n');
    return true;
  }

  function abortRequests(message) {
    if (!requests.signal.aborted) requests.abort(new Error(message));
  }

  function fail(message) {
    failure ??= message;
    clearTimeout(startupTimer);
    abortRequests(failure);
    endInput();
    kill();
  }

  function stop(reason = '用户停止') {
    if (closed || stopReason || terminal || failure) return done;
    stopReason = errorMessage(reason) || '用户停止';
    clearTimeout(startupTimer);
    abortRequests(stopReason);
    scheduleKill();
    if (!configured || !write({ command: 'stop', reason: stopReason })) endInput();
    return done;
  }

  function externalStop() { void stop(signal.reason); }

  function send(message) {
    if (!configured || stopReason || terminal || failure || message?.event !== 'battle' || typeof message.scriptId !== 'string') return false;
    return write({ event: 'battle', scriptId: message.scriptId });
  }

  function respond(message) {
    if (stopReason || terminal || failure || closed) return;
    const { id, method, params } = message;
    if (!Number.isSafeInteger(id) || id <= 0 || typeof method !== 'string' || !method || pendingRequests.has(id)) {
      throw new Error('自动流程返回无效请求。');
    }
    pendingRequests.add(id);
    void (async () => {
      try {
        if (requests.signal.aborted) return;
        const result = await request(method, params, requests.signal);
        if (!requests.signal.aborted) write({ id, result: result ?? null });
      } catch (error) {
        if (!requests.signal.aborted) write({ id, error: errorMessage(error) || '自动流程请求失败。' });
      } finally {
        pendingRequests.delete(id);
      }
    })().catch(error => fail(errorMessage(error)));
  }

  function receive(message) {
    if (failure || terminal) return;
    if (!message || typeof message.event !== 'string') throw new Error('自动流程返回无效数据。');
    if (!protocolReady) {
      if (stopReason) return;
      if (message.event === 'runtime.fatal') throw new Error(message.message || '自动流程运行时出错。');
      if (message.event !== 'runtime.ready' || message.protocol !== 1 || message.role !== 'automation') {
        throw new Error('自动流程运行时协议版本不匹配。');
      }
      protocolReady = true;
      clearTimeout(startupTimer);
      configured = true;
      if (!write(config)) throw new Error('无法向自动流程发送配置。');
      return;
    }
    if (message.event === 'runtime.fatal') throw new Error(message.message || '自动流程运行时出错。');
    if (message.event === 'runtime.ready') throw new Error('自动流程重复发送协议握手。');
    if (message.event === 'request') { respond(message); return; }
    if (message.event === 'done' || message.event === 'result') {
      if (message.event === 'done' && !STATUSES.has(message.status)) throw new Error('自动流程返回无效结束状态。');
      terminal = message.event === 'result'
        ? { status: 'completed', result: message.result }
        : { status: message.status, ...(typeof message.message === 'string' && { message: message.message }),
          ...(Object.hasOwn(message, 'result') && { result: message.result }) };
      abortRequests(terminal.message || '自动流程已结束。');
      endInput();
      scheduleKill();
      return;
    }
    if (!stopReason || message.event === 'log') {
      const delivery = event(message);
      if (delivery?.then) void Promise.resolve(delivery).catch(error => { if (!closed) fail(errorMessage(error)); });
    }
  }

  child.stdout.on('data', chunk => {
    if (closed || failure || terminal) return;
    if (!Buffer.isBuffer(chunk)) chunk = Buffer.from(chunk);
    try {
      let start = 0;
      while (start < chunk.length && !failure && !terminal) {
        const end = chunk.indexOf(0x0a, start);
        const part = chunk.subarray(start, end < 0 ? chunk.length : end);
        lineLength += part.length;
        if (lineLength > maxLineBytes) throw new Error('自动流程响应超过限制。');
        if (part.length) fragments.push(part);
        if (end < 0) return;
        let message;
        try {
          const line = fragments.length === 1 ? fragments[0] : Buffer.concat(fragments, lineLength);
          message = JSON.parse(decoder.decode(line));
        } catch {
          throw new Error('自动流程返回无效数据。');
        }
        fragments = [];
        lineLength = 0;
        start = end + 1;
        receive(message);
      }
    } catch (error) {
      fragments = [];
      fail(errorMessage(error));
    }
  });
  child.stderr.setEncoding('utf8');
  child.stderr.on('data', chunk => { diagnostic = (diagnostic + chunk).slice(-4000); });
  child.stdin.on('error', error => { if (!stopReason && !terminal && !closed) fail(errorMessage(error)); });
  child.once('error', error => { if (!closed) fail(errorMessage(error)); });
  child.once('close', (code, exitSignal) => {
    closed = true;
    clearTimeout(startupTimer);
    clearTimeout(closeTimer);
    signal?.removeEventListener('abort', externalStop);
    abortRequests('自动流程运行时已关闭。');
    fragments = [];
    if (stopReason) { resolveDone({ status: 'stopped', message: stopReason }); return; }
    if (failure) { resolveDone({ status: 'failed', message: failure }); return; }
    if (terminal && code === 0) { resolveDone(terminal); return; }
    const exit = code ?? exitSignal ?? '未知';
    resolveDone({ status: 'failed', message: diagnostic.trim() || `自动流程运行时退出（${exit}）。` });
  });
  signal?.addEventListener('abort', externalStop, { once: true });
  if (signal?.aborted) externalStop();

  return { done, stop, send };
}

module.exports = { startWorker };
