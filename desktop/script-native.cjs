const { spawn } = require('node:child_process');

// The script host owns the interpreter. Controller messages still pass through
// the desktop's one existing controller and its exclusive lease.
function runNative(executable, config, handlers) {
  const child = spawn(executable, ['--role', 'script', '--run', '--parent-pid', String(process.pid)], {
    windowsHide: true, stdio: ['pipe', 'pipe', 'pipe'], env: { ...process.env, OPENCV_LOG_LEVEL: 'ERROR' },
  });
  let stderr = '';
  let pending = '';
  let ready = false;
  let stopping = false;
  let result;
  let error;
  let killTimer;
  let pipeline = Promise.resolve();
  let pendingPause = false;
  let resumeReply;
  const startupTimer = setTimeout(() => fail(new Error('原生脚本启动或预检超时。')), 15_000);

  function fail(reason) {
    error ??= reason;
    child.kill();
  }

  function write(message) {
    if (!child.stdin.destroyed && !child.stdin.writableEnded) child.stdin.write(JSON.stringify(message) + '\n');
  }

  function stop() {
    if (stopping) return;
    stopping = true;
    if (ready) write({ command: 'stop' });
    else child.kill();
    killTimer = setTimeout(() => child.kill(), 2_000);
  }

  function pause() {
    pendingPause = true;
    if (ready && !stopping) write({ command: 'pause' });
  }

  function resume(text) {
    if (stopping || result || error || !ready || resumeReply) return Promise.resolve({ ok: false, reason: '脚本当前无法继续。' });
    const { promise, resolve } = Promise.withResolvers();
    resumeReply = resolve;
    write({ command: 'resume', text });
    return promise;
  }

  function messageReceived(message) {
    switch (message?.event) {
      case 'runtime.ready':
        if (ready || message.role !== 'script' || message.protocol !== 1) throw new Error('原生脚本协议不匹配。');
        ready = true;
        if (!stopping) {
          write(config);
          if (pendingPause) write({ command: 'pause' });
        }
        break;
      case 'runtime.fatal': throw new Error(message.message || '原生脚本运行时故障。');
      case 'request':
        pipeline = pipeline.then(async () => {
          if (stopping || result || error) return;
          try {
            const value = await handlers.request(message.method, message.params || {});
            if (!stopping) write({ id: message.id, result: value ?? null });
          } catch (failure) {
            if (!stopping) write({ id: message.id, error: failure.message });
          }
        }).catch(fail);
        break;
      case 'script.started': clearTimeout(startupTimer); break;
      case 'script.log': if (!stopping) handlers.log(message.message); break;
      case 'script.progress': if (!stopping) handlers.progress?.(message); break;
      case 'script.paused':
        pendingPause = false;
        if (!stopping) handlers.paused?.(message);
        break;
      case 'script.resume-result': {
        const resolve = resumeReply;
        resumeReply = undefined;
        resolve?.(message.ok ? { ok: true } : { ok: false, reason: message.reason });
        break;
      }
      case 'script.image-result': if (!stopping) handlers.imageResult?.(message); break;
      case 'script.diagnostic': if (!stopping) handlers.diagnostic?.(message); break;
      case 'script.done':
        result = message;
        child.stdin.end();
        if (!killTimer) killTimer = setTimeout(() => child.kill(), 2_000);
        break;
    }
  }

  child.stdout.setEncoding('utf8');
  child.stdout.on('data', data => {
    if (error) return;
    pending += data;
    try {
      let end;
      while ((end = pending.indexOf('\n')) !== -1) {
        if (end > 2 * 1024 * 1024) throw new Error('原生脚本输出超过容量限制。');
        const line = pending.slice(0, end);
        pending = pending.slice(end + 1);
        messageReceived(JSON.parse(line));
      }
      if (pending.length > 2 * 1024 * 1024) throw new Error('原生脚本输出超过容量限制。');
    } catch (failure) { fail(failure); }
  });
  child.stderr.setEncoding('utf8');
  child.stderr.on('data', data => { stderr = (stderr + data).slice(-3000); });
  child.once('error', fail);
  child.stdin.on('error', failure => { if (!stopping && !result) fail(failure); });

  const done = new Promise((resolve, reject) => {
    child.once('close', (code, signal) => {
      clearTimeout(startupTimer);
      clearTimeout(killTimer);
      resumeReply?.({ ok: false, reason: error?.message || result?.message || '脚本已停止。' });
      resumeReply = undefined;
      void pipeline.then(() => {
        if (stopping) resolve();
        else if (error) reject(error);
        else if (result?.status === 'failed') reject(Object.assign(new Error(result.message || '原生脚本运行失败。'), { line: result.line, source: result.source, column: result.column }));
        else if (result?.status === 'completed' || result?.status === 'cancelled') resolve();
        else reject(new Error(stderr || `原生脚本进程意外退出（${code ?? signal}）。`));
      }, reject);
    });
  });

  return { done, stop, pause, resume };
}

module.exports = { runNative };
