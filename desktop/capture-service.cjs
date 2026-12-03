const { readFile, stat } = require('node:fs/promises');

const MAX_ADV = 1_000_000;
const MAX_EYE_BYTES = 1_000_000;
const PNG_SIGNATURE = '89504e470d0a1a0a';
const modeLabel = { seed: 'Seed 捕获', tid: 'TID/SID 测种', correction: 'NPC 校正' };

function sameVideo(video, current) {
  return current?.status === 'connected'
    && current.sourceId === video.sourceId && current.width === video.width && current.height === video.height;
}

function hex(value, digits) {
  return typeof value === 'string' && new RegExp(`^[0-9a-f]{1,${digits}}$`, 'i').test(value);
}

function parseCorrection({ seed0, seed1, maxAdv, npcMode }) {
  if (!hex(seed0, 16) || !hex(seed1, 16)) throw new Error('Seed0 和 Seed1 必须分别是 1–16 位十六进制数。');
  const pair = [seed0, seed1].map(value => value.toUpperCase().padStart(16, '0'));
  if (pair.every(value => /^0+$/.test(value))) throw new Error('Seed 不能全为零。');
  if (!Number.isInteger(maxAdv) || maxAdv < 1 || maxAdv > MAX_ADV) throw new Error('最大搜索 Adv 必须是 1–1,000,000 的整数。');
  if (npcMode !== 'normal' && npcMode !== 'onePkNpc') throw new Error('校正模式无效。');
  return { pair, maxAdv, noisy: npcMode === 'onePkNpc' };
}

async function readEye({ templateUrl, templatePath }) {
  if (typeof templateUrl === 'string' && templateUrl.length <= 1_500_000 && /^data:image\/png;base64,[A-Za-z0-9+/]+={0,2}$/.test(templateUrl)) {
    return Buffer.from(templateUrl.slice('data:image/png;base64,'.length), 'base64');
  }
  if (!templatePath) throw new Error('请先在 Seed 配置中截取并保存眼睛模板。');
  try {
    const info = await stat(templatePath);
    if (info.isFile() && info.size <= MAX_EYE_BYTES) return await readFile(templatePath);
  } catch (error) {
    throw new Error('无法读取已保存的眼睛模板，请重新截取并保存。', { cause: error });
  }
  throw new Error('眼睛模板文件无效或过大，请重新截取并保存。');
}

async function nativeConfig(job, saved, correction) {
  const { width, height, sharedMemory } = job.video;
  const { roi, threshold, npc, advanced } = saved;
  if (!roi || ![roi.x, roi.y, roi.w, roi.h].every(Number.isInteger) || roi.x < 0 || roi.y < 0
    || roi.w < 2 || roi.h < 2 || roi.x > width - roi.w || roi.y > height - roi.h) {
    throw new Error('Seed 配置的识别区域无效或超出当前视频画面，请重新框选。');
  }
  if (!Number.isFinite(threshold) || threshold <= (job.mode === 'tid' ? 0.4 : 0.01) || threshold >= 1) {
    throw new Error('Seed 配置的匹配阈值无效。玩家需大于 0.01，小卡比兽需大于 0.4，且都需小于 1。');
  }
  if (!Number.isInteger(npc) || npc < 0 || npc > 999) throw new Error('Seed 配置的 NPC 数必须为 0–999 的整数。');
  const eye = await readEye(saved);
  if (eye.length < 24 || eye.length > MAX_EYE_BYTES || eye.subarray(0, 8).toString('hex') !== PNG_SIGNATURE) {
    throw new Error('眼睛模板必须是有效的 PNG，请重新截取。');
  }
  const eyeWidth = eye.readUInt32BE(16), eyeHeight = eye.readUInt32BE(20);
  if (eyeWidth < 2 || eyeWidth > 512 || eyeHeight < 2 || eyeHeight > 512 || eyeWidth > roi.w || eyeHeight > roi.h) {
    throw new Error('眼睛模板需为 2–512 像素，且能完整放入识别区域。');
  }
  const params = {
    mode: job.mode === 'correction' ? 'reidentify' : job.mode === 'tid' ? 'munchlax' : 'recover',
    eye: `data:image/png;base64,${eye.toString('base64')}`,
    roi: { x: roi.x, y: roi.y, width: roi.w, height: roi.h },
    sourceWidth: width,
    sourceHeight: height,
    threshold,
    npc,
    noisy: correction?.noisy ?? false,
    timeDelay: advanced?.timeDelay ?? 0,
    advanceDelay: advanced?.advanceDelay ?? 0,
    advanceDelay2: advanced?.advanceDelay2 ?? 0,
    timelineNpc: advanced?.timelineNpc ?? 0,
    pokemonNpc: advanced?.pokemonNpc ?? 0,
    menuClose: false,
    video: { sharedMemory },
  };
  if (correction) {
    // Native search uses a half-open interval. The requested max Adv is inclusive.
    params.seed = correction.pair.flatMap(value => [value.slice(0, 8), value.slice(8)]);
    params.searchMin = 0;
    params.searchMax = correction.maxAdv + 1;
  }
  return params;
}

function toResult(job, result) {
  if (job.correction) {
    // The original manual calibrator keeps the input Seed and updates its Adv.
    const adv = result?.matchedAdvance;
    if (!Number.isSafeInteger(adv) || adv < 0 || adv > job.correction.maxAdv) {
      throw new Error('指定搜索范围内没有有效的校正结果，请检查 Seed、眨眼区域和 NPC 模式。');
    }
    const [seed0, seed1] = job.correction.pair;
    return { type: 'capture.result', ok: true, seed0, seed1, adv, message: `校正成功，当前 Adv ${adv}` };
  }
  const words = result?.rawWords;
  if (!Array.isArray(words) || words.length !== 4 || !words.every(word => hex(word, 8)) || words.every(word => /^0+$/.test(word))) {
    throw new Error('原生引擎返回的 Seed 无效，请重试。');
  }
  // The raw recovered state is the same Seed shown by Project_Xs/PySide6.
  const seeds = words.map(word => word.toUpperCase().padStart(8, '0'));
  return {
    type: 'capture.result', ok: true, seeds, seed0: seeds[0] + seeds[1], seed1: seeds[2] + seeds[3], adv: 0,
    message: job.mode === 'tid' ? 'TID/SID 测种成功' : 'Seed 捕获成功',
  };
}

function measuredAt(result) {
  // Both clocks use QueryPerformanceCounter on Windows.
  const age = Number(process.hrtime.bigint()) / 1e6 - result?.capturedAt * 1000;
  return Math.round(Date.now() - (age >= 0 && age <= 120_000 ? age : 0));
}

function trackingState(job, tracking) {
  const { advances, pair } = tracking ?? {};
  if (!Number.isSafeInteger(advances) || advances < 0 || !Array.isArray(pair) || pair.length !== 2
    || !pair.every(value => hex(value, 16)) || pair.every(value => /^0+$/.test(value))) return null;
  const [seed0, seed1] = pair.map(value => value.toUpperCase().padStart(16, '0'));
  return { mode: job.mode, seed0, seed1, adv: advances, measuredAt: Date.now() };
}

function createCapture({ createClient, config, getVideo, emit, isBusy = () => false,
  isControllerReady = () => Boolean(tapButton), tapButton, log = () => {} }) {
  let active, tracker, accepted, attempt, live, closed = false;

  const snapshot = () => ({ ...(accepted ? { accepted: { ...accepted } } : {}),
    ...(attempt ? { attempt: { ...attempt } } : {}), live: Boolean(tracker?.showLive) });

  function showLive(job, show) {
    if (job.showLive === show) return;
    job.showLive = show;
    if (live && !closed) emit({ type: 'capture.live', ...live, active: show });
  }

  function clearOverlay(job) {
    if (!job.overlayActive) return;
    job.overlayActive = false;
    config.setActive?.(null);
  }

  function finish(job, result, status = 'failed') {
    if (job.completion) return job.completion;
    job.finishing = true;
    job.inputSignal.abort();
    clearInterval(job.health);
    job.client?.removeListener('event', job.onEvent);
    job.client?.removeListener('offline', job.onOffline);
    if (tracker === job) {
      showLive(job, false);
      tracker = undefined;
      live = undefined;
    }
    job.completion = Promise.resolve().then(async () => {
      try {
        if (job.client && job.sent && !job.offline) await job.client.call('blink.stop', {}, 2_000);
      } catch {
        job.client?.terminate();
      } finally {
        await Promise.allSettled([job.client?.close(), job.keepalive]);
      }
    }).finally(() => {
      if (active !== job) return;
      active = undefined;
      clearOverlay(job);
      if (result && !closed) {
        if (result.ok && !sameVideo(job.video, getVideo())) {
          publishResult(job, { type: 'capture.result', ok: false, message: '视频源已断开或切换，本次捕获已停止。' }, 'failed');
        } else publishResult(job, result, status);
      }
    });
    return job.completion;
  }

  function publishResult(job, result, status) {
    attempt = { mode: job.mode, status, done: job.done, total: job.total, message: result.message,
      ...(job.test ? { test: true } : {}) };
    emit({ ...result, mode: job.mode, ...(job.test ? { test: true } : {}) });
  }

  function failed(job, message, status) {
    return finish(job, { type: 'capture.result', ok: false, message }, status);
  }

  function keepAwake(job, before, count) {
    if (!tapButton || count >= job.total) return;
    for (let milestone = (Math.floor(before / 10) + 1) * 10; milestone <= count; milestone += 10) {
      job.keepalive = job.keepalive.then(async () => {
        if (job.inputSignal.signal.aborted || job.done >= job.total || !isControllerReady()) return;
        await tapButton('L', 50, job.inputSignal.signal);
      }).catch(error => {
        if (!job.inputSignal.signal.aborted) log({ source: 'capture', level: 'warn', message: error.message });
      });
    }
  }

  function acceptResult(job, nativeResult) {
    const result = { ...toResult(job, nativeResult), measuredAt: measuredAt(nativeResult) };
    if (job.test) {
      void finish(job, result, 'success');
      return;
    }
    const { seed0, seed1, adv, measuredAt: capturedAt } = result;
    accepted = { mode: job.mode, seed0, seed1, adv, measuredAt: capturedAt };
    job.inputSignal.abort();
    clearOverlay(job);
    active = undefined;
    tracker = job;
    job.showLive = true;
    publishResult(job, result, 'success');
  }

  async function begin(mode, configId, correction, test) {
    if (closed) throw new Error('捕获服务已关闭。');
    if (active || isBusy()) throw new Error('已有任务正在运行，请停止后重试。');
    if (typeof configId !== 'string' || !configId) throw new Error('请选择 Seed 配置。');
    const video = getVideo();
    if (video?.status !== 'connected' || !video.sourceId || !video.sharedMemory || !video.width || !video.height) {
      throw new Error('请先连接视频源并等待画面。');
    }
    const total = mode === 'tid' ? 64 : mode === 'seed' ? 40 : correction.noisy ? 20 : 7;
    const job = { mode, total, video, correction, test, done: 0, inputSignal: new AbortController(), keepalive: Promise.resolve() };
    active = job;
    const progress = () => {
      attempt = { mode, status: 'running', done: job.done, total, ...(test ? { test: true } : {}) };
      emit({ type: 'capture.progress', mode, done: job.done, total, ...(test ? { test: true } : {}) });
    };
    try {
      const saved = await config.get(configId, { useDraft: test });
      if (job.finishing) return;
      if (!saved) throw new Error('未找到所选 Seed 配置。');
      const params = await nativeConfig(job, saved, correction);
      if (job.finishing) return;
      // A draft test may run alongside passive tracking of the last production seed.
      if (tracker && !test) await finish(tracker);
      if (job.finishing) return;
      if (!sameVideo(video, getVideo())) throw new Error('视频源已断开或切换，请重新开始捕获。');
      job.client = createClient('blink');
      job.onOffline = error => {
        job.offline = true;
        void failed(job, `${modeLabel[mode]}运行时已退出：${error?.message || '连接已关闭'}`);
      };
      job.onEvent = event => {
        if (job.finishing || (active !== job && tracker !== job)) return;
        if (!sameVideo(video, getVideo())) {
          void failed(job, '视频源已断开或切换，本次捕获已停止。');
        } else if (event.event === 'error') {
          void failed(job, `${modeLabel[mode]}失败：${event.message || '原生引擎返回错误'}`);
        } else if (tracker === job) {
          if (event.event !== 'tracking') return;
          const next = trackingState(job, event.tracking);
          if (!next || (live && live.adv === next.adv && live.seed0 === next.seed0 && live.seed1 === next.seed1)) return;
          live = next;
          if (job.showLive) emit({ type: 'capture.live', ...live, active: true });
        } else if (event.event === 'progress' && Number.isInteger(event.captured)) {
          if (event.captured > job.done && event.captured <= total) {
            const before = job.done;
            job.done = event.captured;
            keepAwake(job, before, job.done);
            progress();
          }
        } else if (event.event === 'solving' && job.done !== total) {
          job.done = total;
          progress();
        } else if (event.event === 'result') {
          try {
            acceptResult(job, event.result);
          } catch (error) {
            void failed(job, error.message);
          }
        }
      };
      job.client.on('event', job.onEvent);
      job.client.on('offline', job.onOffline);
      config.setActive?.(configId);
      job.overlayActive = true;
      progress();
      job.health = setInterval(() => {
        if (!sameVideo(video, getVideo())) void failed(job, '视频源已断开或切换，本次捕获已停止。');
      }, 250);
      job.health.unref();
      job.sent = true;
      await job.client.call('blink.start', params, 10_000);
    } catch (error) {
      if (job.finishing) return;
      if (job.sent) {
        await failed(job, `${modeLabel[mode]}启动失败：${error.message}`);
      } else {
        await finish(job);
        throw error;
      }
    }
  }

  async function request(command, payload = {}) {
    switch (command) {
      case 'capture.start':
        if (payload.mode !== 'seed' && payload.mode !== 'tid') throw new Error('捕获模式无效。');
        return begin(payload.mode, payload.configId, undefined, payload.useDraft === true);
      case 'capture.correct':
        return begin('correction', payload.configId, parseCorrection(payload), payload.useDraft === true);
      case 'capture.stop':
        if (active) return failed(active, '已停止捕获，保留上次成功的 Seed。', 'stopped');
        return;
      case 'capture.state': return snapshot();
      case 'capture.liveStart':
        if (!tracker || !sameVideo(tracker.video, getVideo())) throw new Error('请先成功测种或校正。');
        showLive(tracker, true);
        return;
      case 'capture.liveStop':
        // Keep the native clock running so reopening shows the current RNG state.
        if (tracker) showLive(tracker, false);
        return;
      default:
        throw new Error('未知的捕获命令。');
    }
  }

  return {
    request,
    isBusy: () => Boolean(active),
    onDeviceLost(role, reason) {
      if (role !== 'video') return;
      return Promise.allSettled([
        active && failed(active, `${reason || '视频源已断开或切换'}，本次捕获已停止。`),
        tracker && finish(tracker),
      ]);
    },
    async close() {
      closed = true;
      await Promise.allSettled([active && finish(active), tracker && finish(tracker)]);
    },
  };
}

module.exports = { createCapture };
