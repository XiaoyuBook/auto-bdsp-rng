const KINDS = new Set(['prepare', 'run', 'capture', 'script', 'ocr', 'staticQuery', 'tidBuild', 'export']);
const STAGES = new Set(['preparing', 'running', 'saving']);

function createActivityCoordinator({ onChange, getExternalBlockers = () => [] } = {}) {
  const activities = new Map();
  const waiters = new Set();
  let exclusive;

  function describe({ id, kind, label, stage, cancellable }) {
    return { id, kind, label, stage, cancellable: stage !== 'saving' && Boolean(cancellable) };
  }

  function getSnapshot() {
    const blockers = [...activities.values(), ...getExternalBlockers()].map(describe);
    return { busy: Boolean(exclusive || blockers.length), mode: exclusive?.mode ?? 'normal', blockers };
  }

  function changed() {
    for (const resolve of waiters) resolve();
    waiters.clear();
    try { onChange?.(getSnapshot()); } catch { /* Observers cannot break a lifecycle transition. */ }
  }

  function canAccept() { return !exclusive; }

  function release(id) {
    if (activities.delete(id)) changed();
  }

  function observeDone(entry, done) {
    if (!done) return;
    const complete = () => {
      if (activities.get(entry.id) === entry && entry.done === done) release(entry.id);
    };
    void Promise.resolve(done).then(complete, complete);
  }

  function register(lease) {
    if (!canAccept()) throw new Error('程序正在退出或安装更新，暂不接受新操作。');
    if (typeof lease.id !== 'string' || !lease.id || !KINDS.has(lease.kind) || !STAGES.has(lease.stage) || activities.has(lease.id)) {
      throw new Error('活动登记无效或 ID 已存在。');
    }
    const entry = { ...lease };
    activities.set(entry.id, entry);
    observeDone(entry, entry.done);
    changed();
    return () => { if (activities.get(entry.id) === entry) release(entry.id); };
  }

  function updateStage(id, stage, options = {}) {
    const entry = activities.get(id);
    if (!entry) return false;
    if (!STAGES.has(stage)) throw new Error('活动阶段无效。');
    if (options.kind !== undefined && !KINDS.has(options.kind)) throw new Error('活动类型无效。');
    // A dialog result arriving after shutdown must not start a new write.
    if (stage === 'saving' && entry.stage !== 'saving' && exclusive) return false;
    if (entry.stage === 'saving' && stage !== 'saving') return false;
    entry.stage = stage;
    if (options.kind !== undefined) entry.kind = options.kind;
    if (options.label !== undefined) entry.label = options.label;
    if (options.cancellable !== undefined) entry.cancellable = options.cancellable;
    if (options.cancel !== undefined) entry.cancel = options.cancel;
    if (options.done !== undefined) {
      entry.done = options.done;
      observeDone(entry, entry.done);
    }
    changed();
    return true;
  }

  function acquireExclusive(mode, { cancel = true, timeoutMs, drain, fromInstall = false } = {}) {
    if (mode !== 'install' && mode !== 'shutdown') throw new Error('独占模式无效。');
    const { blockers } = getSnapshot();
    const installHandoff = mode === 'shutdown' && fromInstall && exclusive?.mode === 'installing';
    if ((exclusive && !installHandoff) || (mode === 'install' && blockers.length)) return { ok: false, blockers };
    const lock = { mode: mode === 'install' ? 'installing' : 'shuttingDown' };
    exclusive = lock;
    const unlock = () => {
      if (exclusive === lock) {
        exclusive = undefined;
        changed();
      }
    };
    if (mode === 'install') {
      changed();
      return { ok: true, blockers, release: unlock };
    }

    let timer;
    let timedOut = false;
    const timeout = new Promise((_, reject) => {
      if (timeoutMs === undefined) return;
      timer = setTimeout(() => {
        timedOut = true;
        reject(new Error('等待当前操作完成超时，请稍后重试。'));
      }, timeoutMs);
    });
    let wake;
    const settled = async () => {
      const pending = [...activities.values(), ...getExternalBlockers()];
      await Promise.allSettled(pending.filter(entry => describe(entry).cancellable && entry.cancel &&
        (typeof cancel === 'function' ? cancel(describe(entry)) : cancel))
        .map(entry => Promise.resolve().then(() => entry.cancel())));
      await drain?.();
      await Promise.allSettled(pending.filter(entry => entry.done).map(entry => entry.done));
      while (!timedOut && exclusive === lock && activities.size) {
        await new Promise(resolve => { wake = resolve; waiters.add(resolve); });
      }
      if (!timedOut && exclusive === lock && getExternalBlockers().length) throw new Error('仍有操作未完成，请稍后重试。');
    };
    const done = Promise.race([Promise.resolve().then(settled), timeout]).finally(() => {
      clearTimeout(timer);
      if (wake && waiters.delete(wake)) wake();
    });
    changed();
    return { ok: true, blockers, done, release: unlock };
  }

  return { register, updateStage, release, getSnapshot, canAccept, acquireExclusive };
}

module.exports = { createActivityCoordinator };
