// Action timing follows the pinned auto-poke-rng BDSP and starter automation scripts.
const wait = duration_ms => ({ kind: 'wait', duration_ms });
const tap = (key, duration) => [{ kind: 'button', key, down: true }, wait(duration), { kind: 'button', key, down: false }];
const starterSlots = new Map([[387, 0], [390, 1], [393, 2]]);
const errorWithCode = (code, message, options) => Object.assign(new Error(message, options), { code });
const RELEASE_GUIDANCE = '请检查伊机控连接，并在游戏中确认所有按键和摇杆已回到中性。';

function neutralReceipt(result, { error, operationId, connectionGeneration } = {}) {
  const raw = result?.neutralReceipt;
  const evidence = ['deviceAck', 'serialWrite'].includes(raw?.evidence) ? raw.evidence : 'none';
  const status = error || raw?.ok === false ? 'failed' : raw?.ok === true && evidence === 'deviceAck' ? 'confirmed' : 'unconfirmed';
  const reason = error?.message || raw?.error || (status === 'unconfirmed'
    ? evidence === 'serialWrite' ? '中性报告已写入串口，未收到设备确认。' : '运行时未提供设备中性确认。' : undefined);
  const generation = connectionGeneration ?? raw?.connectionGeneration;
  return { status, evidence, ...(reason && { reason }), ...((error?.code || raw?.code) && { errorCode: error?.code || raw.code }),
    ...(operationId && { operationId }), ...(generation !== undefined && { connectionGeneration: generation }),
    ...(status !== 'confirmed' && { guidance: RELEASE_GUIDANCE }) };
}

function mergeNeutral(previous, current) {
  if (!current || current.status === 'notNeeded') return previous ?? { status: 'notNeeded' };
  if (previous?.status === 'failed') return previous;
  return current;
}


function actionsFor(method, speciesId, { action, durationMs = 100 } = {}) {
  if (method === 'keepalive') return tap('L', 50);
  if (method === 'controller_action') {
    switch (action) {
      case 'ocr_page': return tap('RIGHT', 100);
      case 'reverse_page': return [...tap('RIGHT', 100), wait(2000)];
      case 'exit_zoom': return [wait(2000), ...tap('HOME', 100), wait(50), ...tap('HOME', 100), wait(1000)];
      case 'record_shiny': return tap('CAPTURE', 5000);
      default: throw errorWithCode('INVALID_ARGUMENT', 'BDSP 内置控制动作无效。');
    }
  }
  if (method !== 'starter_action') throw errorWithCode('METHOD_NOT_FOUND', '不支持的自动控制器请求。');
  const slot = starterSlots.get(speciesId);
  if (slot === undefined) throw errorWithCode('INVALID_ARGUMENT', '御三家自动任务目标无效。');
  switch (action) {
    case 'press':
      if (!Number.isInteger(durationMs) || durationMs < 30 || durationMs > 200) {
        throw errorWithCode('INVALID_ARGUMENT', '御三家 A 按键时长无效。');
      }
      return tap('A', durationMs);
    case 'position': return Array.from({ length: slot }, () => [...tap('RIGHT', 100), wait(120)]).flat();
    case 'select': return [...tap('A', 50), wait(800), ...tap('UP', 50), wait(100), ...tap('A', 50)];
    default: throw errorWithCode('INVALID_ARGUMENT', '御三家控制动作无效。');
  }
}

function abortError(reason) {
  if (reason instanceof Error && reason.code === 'ABORT_ERR') return reason;
  const message = typeof reason === 'string' ? reason : reason?.name !== 'AbortError' ? reason?.message : undefined;
  return errorWithCode('ABORT_ERR', message || '自动控制动作已停止。', reason instanceof Error ? { cause: reason } : undefined);
}

function createAutomationController({ controller, speciesId, signal, isCurrent = () => true, onDiagnostic = () => {},
  getConnectionGeneration = controller.getConnectionGeneration, expectedGeneration = getConnectionGeneration?.(), onNeutral = () => {} }) {
  let active;
  let closed = false;
  let closeTask;
  let receipt = { status: 'notNeeded' };
  const generationMatches = () => expectedGeneration === undefined || getConnectionGeneration?.() === expectedGeneration;
  const hasChild = 'child' in controller;

  const diagnostic = (action, actions, status, started, error) => {
    try {
      onDiagnostic({ event: 'controller.action', action, actions: structuredClone(actions), status,
        durationMs: performance.now() - started, ...(error?.message ? { message: error.message } : {}) });
    } catch { /* Diagnostic observers cannot interrupt release. */ }
  };

  function assertCurrent(job) {
    if (!generationMatches()) throw errorWithCode('CONTROLLER_LOST', '伊机控连接已更换，自动控制动作已停止。');
    if (job.aborted || closed || signal?.aborted || !isCurrent()) {
      throw abortError(job.reason ?? signal?.reason);
    }
  }

  function sameConnection(job) {
    return generationMatches() && (!hasChild || Boolean(job.child && controller.child === job.child && !job.child.killed));
  }

  function publishReceipt(job, result, error) {
    const next = neutralReceipt(result, { error, operationId: job.operationId, connectionGeneration: expectedGeneration });
    receipt = mergeNeutral(receipt, next);
    try { onNeutral(next); } catch { /* Receipt observers cannot interrupt release. */ }
    return next;
  }

  async function finishLease(job, method, params) {
    let next;
    try {
      if (!sameConnection(job)) throw errorWithCode('CONTROLLER_LOST', '伊机控已断开，无法确认按键释放。');
      next = publishReceipt(job, await controller.call(method, params, 3_000));
    } catch (error) { next = publishReceipt(job, undefined, error); }
    if (next.status === 'failed') throw Object.assign(errorWithCode('CONTROLLER_RELEASE_FAILED', next.reason), { controllerNeutral: next });
  }

  function stopSequence(job) {
    return finishLease(job, 'controller.stop', {});
  }

  function cancel(job, reason, scriptOnly = false) {
    if (scriptOnly) job.scriptStopped = true;
    else { job.aborted = true; job.reason ??= reason; }
    if (job.sending && !job.stopTask) {
      // Attach immediately since controller.sequence may take time to settle after stop.
      job.stopTask = Promise.resolve().then(() => stopSequence(job)).then(() => null, error => error);
    }
  }

  async function perform(job, method, params, actions) {
    const name = params.action ?? method;
    const started = performance.now();
    let error, cleanupError;
    diagnostic(name, actions, 'started', started);
    try {
      assertCurrent(job);
      if (actions.length && !job.scriptStopped) {
        const lease = await controller.call('controller.acquire');
        if (typeof lease?.owner !== 'string' || !lease.owner) {
          throw errorWithCode('CONTROLLER_PROTOCOL', '伊机控未返回有效的控制租约。');
        }
        job.owner = lease.owner;
        job.child = controller.child;
        assertCurrent(job);
        if (!job.scriptStopped) {
          job.sending = true;
          try {
            const result = await controller.sequence({ owner: job.owner, actions });
            job.operationId = result?.operation;
            if (result?.neutralReceipt) publishReceipt(job, result);
          } catch (error) {
            job.operationId = error.operationId;
            if (error.controllerNeutral) {
              receipt = mergeNeutral(receipt, error.controllerNeutral);
              try { onNeutral(error.controllerNeutral); } catch { /* Observational. */ }
            }
            throw error;
          } finally { job.sending = false; }
        }
      }
    } catch (cause) {
      error = cause;
    } finally {
      if (job.stopTask) cleanupError = await job.stopTask;
      if (job.owner && (!job.stopTask || cleanupError)) {
        try {
          await finishLease(job, 'controller.release', { owner: job.owner });
        } catch (cause) {
          cleanupError ??= cause;
        }
      }
    }
    if (cleanupError) {
      const failure = Object.assign(errorWithCode('CONTROLLER_RELEASE_FAILED', `伊机控未能确认中性释放：${cleanupError.message}`, { cause: cleanupError }), { controllerNeutral: receipt });
      diagnostic(name, actions, 'failed', started, failure);
      throw failure;
    }
    try { assertCurrent(job); }
    catch (cause) {
      diagnostic(name, actions, 'cancelled', started, cause);
      throw cause;
    }
    if (job.scriptStopped) {
      diagnostic(name, actions, 'cancelled', started);
    } else if (error) {
      diagnostic(name, actions, 'failed', started, error);
      throw error;
    } else {
      diagnostic(name, actions, 'completed', started);
    }
  }

  async function request(method, params = {}, requestSignal) {
    if (!params || typeof params !== 'object' || Array.isArray(params)) {
      throw errorWithCode('INVALID_ARGUMENT', '自动控制器请求参数无效。');
    }
    assertCurrent({});
    if (requestSignal?.aborted) throw abortError(requestSignal.reason);
    if (active) throw errorWithCode('BUSY', '已有自动控制动作正在执行。');
    const actions = actionsFor(method, speciesId, params);
    const job = { scriptId: method === 'starter_action' ? params.scriptId : undefined };
    if (job.scriptId !== undefined && (typeof job.scriptId !== 'string' || !job.scriptId)) {
      throw errorWithCode('INVALID_ARGUMENT', '御三家动作脚本标识无效。');
    }
    active = job;
    const iterationSignal = signal && requestSignal && signal !== requestSignal
      ? AbortSignal.any([signal, requestSignal]) : requestSignal ?? signal;
    const onAbort = () => cancel(job, iterationSignal.reason);
    iterationSignal?.addEventListener('abort', onAbort, { once: true });
    job.done = Promise.resolve().then(() => perform(job, method, params, actions)).finally(() => {
      iterationSignal?.removeEventListener('abort', onAbort);
      active = undefined;
    });
    return job.done;
  }

  async function stopScript(scriptId) {
    if (typeof scriptId !== 'string' || !scriptId) throw errorWithCode('INVALID_ARGUMENT', '停止脚本标识无效。');
    const job = active;
    if (job?.scriptId !== scriptId) return false;
    cancel(job, undefined, true);
    await job.done;
    return true;
  }

  function close(reason) {
    if (closeTask) return closeTask;
    closed = true;
    const job = active;
    if (job) cancel(job, reason);
    closeTask = job?.done.catch(error => {
      if (error.code !== 'ABORT_ERR') throw error;
    }) ?? Promise.resolve();
    return closeTask;
  }

  return { request, stopScript, close, get neutralReceipt() { return receipt; }, get busy() { return Boolean(active); } };
}

module.exports = { createAutomationController, neutralReceipt, mergeNeutral, RELEASE_GUIDANCE };
