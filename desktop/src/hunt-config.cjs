const { lstat, readFile } = require('node:fs/promises');
const path = require('node:path');
const { targets, natures, characteristics } = require('../static-data/pokefinder-bdsp.json');
const { scriptPath, scriptText } = require('../script-storage.cjs');
const { delayWindow } = require('./delay-samples.cjs');

const TARGETS = new Map(targets.map(target => [target.speciesId, target]));
const STARTER_ID = 'config_starter.json';
const STARTER_SPECIES = new Set([387, 390, 393]);
const STARTER_PACE = { timeDelay: 0, advanceDelay: 41, advanceDelay2: 48, timelineNpc: -1, pokemonNpc: 2 };
const STARTER_DELAY_LIMIT = 200 - 2 * 11 - STARTER_PACE.advanceDelay - 11 - STARTER_PACE.advanceDelay2;
const DEFAULT_DELAY = { strategy: 'fixed', base: 100, nextEstimate: 100, window: 5 };
const DEFAULT_STARTER_DELAY = { ...DEFAULT_DELAY, base: 66, nextEstimate: 66 };
const DEFAULT_REVERSE_WINDOW = 500;
const DEFAULT_SHINY_THRESHOLD = 4;
const DEFAULT_STARTER_SHINY_THRESHOLD = 5;
const DEFAULT_CORRECTION = { maxAdv: 900_000, attempts: 2, onFail: 'nextRound', reseedAttempts: 1 };
const SYNC_MODES = { off: 0, noSync: 1, sync: 2 };
const STARTER_PREFIX = '__builtin__/bdsp-starter/';
const STARTS = { script: 'script', capture: 'capture', correction: 'reidentify' };
const LOOPS = { once: 'single', count: 'count', infinite: 'infinite' };
const DELAYS = {
  fixed: 'fixed', last: 'last', mode: 'mode', median: 'median', rolling: 'mean',
  ema: 'ema', trimmed: 'trimmed_mean', dense: 'dense_interval',
};
const OCR_FIELDS = new Map([
  ['shinyDialog', 'shiny_dialog'], ['starterBattle', 'starter_battle'], ['nature', 'nature'],
  ['characteristic', 'characteristic'], ['hp', 'hp'], ['atk', 'attack'], ['def', 'defense'],
  ['spa', 'sp_attack'], ['spd', 'sp_defense'], ['spe', 'speed'],
]);
const REVERSE_FIELDS = ['nature', 'characteristic', 'hp', 'atk', 'def', 'spa', 'spd', 'spe'];
const CHARACTERISTIC_NAMES = new Set([...characteristics, '喜欢跑步', '冒失', '有点轻浮', '非常讲究', '意志坚强', '讨厌输', '有一点点爱逞强', '很爱面子']);

function integer(value, min, max, label) {
  if (!Number.isSafeInteger(value) || value < min || value > max) {
    throw new Error(`${label}须为 ${min}–${max} 的整数。`);
  }
  return value;
}

function option(value, choices, label) {
  if (typeof value !== 'string' || !Object.hasOwn(choices, value)) throw new Error(`${label}无效。`);
  return choices[value];
}

function object(value, label) {
  if (!value || typeof value !== 'object' || Array.isArray(value)) throw new Error(`${label}无效。`);
  return value;
}

function vector(value, defaults, min, max, label, nullable = false) {
  if (value === undefined) return defaults;
  if (!Array.isArray(value) || value.length !== defaults.length) throw new Error(`${label}须填写 ${defaults.length} 项。`);
  return Array.from(value, entry => nullable && entry === null ? null : integer(entry, min, max, label));
}

function rangeOrder(min, max, label) {
  if (min.some((value, index) => value !== null && max[index] !== null && value > max[index])) {
    throw new Error(`${label}的下限不能大于上限。`);
  }
}

function projectFilter(value) {
  const group = object(value, '目标条件组');
  const requestedNatures = group.natures ?? [];
  const requestedCharacteristics = group.characteristics ?? [];
  const requestedCharacteristicIds = group.characteristicIds ?? [];
  if (!Array.isArray(requestedNatures) || requestedNatures.length > 25 || requestedNatures.some(name => !natures.includes(name))) {
    throw new Error('性格条件有无效项目。');
  }
  if (!Array.isArray(requestedCharacteristics) || requestedCharacteristics.length > 30 || requestedCharacteristics.some(name => !CHARACTERISTIC_NAMES.has(name))) {
    throw new Error('个性条件有无效项目。');
  }
  if (!Array.isArray(requestedCharacteristicIds) || requestedCharacteristicIds.length > 30) throw new Error('个性编号条件无效。');
  const characteristicIds = requestedCharacteristicIds.map(id => integer(id, 0, 29, '个性编号'));
  const ivMin = vector(group.ivMin, Array(6).fill(0), 0, 31, '个体值下限');
  const ivMax = vector(group.ivMax, Array(6).fill(31), 0, 31, '个体值上限');
  const statMin = vector(group.statMin, Array(6).fill(null), 1, 999, '能力值下限', true);
  const statMax = vector(group.statMax, Array(6).fill(null), 1, 999, '能力值上限', true);
  const [heightMin, heightMax] = vector(group.height, [0, 255], 0, 255, '身高范围');
  const [weightMin, weightMax] = vector(group.weight, [0, 255], 0, 255, '体重范围');
  rangeOrder(ivMin, ivMax, '个体值');
  rangeOrder(statMin, statMax, '能力值');
  rangeOrder([heightMin, weightMin], [heightMax, weightMax], '身高/体重');
  return {
    shiny: option(group.shiny ?? 'any', { any: 255, none: 0, star: 1, square: 2, either: 3 }, '异色条件'),
    ability: group.ability === undefined || group.ability === 'any' ? 255 : integer(group.ability, 0, 2, '特性编号'),
    gender: option(group.gender ?? 'any', { any: 255, male: 0, female: 1, genderless: 2 }, '性别条件'),
    natures: natures.map(name => requestedNatures.length === 0 || requestedNatures.includes(name)),
    characteristics: requestedCharacteristics.slice(),
    ...(characteristicIds.length ? { characteristicIds } : {}),
    ivMin, ivMax, statMin, statMax, heightMin, heightMax, weightMin, weightMax,
  };
}

function profileFor(target, profile) {
  const value = profile ?? { version: target.version === 'SP' ? 'SP' : 'BD', tid: 12345, sid: 54321 };
  if (!['BD', 'SP'].includes(value.version) || (target.version !== 'BDSP' && target.version !== value.version)) {
    throw new Error('目标宝可梦与所选游戏版本不匹配。');
  }
  return {
    version: value.version,
    tid: integer(value.tid, 0, 65535, 'TID'),
    sid: integer(value.sid, 0, 65535, 'SID'),
  };
}

function existingSeed(value) {
  const { seed0, seed1, adv } = object(value, '已有 Seed');
  const pair = [seed0, seed1];
  if (pair.some(item => typeof item !== 'string' || !/^[0-9a-f]{1,16}$/i.test(item)) || pair.every(item => /^0+$/.test(item))) {
    throw new Error('请输入 1–16 位十六进制 Seed0/Seed1，且不能同为 0。');
  }
  return {
    words: pair.flatMap(item => item.toUpperCase().padStart(16, '0').match(/.{8}/g)),
    advance: integer(adv, 0, 1_000_000_000, '当前 Adv'),
  };
}

function viewSize(video) {
  return { width: video?.width ?? video?.sourceWidth, height: video?.height ?? video?.sourceHeight };
}

function inFrame(rect, video) {
  const { x, y, w, h } = rect ?? {};
  const { width, height } = viewSize(video);
  return [x, y, w, h].every(Number.isSafeInteger) && x >= 0 && y >= 0 && w > 0 && h > 0 && x <= width - w && y <= height - h;
}

function projectBlink(saved, video, { starter = false, postTransition = false, start = 'capture', seed } = {}) {
  if (!saved?.hasTemplate || typeof saved.templateUrl !== 'string' || saved.templateUrl.length > 1_500_000 ||
      !/^data:image\/png;base64,[a-z\d+/]+={0,2}$/i.test(saved.templateUrl)) {
    throw new Error('请截取并保存可用的眼睛模板。');
  }
  if (saved.templateDetailed === false) throw new Error('眼睛模板缺少图像细节，请重新截取。');
  const { roi, templateSize, threshold } = saved;
  if (!roi || ![roi.x, roi.y, roi.w, roi.h].every(Number.isSafeInteger) || roi.x < 0 || roi.y < 0 || roi.w < 2 || roi.h < 2 ||
      (video && !inFrame(roi, video))) throw new Error('Seed 识别区域无效或超出当前原始画面。');
  if (!templateSize || templateSize.w < 2 || templateSize.h < 2 || templateSize.w > 512 || templateSize.h > 512 ||
      templateSize.w > roi.w || templateSize.h > roi.h) throw new Error('眼睛模板须为 2–512 像素，并完整放入识别区域。');
  const minThreshold = start === 'munchlax' ? 0.4 : 0.01;
  if (!Number.isFinite(threshold) || threshold <= minThreshold || threshold >= 1) {
    throw new Error(`匹配阈值须大于 ${minThreshold} 且小于 1。`);
  }
  const timing = starter ? STARTER_PACE : saved.advanced ?? {};
  const timeDelay = timing.timeDelay ?? 0;
  if (!Number.isFinite(timeDelay) || timeDelay < 0 || timeDelay > 999) throw new Error('时间延迟须在 0–999 秒之间。');
  const { width, height } = viewSize(video);
  return {
    mode: start === 'reidentify' || start === 'munchlax' ? start : 'recover',
    eye: saved.templateUrl,
    roi: { x: roi.x, y: roi.y, width: roi.w, height: roi.h },
    sourceWidth: width,
    sourceHeight: height,
    threshold,
    npc: starter ? 1 : integer(saved.npc, 0, 999, 'NPC 数'),
    noisy: !starter && (postTransition || saved.onePkNpc === true),
    timeDelay,
    advanceDelay: integer(timing.advanceDelay ?? 0, 0, 9999, 'Advance Delay'),
    advanceDelay2: integer(timing.advanceDelay2 ?? 0, 0, 9999, 'Advance Delay 2'),
    timelineNpc: integer(timing.timelineNpc ?? 0, -1, 999, 'Timeline NPC'),
    pokemonNpc: integer(timing.pokemonNpc ?? 0, 0, 999, '宝可梦 NPC'),
    menuClose: starter,
    ...(seed ? { seed: seed.words } : {}),
  };
}

function scriptParameter(text, name) {
  for (const line of text.split(/\r?\n/)) {
    const match = line.match(/^\s*(_[^=\s]+)\s*=\s*(.*)$/u);
    if (match?.[1] === name) return match[2].replace(/\s+#.*$/u, '').trim();
  }
  return undefined;
}

function fixedScriptValue(text, name, required = false) {
  const value = scriptParameter(text, name);
  if (value === undefined && !required) return undefined;
  if (value === undefined) throw new Error(`脚本缺少 ${name} 参数。`);
  if (!/^[+-]?\d+$/.test(value)) throw new Error(`${name} 必须是固定整数。`);
  return integer(Number(value), 0, 1_000_000, name);
}

function checkItem(items, { id, group, label, required = true, why, fix }, action) {
  return Promise.resolve().then(action).then(({ value, detail, data } = {}) => {
    items.push({ id, group, label, status: 'ok', required, ...data, ...(detail && { detail }), ...(why && { why }), ...(fix && { fix }) });
    return value;
  }, error => {
    items.push({ id, group, label, status: required ? 'missing' : 'warn', required, detail: error.message,
      ...(id === 'delay' && error.delay && { delay: error.delay }), ...(why && { why }), ...(fix && { fix }) });
    return undefined;
  });
}

async function readStarterScript(root, name) {
  const desired = root ? [root] : [path.join(__dirname, '..', 'data', 'bdsp-starter'),
    path.join(__dirname, '../../src/auto_bdsp_rng/automation/auto_rng/starter_assets')];
  for (const directory of desired) {
    const file = path.join(directory, name);
    try {
      const info = await lstat(file);
      if (!info.isFile() || info.size > 1024 * 1024) throw new Error(`固定脚本 ${name} 无效。`);
      return await readFile(file, 'utf8');
    } catch (error) {
      if (error.code !== 'ENOENT') throw error;
    }
  }
  throw new Error(`找不到御三家内置脚本 ${name}。`);
}

function shinyThresholds(config) {
  const legacyStarter = config.starterAuto === true && config.starterShinyThresholdSec == null;
  return {
    shinyThresholdSec: legacyStarter ? DEFAULT_SHINY_THRESHOLD : config.shinyThresholdSec ?? DEFAULT_SHINY_THRESHOLD,
    starterShinyThresholdSec: config.starterShinyThresholdSec ??
      (legacyStarter ? config.shinyThresholdSec : undefined) ?? DEFAULT_STARTER_SHINY_THRESHOLD,
  };
}

function ordinaryDelay(config, species) {
  return config.delaysBySpecies?.[species] ??
    ((config.delaySpecies === species || (config.delaySpecies == null && config.target?.species === species && !isDefaultDelay(config.delay)))
      ? config.delay : undefined);
}

function selectedDelay(config, species, samples) {
  const manual = ordinaryDelay(config, species);
  if (!config.starterAuto || !STARTER_SPECIES.has(species)) return manual ?? DEFAULT_DELAY;
  return config.starterDelaysBySpecies?.[species] ??
    (config.target?.species === species ? config.starterDelay : undefined) ?? manual ??
    (samples.length ? DEFAULT_DELAY : DEFAULT_STARTER_DELAY);
}

function projectDelay(delay) {
  const strategy = option(delay.strategy, DELAYS, 'Delay 策略');
  const baseline_delay = integer(delay.base, 0, 2_147_483_647, '基础 Delay');
  const window_size = integer(delay.window, 1, 1000, 'Delay 窗口');
  const multi_candidate_policy = option(delay.multiCandidatePolicy ?? 'ignore', { ignore: 'ignore', weighted: 'weighted' }, '多候选策略');
  const ewma_alpha = delay.ewmaAlpha ?? 0.5;
  if (!Number.isFinite(ewma_alpha) || ewma_alpha < 0.01 || ewma_alpha > 1) throw new Error('指数平滑系数须在 0.01–1 之间。');
  const dense_interval_width = integer(delay.denseIntervalWidth ?? 2, 0, 100, '密集区间宽度');
  return { strategy, baseline_delay, multi_candidate_policy, window_size, ewma_alpha, dense_interval_width };
}

function createHuntConfig({ seedConfig, getVideo, getDevices = () => ({}), scripts, ocr, starterRoot, getProfile,
  scriptRoot, ensureOcr, isCaptureBusy, loadDelay = () => [], estimateDelay } = {}) {
  async function resolveDelay(delay, samples, starter, signal) {
    const config = projectDelay(delay);
    const effectiveSamples = delayWindow(config, samples);
    const nextEstimate = config.strategy === 'fixed' || !effectiveSamples.length ? config.baseline_delay
      : (await estimateDelay?.({ config, samples: effectiveSamples }, signal)) ?? config.baseline_delay;
    const resolved = { strategy: delay.strategy, base: config.baseline_delay, window: config.window_size, nextEstimate,
      ...(delay.multiCandidatePolicy !== undefined && { multiCandidatePolicy: config.multi_candidate_policy }),
      ...(delay.ewmaAlpha !== undefined && { ewmaAlpha: config.ewma_alpha }),
      ...(delay.denseIntervalWidth !== undefined && { denseIntervalWidth: config.dense_interval_width }) };
    // b6473dc defines a per-species recommendation table. It contains no entries.
    // Keep the optional field available when that data is supplied.
    if (Number.isInteger(delay.recommendedBase)) resolved.recommendedBase = delay.recommendedBase;
    if (starter && nextEstimate >= STARTER_DELAY_LIMIT) {
      throw Object.assign(new Error(`御三家固定 200 帧窗口要求实际 Delay 小于 ${STARTER_DELAY_LIMIT}。`), { delay: resolved });
    }
    return { config, delay: resolved, samples: effectiveSamples };
  }
  async function inspect(input, { validateScripts = false, signal, assertCurrent = () => signal?.throwIfAborted() } = {}) {
    assertCurrent();
    const config = structuredClone(input ?? {});
    const items = [];
    const video = getVideo?.();
    const devices = getDevices();
    const starter = config.starterAuto === true;
    const thresholds = shinyThresholds(config);
    const shinyThreshold = starter ? thresholds.starterShinyThresholdSec : thresholds.shinyThresholdSec;
    const mainSeedId = starter ? STARTER_ID : config.seedConfigId;
    const selected = config.scripts ?? {};
    const hasTransition = !starter && Boolean(selected.transition);
    const usesReverse = starter || Boolean(selected.reverse);
    const escape = !starter && config.escapeContinue === true;
    const start = Object.hasOwn(STARTS, config.start) ? STARTS[config.start] : undefined;
    const getOption = async (id, label, action) => checkItem(items, { id, group: 'target', label }, action);
    const targetState = await checkItem(items, { id: 'target', group: 'target', label: '目标精灵', fix: { kind: 'addTarget' } }, async () => {
      const target = TARGETS.get(config.target?.species);
      if (!target) throw new Error('请先选择一个有效的定点目标。');
      if (starter && !STARTER_SPECIES.has(target.speciesId)) throw new Error('御三家全自动仅支持草苗龟、小火焰猴与波加曼。');
      const groups = config.target.groups;
      if (!Array.isArray(groups) || !groups.length || groups.length > 20) throw new Error('请设置 1–20 组目标条件。');
      const filters = Array.from(groups, projectFilter);
      const profile = profileFor(target, await getProfile?.(target, config));
      return { value: { target, profile, filters }, detail: `${target.species} · ${filters.length} 组条件` };
    });
    const run = await getOption('parameters', '运行参数', () => {
      if (!start || (starter && start === 'reidentify')) throw new Error('御三家可从测种脚本或捕获 Seed 开始，请检查运行起点。');
      const loopMode = option(config.loop?.kind, LOOPS, '循环模式');
      const loopCount = loopMode === 'count' ? integer(config.loop.count, 1, 1_000_000, '循环次数') : 1;
      const maxAdvances = integer(config.range, 0, 1_000_000_000, '搜索帧数');
      const maxWait = integer(config.maxWait, 0, 1_000_000_000, '最大等待帧数');
      const reverseWindow = starter ? DEFAULT_REVERSE_WINDOW : integer(config.reverseWindow ?? DEFAULT_REVERSE_WINDOW, 0, 10_000, '反查窗口');
      if (!Number.isFinite(shinyThreshold) || shinyThreshold < 0 || shinyThreshold > 300 || (starter && shinyThreshold === 0)) {
        throw new Error(starter ? '御三家判闪阈值须大于 0 且不超过 300 秒。' : '判闪阈值须在 0–300 秒之间。');
      }
      if (escape && shinyThreshold === 0) throw new Error('启用逃跑续搜后必须将判闪阈值设为大于 0。');
      const correction = { ...DEFAULT_CORRECTION, ...config.correction };
      const correctionMax = integer(correction.maxAdv, 0, 1_000_000, '过帧后重测阈值');
      const failurePolicy = option(correction.onFail, { nextRound: 'next_round', reseed: 'recapture_seed' }, '校正失败处理');
      const reseedAttempts = integer(correction.reseedAttempts, 1, 100, '重测尝试次数');
      const attempts = integer(correction.attempts, 1, 100, '校正尝试次数');
      const syncMode = starter ? 0 : option(config.syncMode ?? 'off', SYNC_MODES, '首位精灵同步策略');
      const syncNature = syncMode ? config.syncNature : '';
      if (syncMode && !natures.includes(syncNature)) throw new Error('请选择同步精灵的性格。');
      const transitionReserve = hasTransition ? integer(config.transitionReserve, 0, 1_000_000_000, '过场预留帧数') : 0;
      return { value: { loopMode, loopCount, maxAdvances, maxWait, shinyThreshold, correctionMax, failurePolicy,
        reseedAttempts, attempts, transitionReserve, syncMode, syncNature, reverseWindow }, detail: '运行参数已就绪' };
    });
    const resolvedDelay = await getOption('delay', 'Delay 策略', async () => {
      const species = targetState?.target.speciesId ?? config.target?.species;
      const samples = targetState ? await loadDelay(species) : [];
      const value = await resolveDelay(selectedDelay(config, species, samples), samples, starter, signal);
      const { delay } = value;
      return { value, detail: `基础 Delay ${delay.base} · 下轮预计 ${delay.nextEstimate}`, data: { delay } };
    });

    await checkItem(items, { id: 'video', group: 'device', label: '视频源', fix: { kind: 'connectVideo' } }, () => {
      const { width, height } = viewSize(video);
      if (!video?.sharedMemory || !Number.isSafeInteger(width) || !Number.isSafeInteger(height) || width < 2 || height < 2) {
        throw new Error('请连接视频源并等待画面。');
      }
      if (isCaptureBusy?.()) throw new Error('请先停止手动测种或校正。');
      return { detail: devices.video?.device ?? `${width} × ${height}` };
    });
    await checkItem(items, { id: 'easycon', group: 'device', label: '伊机控', fix: { kind: 'connectEasyCon' } }, () => {
      if (devices.easycon?.status !== 'connected') throw new Error('请连接伊机控。');
      if (devices.easycon.busyBy && devices.easycon.busyBy === 'editor') throw new Error('请先停止运行中的手动脚本。');
      return { detail: devices.easycon.port ?? '已连接' };
    });
    let seed;
    if (start === 'reidentify') {
      seed = await checkItem(items, { id: 'existingSeed', group: 'seed', label: '已有 Seed', fix: { kind: 'enterSeed' } }, () => {
        const value = existingSeed(config.existingSeed);
        return { value, detail: `Adv ${value.advance}` };
      });
    }
    async function checkBlink(id, label, configId, options) {
      return checkItem(items, { id, group: 'seed', label, fix: { kind: 'editSeedConfig', configId: configId ?? '' } }, async () => {
        if (!configId) throw new Error('请选择 Seed 配置。');
        const saved = await seedConfig?.get(configId);
        assertCurrent();
        return { value: projectBlink(saved, video, options), detail: `${saved.id}${options.starter ? '（御三家固定）' : ''}` };
      });
    }
    const blink = await checkBlink('seedConfig', 'Seed 配置', mainSeedId, { starter, start, seed });
    const exitBlink = hasTransition ? await checkBlink('transitionConfig', '过场 Seed 配置', config.transitionConfigId,
      { postTransition: true }) : undefined;

    const nativeScripts = {};
    let scriptWaitFrames = 0;
    async function readSlot(slot, nativeSlot, label, { required = true, why } = {}) {
      const script = await checkItem(items, { id: slot, group: 'script', label, required, why,
        fix: { kind: 'pickScript', slot } }, async () => {
        signal?.throwIfAborted();
        if (!selected[slot]) throw new Error('未选择脚本。');
        const relative = scriptPath(selected[slot]);
        if (relative.startsWith(STARTER_PREFIX)) throw new Error('所选脚本必须来自用户脚本目录。');
        const text = scriptText((await scripts.request('scripts.read', { path: relative })).text);
        assertCurrent();
        if (!text.trim()) throw new Error('所选脚本没有内容。');
        if (nativeSlot === 'advance' && scriptParameter(text, '_目标帧数') === undefined) throw new Error('过帧脚本缺少 _目标帧数 参数。');
        let flash;
        if (nativeSlot === 'hit') {
          flash = fixedScriptValue(text, '_闪帧');
          if ([481, 488].includes(config.target?.species)) fixedScriptValue(text, '_瞬移精灵槽位', true);
        }
        if (validateScripts && scripts?.validateTaskScript) await scripts.validateTaskScript(relative, { text, signal });
        assertCurrent();
        if (flash !== undefined) scriptWaitFrames = flash;
        return { value: { path: relative, text }, detail: relative };
      });
      if (script) nativeScripts[nativeSlot] = script;
    }
    if (starter) {
      const fixed = await checkItem(items, { id: 'starterScripts', group: 'script', label: '御三家脚本' }, async () => {
        const entries = [];
        for (const [slot, filename] of [['seed', 'seed.ecs'], ['reverse', 'reverse.ecs']]) {
          signal?.throwIfAborted();
          const relative = STARTER_PREFIX + filename;
          const text = scriptText(await readStarterScript(starterRoot, filename));
          assertCurrent();
          if (!text.trim()) throw new Error(`内置御三家脚本 ${filename} 没有内容。`);
          if (validateScripts && scripts?.validateTaskScript) await scripts.validateTaskScript(relative, { text, signal });
          assertCurrent();
          entries.push([slot, { path: relative, text }]);
        }
        return { value: Object.fromEntries(entries), detail: '已绑定内置测种和反查脚本' };
      });
      if (fixed) Object.assign(nativeScripts, fixed);
    } else {
      const needsSeed = start === 'script' || (run ? run.loopMode !== 'single' : config.loop?.kind !== 'once');
      await readSlot('seed', 'seed', '测种脚本', { required: needsSeed,
        why: needsSeed ? '当前起点或后续轮次需要重新测种。' : '单次且从捕获或校正开始时可省略。' });
      await readSlot('advance', 'advance', '过帧脚本');
      await readSlot('shiny', 'hit', '撞闪脚本');
      await readSlot('reverse', 'reverse', '捕捉反查脚本', { required: usesReverse, why: '反查可验证个体并记录 Delay 样本。' });
      if (hasTransition) await readSlot('transition', 'exit', '过场脚本');
      if (escape) await readSlot('escape', 'escape', '逃跑脚本');
    }
    if (!starter && selected.record) await readSlot('record', 'record', '录像脚本');

    const ocrRegions = {};
    const usesShinyOcr = shinyThreshold > 0;
    const requiredOcr = [...(usesShinyOcr ? ['shinyDialog', ...(STARTER_SPECIES.has(config.target?.species) ? ['starterBattle'] : [])] : []),
      ...(usesReverse ? REVERSE_FIELDS : [])];
    let regions;
    try {
      if (requiredOcr.length) regions = await ocr?.request('ocr.regions', video ? {
        width: video.sourceWidth ?? video.width, height: video.sourceHeight ?? video.height,
      } : {});
    }
    catch (error) {
      items.push({ id: 'ocr', group: 'ocr', label: 'OCR 区域', required: true, status: 'missing', detail: error.message, fix: { kind: 'openOcr' } });
    }
    if (regions || !items.some(item => item.id === 'ocr')) {
      const byId = new Map(Array.isArray(regions) ? regions.map(region => [region.id, region]) : []);
      for (const id of requiredOcr) {
        const region = byId.get(id);
        const label = region?.label ?? ({ shinyDialog: '判闪对话', starterBattle: '御三家战斗按钮', nature: '性格',
          characteristic: '个性', hp: 'HP', atk: '攻击', def: '防御', spa: '特攻', spd: '特防', spe: '速度' })[id];
        await checkItem(items, { id: `ocr.${id}`, group: 'ocr', label, fix: { kind: 'openOcr', region: id } }, () => {
          const rect = region?.rect;
          if (region?.invalid || !rect || !(rect.w > 0 && rect.h > 0) || (video && !inFrame(rect, video))) {
            throw new Error('请在当前视频画面中设置识别区域。');
          }
          ocrRegions[OCR_FIELDS.get(id)] = [rect.x, rect.y, rect.w, rect.h];
          return { detail: `${rect.w} × ${rect.h}${region.isDefault ? '（默认）' : ''}` };
        });
      }
    }
    if (requiredOcr.length && validateScripts && ensureOcr && !items.some(item => item.required && item.status === 'missing')) {
      await checkItem(items, { id: 'ocr.runtime', group: 'ocr', label: 'OCR 运行时', fix: { kind: 'openOcr' } }, async () => {
        await ensureOcr();
        assertCurrent();
        return { detail: '已就绪' };
      });
    }
    assertCurrent();
    const missing = items.filter(item => item.required && item.status === 'missing');
    if (missing.length) return { items, missing };
    const currentVideo = getVideo?.();
    if (!currentVideo || currentVideo.sourceId !== video.sourceId || currentVideo.session !== video.session) {
      const disconnected = items.find(item => item.id === 'video');
      Object.assign(disconnected, { status: 'missing', detail: '视频来源已变化，请重新检查。' });
      return { items, missing: [disconnected] };
    }
    const { target, filters, profile } = targetState;
    const { record, ...workerScripts } = nativeScripts;
    const { config: delayConfig, delay, samples: delaySamples } = resolvedDelay;
    const parameters = {
      target: target.speciesKey, target_species: target.speciesId, filters, lead: 255,
      start, loop_mode: run.loopMode, loop_count: run.loopCount, max_advances: run.maxAdvances, paged_search: true,
      fixed_delay: delay.nextEstimate, max_wait_frames: run.maxWait,
      reseed_threshold_frames: run.correctionMax, reidentify_max_attempts: run.attempts,
      reidentify_failure_policy: run.failurePolicy, reidentify_seed_max_attempts: run.reseedAttempts,
      reseeding_threshold: run.transitionReserve, reverse_lookup_window: run.reverseWindow,
      auto_reverse: Boolean(nativeScripts.reverse), escape_continue: escape,
      sync_mode: run.syncMode, sync_nature: run.syncNature, starter_automation: starter,
      shiny_threshold_seconds: run.shinyThreshold, record_shiny: starter || Boolean(record),
      blink_name: mainSeedId, exit_blink_name: hasTransition ? config.transitionConfigId : '',
      ...(seed ? { initial_advances: seed.advance } : {}),
    };
    const nativeConfig = { kind: 'static', species: target.speciesId, parameters, scripts: workerScripts,
      blink, ...(exitBlink ? { exitBlink } : {}), video: { sharedMemory: video.sharedMemory },
      ...(scriptRoot ? { scriptRoot: path.resolve(scriptRoot) } : {}) };
    const frozen = { delay: delay.nextEstimate, strategy: delay.strategy, species: target.speciesId,
      target: config.target, scriptWaitFrames, shinyThresholdSec: run.shinyThreshold };
    return { items, missing, nativeConfig, frozen, scripts: nativeScripts, target, profile, delayConfig, delaySamples, ocrRegions, video };
  }

  return {
    resolveDelay,
    async preflight(config, options) { return (await inspect(config, options)).items; },
    async prepare(config, options = {}) {
      const output = await inspect(config, { ...options, validateScripts: true });
      if (output.missing.length) {
        const error = new Error(output.missing.map(item => `${item.label}：${item.detail}`).join('\n'));
        throw Object.assign(error, { code: 'HUNT_PREFLIGHT', items: output.items });
      }
      return output;
    },
  };
}

function isDefaultDelay(delay = DEFAULT_DELAY) {
  return delay.strategy === DEFAULT_DELAY.strategy && delay.base === DEFAULT_DELAY.base && delay.window === DEFAULT_DELAY.window &&
    (delay.multiCandidatePolicy ?? 'ignore') === 'ignore' && (delay.ewmaAlpha ?? 0.5) === 0.5 && (delay.denseIntervalWidth ?? 2) === 2;
}

module.exports = { createHuntConfig, projectBlink, projectDelay, selectedDelay, ordinaryDelay, shinyThresholds, isDefaultDelay, DEFAULT_REVERSE_WINDOW,
  STARTER_SPECIES, STARTER_DELAY_LIMIT, DEFAULT_DELAY,
  DEFAULT_STARTER_DELAY, DEFAULT_CORRECTION, DEFAULT_SHINY_THRESHOLD, DEFAULT_STARTER_SHINY_THRESHOLD };
