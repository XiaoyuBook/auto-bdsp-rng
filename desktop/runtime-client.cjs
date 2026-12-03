// JSONL v1 client adapted from auto-poke-rng electron/runtime-client.cjs.
const { spawn } = require('node:child_process');
const { EventEmitter } = require('node:events');
const { existsSync } = require('node:fs');
const path = require('node:path');

function runtimeExecutable({ packaged, resourcesPath, override = process.env.AUTO_POKE_RUNTIME }) {
  if (override) return path.resolve(override);
  const root = packaged ? resourcesPath : __dirname;
  return path.join(root, 'runtime', 'poke-runtime.exe');
}

class RuntimeClient extends EventEmitter {
  constructor({ executable, role = 'rng', testMode = false, startupTimeout = 10_000, maxResponseLength = 2 * 1024 * 1024 }) {
    super();
    this.executable = executable;
    this.role = role;
    this.testMode = testMode;
    this.startupTimeout = startupTimeout;
    this.maxResponseLength = maxResponseLength;
    this.connection = null;
    this.counter = 0;
  }

  get child() {
    return this.connection?.child ?? null;
  }

  start() {
    if (this.connection) return this.connection.ready;
    if (!existsSync(this.executable)) {
      return Promise.reject(new Error('找不到 poke-runtime.exe。请运行 runtime:prepare，或检查桌面应用的运行时目录。'));
    }
    const args = ['--role', this.role, '--parent-pid', String(process.pid)];
    if (this.testMode) args.push('--test-mode');
    const child = spawn(this.executable, args, {
      windowsHide: true,
      stdio: ['pipe', 'pipe', 'pipe'],
      env: { ...process.env, OPENCV_LOG_LEVEL: 'ERROR' },
    });
    let resolveReady;
    let rejectReady;
    const ready = new Promise((resolve, reject) => { resolveReady = resolve; rejectReady = reject; });
    const closed = new Promise(resolve => child.once('close', resolve));
    const connection = { child, ready, closed, pending: new Map(), available: false };
    this.connection = connection;
    let buffer = '';
    let diagnostic = '';
    let failed = false;
    const fail = error => {
      if (failed) return;
      failed = true;
      clearTimeout(startupTimer);
      rejectReady(error);
      for (const request of connection.pending.values()) {
        clearTimeout(request.timer);
        request.reject(error);
      }
      connection.pending.clear();
    };
    const abort = error => {
      fail(error);
      child.kill();
    };
    const startupTimer = setTimeout(() => abort(new Error('设备运行时启动超时。')), this.startupTimeout);
    child.once('error', error => abort(new Error(`无法启动设备运行时：${error.message}`)));
    child.once('close', (code, signal) => {
      const error = new Error(`设备运行时已退出（${code ?? signal}）${diagnostic ? `：${diagnostic}` : ''}`);
      if (this.connection === connection) this.connection = null;
      fail(error);
      if (!connection.closing) this.emit('offline', error);
    });
    child.stdin.on('error', error => abort(new Error(`无法向设备运行时发送请求：${error.message}`)));
    child.stderr.setEncoding('utf8');
    child.stderr.on('data', chunk => { diagnostic = (diagnostic + chunk).slice(-2000); });
    child.stdout.setEncoding('utf8');
    child.stdout.on('data', chunk => {
      if (failed) return;
      buffer += chunk;
      let newline;
      while ((newline = buffer.indexOf('\n')) >= 0) {
        if (newline > this.maxResponseLength) {
          abort(new Error('运行时响应超过限制。'));
          return;
        }
        const line = buffer.slice(0, newline);
        buffer = buffer.slice(newline + 1);
        let message;
        try {
          message = JSON.parse(line);
        } catch {
          abort(new Error('运行时协议响应无效。'));
          return;
        }
        if (!message || typeof message !== 'object') {
          abort(new Error('运行时协议响应无效。'));
          return;
        }
        const readyEvent = this.role === 'ocr' ? 'ocr.ready' : 'runtime.ready';
        if (message.event === readyEvent) {
          if (message.protocol !== 1 || message.role !== this.role) {
            abort(new Error('运行时协议版本或角色不匹配。'));
            return;
          }
          clearTimeout(startupTimer);
          connection.available = true;
          resolveReady();
        } else if (message.event) {
          this.emit('event', message);
        } else {
          const request = connection.pending.get(message.id);
          if (!request) continue;
          clearTimeout(request.timer);
          connection.pending.delete(message.id);
          if (message.ok) request.resolve(message.result);
          else request.reject(Object.assign(new Error(message.error?.message || '设备操作失败。'), { code: message.error?.code }));
        }
      }
      if (buffer.length > this.maxResponseLength) abort(new Error('运行时响应超过限制。'));
    });
    return ready;
  }

  async call(method, params = {}, timeout = 5_000) {
    await this.start();
    const connection = this.connection;
    if (!connection?.available || connection.child.killed) throw new Error('设备运行时不可用。');
    if (connection.pending.size >= 128) throw new Error('设备请求过多，请稍后再试。');
    const id = ++this.counter;
    const line = JSON.stringify({ version: 1, id, method, params }) + '\n';
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        connection.pending.delete(id);
        reject(new Error('设备运行时响应超时。'));
        connection.child.kill();
      }, timeout);
      connection.pending.set(id, { resolve, reject, timer });
      connection.child.stdin.write(line);
    });
  }

  terminate() {
    this.connection?.child.kill();
  }

  async close() {
    const connection = this.connection;
    if (!connection) return;
    connection.closing = true;
    if (connection.available && !connection.child.killed && connection.pending.size === 0) {
      try {
        await this.call('shutdown', {}, 2_000);
      } catch {
        // A failed or stalled runtime is reaped below.
      }
    }
    connection.child.kill();
    await connection.closed;
  }
}

module.exports = { RuntimeClient, runtimeExecutable };
