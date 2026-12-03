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

function createCapture({ createClient, config, getVideo, emit, isBusy = () => false }) {
  let active = null;
  let closed = false;

  function finish(job, result) {
    if (job.completion) return job.completion;
    job.finishing = true;
    clearInterval(job.health);
    job.client?.removeListener('event', job.onEvent);
    job.client?.removeListener('offline', job.onOffline);
    job.completion = Promise.resolve().then(async () => {
      if (job.client) {
        try {
          if (job.sent && !job.offline) await job.client.call('blink.stop', {}, 2_000);
        } catch {
          job.client.terminate();
        } finally {
          await job.client.close();
        }
      }
    }).finally(() => {
      if (active !== job) return;
      active = null;
      if (job.overlayActive) config.setActive?.(null);
      if (result && !closed) {
        const liveResult = result.ok && !sameVideo(job.video, getVideo())
          ? { type: 'capture.result', ok: false, message: '视频源已断开或切换，本次捕获已停止。' }
          : result;
        emit(liveResult);
      }
    });
    return job.completion;
  }

  function failed(job, message) {
    return finish(job, { type: 'capture.result', ok: false, message });
  }

  async function begin(mode, configId, correction) {
    if (closed) throw new Error('捕获服务已关闭。');
    if (active || isBusy()) throw new Error('已有任务正在运行，请停止后重试。');
    if (typeof configId !== 'string' || !configId) throw new Error('请选择 Seed 配置。');
    const video = getVideo();
    if (video?.status !== 'connected' || !video.sourceId || !video.sharedMemory || !video.width || !video.height) {
      throw new Error('请先连接视频源并等待画面。');
    }
    const total = mode === 'tid' ? 64 : mode === 'seed' ? 40 : correction.noisy ? 20 : 7;
    const job = { mode, total, video, correction, done: 0 };
    active = job;
    const progress = done => emit({ type: 'capture.progress', mode, done, total });
    try {
      const saved = await config.get(configId);
      if (job.finishing) return;
      if (!saved) throw new Error('未找到所选 Seed 配置。');
      const params = await nativeConfig(job, saved, correction);
      if (job.finishing) return;
      if (!sameVideo(video, getVideo())) throw new Error('视频源已断开或切换，请重新开始捕获。');
      job.client = createClient('blink');
      job.onOffline = error => {
        job.offline = true;
        void failed(job, `${modeLabel[mode]}运行时已退出：${error?.message || '连接已关闭'}`);
      };
      job.onEvent = event => {
        if (job.finishing || active !== job) return;
        if (!sameVideo(video, getVideo())) {
          void failed(job, '视频源已断开或切换，本次捕获已停止。');
        } else if (event.event === 'progress' && Number.isInteger(event.captured)) {
          if (event.captured >= 0 && event.captured <= total && event.captured !== job.done) {
            job.done = event.captured;
            progress(job.done);
          }
        } else if (event.event === 'solving' && job.done !== total) {
          job.done = total;
          progress(total);
        } else if (event.event === 'result') {
          try {
            void finish(job, toResult(job, event.result));
          } catch (error) {
            void failed(job, error.message);
          }
        } else if (event.event === 'error') {
          void failed(job, `${modeLabel[mode]}失败：${event.message || '原生引擎返回错误'}`);
        }
      };
      job.client.on('event', job.onEvent);
      job.client.on('offline', job.onOffline);
      config.setActive?.(configId);
      job.overlayActive = true;
      progress(0);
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
        return begin(payload.mode, payload.configId);
      case 'capture.correct':
        return begin('correction', payload.configId, parseCorrection(payload));
      case 'capture.stop':
        if (active) return failed(active, '已停止捕获，保留上次成功的 Seed。');
        return;
      default:
        throw new Error('未知的捕获命令。');
    }
  }

  return {
    request,
    isBusy: () => Boolean(active),
    onDeviceLost(role, reason) {
      if (role === 'video' && active) return failed(active, `${reason || '视频源已断开或切换'}，本次捕获已停止。`);
    },
    async close() {
      closed = true;
      if (active) await finish(active);
    },
  };
}

module.exports = { createCapture };
