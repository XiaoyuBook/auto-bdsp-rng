/**
 * 样例后端：实现 Backend 接口，用本地样例数据与事件回放驱动前端。
 * 只用于开发与验收；所有数据带「样例数据」标记，不代表真实计算结果。
 */
import type {
  ActivitySnapshot, AppliedStaticProfile, SearchSnapshot, AcceptedCapture, LastSuccessfulSeed, CaptureMode, HuntDelayUpdate, Backend, BackendEvent, Candidate, Commands, Devices, HuntConfig, HuntDelay, LogEntry, LogSource, Level, OcrRegion,
  Phase, PreflightItem, Progress, RoundSummary, ScriptRunState, SeedConfig, StaticRow, StopReport, TidConfig,
  TidRow, TimelineItem, StartPoint, TaskKind, NamingResult, Rect, SeedPreview, TemplateDraft, ImageLabel, TargetFilter,
} from '../contract/types';
import { NATURES, isStarter, spName, speciesById } from '../data/game';
import { SCRIPT_FILES, scriptText } from './scripts';

import { SampleMatcher, type Template } from './match';
import { copyText, downloadText, fmtInt, tid6 } from '../lib/format';
import { activeFields, filterCharacteristicIds, IV_RANGE, migrateTarget, SIZE_RANGE, STAT_RANGE, targetDetail, targetSummary } from '../lib/target';
import { applyHuntDelayUpdates, DEFAULT_HUNT_PROFILE, huntDelay, huntShinyThreshold, HUNT_PROFILE_ERROR, HUNT_VERSION_LABELS, normalizeHuntConfig, STARTER_DELAY_LIMIT, validHuntProfile } from '../lib/hunt';
import { labelProblems } from '../lib/labels';
import { validSeedTimeDelay } from '../lib/seedConfig';

// SPEC-08: 固定策略直接回显输入，动态策略只显示夹具或已有响应，不在浏览器估算。
const displayDelay = (delay: HuntDelay): HuntDelay => ({ ...delay, nextEstimate: delay.strategy === 'fixed' ? delay.base : delay.nextEstimate });

// SPEC-09/9C：先检查整批对象，再改动样例配置和推送估算。未提供列表与显式空列表仍按原语义区分。
function isObject(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === 'object' && !Array.isArray(value);
}

function checkDelayUpdates(p: Record<string, unknown>, saving: boolean) {
  const policy = (value: unknown) => isObject(value) && typeof value.strategy === 'string'
    && [value.base, value.nextEstimate, value.window].every(Number.isInteger);
  const update = (value: unknown) => isObject(value) && Number.isInteger(value.species)
    && typeof value.starter === 'boolean' && policy(value.delay);
  if (('delayUpdate' in p && (!saving || 'config' in p || 'delayUpdates' in p || 'starterDelayUpdates' in p || !update(p.delayUpdate)))
    || ('delayUpdates' in p && (!Array.isArray(p.delayUpdates) || !p.delayUpdates.every(update)))
    || ('starterDelayUpdates' in p && (!isObject(p.starterDelayUpdates) || !Object.values(p.starterDelayUpdates).every(policy)))) {
    throw new Error('定点 Delay 更新格式无效，原配置未修改。');
  }
}

// SPEC-22/9C：起点是字符串，轮次是带 kind 的对象。不能把位置数组或对象形式的起点交给回放。
function checkRunOptions(config: HuntConfig | TidConfig, allowCorrection: boolean) {
  const start = config.start;
  const loop = config.loop;
  if (!(start === 'script' || start === 'capture' || (allowCorrection && start === 'correction'))
    || !['once', 'count', 'infinite'].includes(loop?.kind)
    || (loop.kind === 'count' && !Number.isInteger(loop.count))) {
    throw new Error('起点或轮次格式无效，原配置未修改。');
  }
}

// SPEC-21/9C、接口 5a：在规范化体型和生成卡片前检查已知选项，拒绝整个损坏条件组。
function filterIssue(groups: TargetFilter[], source: 'hunt' | 'static'): string | undefined {
  const integer = (n: number, min: number, max: number) => Number.isInteger(n) && min <= n && n <= max;
  for (const group of groups) {
    if (!group || typeof group !== 'object' || Array.isArray(group)) return '目标条件须为对象';
    const { statMin, statMax, ivMin, ivMax } = group;
    if ([statMin, statMax].some((row) => row != null && (!Array.isArray(row) || row.length !== 6
      || row.some((n) => n != null && !integer(n, STAT_RANGE.min, STAT_RANGE.max))))
      || statMin?.some((n, i) => n != null && n > (statMax?.[i] ?? STAT_RANGE.max))) {
      return '目标条件的六项能力值须为 1–999 的整数或留空，且下限不能大于上限';
    }
    if ([ivMin, ivMax].some((row) => row != null && (!Array.isArray(row) || row.length !== 6
      || row.some((n) => !integer(n, IV_RANGE.min, IV_RANGE.max))))
      || ivMin?.some((n, i) => n > (ivMax?.[i] ?? IV_RANGE.max))) return '目标条件的六项个体值或上下限无效';
    for (const size of [group.height, group.weight]) {
      if (size != null && (!Array.isArray(size) || size.length !== 2 || size[0] > size[1]
        || size.some((n) => !integer(n, SIZE_RANGE.min, SIZE_RANGE.max)))) return '目标条件的体型区间无效';
    }
    for (const names of [group.natures, group.characteristics]) {
      if (names !== undefined && (!Array.isArray(names) || names.some((name) => typeof name !== 'string'))) return '目标条件的性格或个性名称无效';
    }
    const ids = group.characteristicIds;
    if (ids !== undefined && (!Array.isArray(ids) || ids.some((id) => !integer(id, 0, 29)))) return '目标条件的个性编号无效';
    // SPEC-21/9C：静态表精确比对性格，自动流程忽略首尾空白。非空个性编号优先于残留文字。
    if (group.natures?.some((name) => !NATURES.includes(source === 'hunt' ? name.trim() : name))) return '目标条件中有未知性格';
    if (!ids?.length && group.characteristics?.length && filterCharacteristicIds(group).length !== group.characteristics.length) {
      return '目标条件中有未知个性';
    }
    if (group.ability != null && group.ability !== 'any' && !integer(group.ability, 0, 2)) return '目标条件的特性无效';
    if (group.gender != null && !['any', 'male', 'female', 'genderless'].includes(group.gender)) return '目标条件的性别无效';
    if (group.shiny != null && !['any', 'none', 'star', 'square', 'either'].includes(group.shiny)) return '目标条件的异色选项无效';
  }
}

// SPEC-21：独立表的 32 位掩码只统计附加组，公共条件单独检查。自动定点不受此限制。
function staticFilterIssue(filter: TargetFilter, groups: TargetFilter[] = []) {
  if (!Array.isArray(groups) || groups.length > 32) return '独立定点表最多支持 32 组附加条件';
  return filterIssue([filter, ...groups], 'static');
}

// SPEC-05/09/31：样例只识别入口中简单的代码块和赋值行。导入、作用域与动作类型由桌面端编译检查。
function sampleAssignments(text = '') {
  const writes: { name: string; topLevel: boolean; value: number | null }[] = [];
  let depth = 0;
  for (const line of text.split('\n')) {
    const code = line.split('#', 1)[0].trim();
    if (/^(IF|FOR|WHILE|FUNC)(?:\s|$)/i.test(code)) depth++;
    if (/^(ENDIF|NEXT|END|ENDWHILE|ENDFUNC)(?:\s|$)/i.test(code)) depth--;
    const match = code.match(/^(_目标帧数|_瞬移精灵槽位|_闪帧|\$精灵切换开关|\$地下过帧)\s*((?:<<|>>|[-+*/\\%&|^])?=)(?!=)(.*)$/);
    if (!match) continue;
    const [, name, operator, rhs] = match;
    const decimal = operator === '=' && rhs.trim().match(/^([+-]?)\s*([0-9]+)$/);
    const value = decimal ? Number(decimal[1] + decimal[2]) : NaN;
    writes.push({ name, topLevel: depth === 0, value: value >= -2147483648 && value <= 2147483647 ? value : null });
  }
  return writes;
}

// SPEC-31：首处决定等待，所有入口写回都可能被缩短。缺省由软件等待，显式零保留为零。
function fixedFlashFrames(writes: ReturnType<typeof sampleAssignments>) {
  const flash = writes.filter((w) => w.name === '_闪帧');
  if (flash.some((w) => w.value === null || w.value < 0 || w.value > 1_000_000)) return null;
  return flash[0]?.value;
}

// SPEC-10/13: 现场捕获或校正可以完成首轮，空测种槽只影响后续重开。样例只展示提示。
function seedScriptCheck(config: HuntConfig | TidConfig, id: 'seed' | 'tidSeed'): PreflightItem {
  const required = config.start === 'script';
  const path = config.scripts.seed;
  return { id, group: 'script', label: id === 'seed' ? '测种脚本' : 'id 测种脚本', required,
    status: path ? 'ok' : required ? 'missing' : 'warn', detail: path ?? '未选择',
    why: required ? '从测种脚本开始需要' : '首轮可不选，未选择时无法重开下一轮', fix: { kind: 'pickScript', slot: id } };
}

type Listener = (e: BackendEvent) => void;

// SPEC-32: 对齐 bdsp_rng 的定点物种表，双版本通用仍可查两边。
const VERSION_EXCLUSIVE_SPECIES: Partial<Record<number, 'BD' | 'SP'>> = {
  243: 'BD', 244: 'BD', 245: 'BD', 250: 'BD', 483: 'BD',
  144: 'SP', 145: 'SP', 146: 'SP', 249: 'SP', 484: 'SP',
};
export type SceneId = 'setup' | 'capture' | 'waiting' | 'ocr' | 'guard' | 'starter' | 'starterUnknown' | 'tid' | 'tidDone' | 'fresh';

const PREVIEW_PREFERENCES_KEY = 'auto-bdsp-rng.sample.preview';
const SAMPLE_WORKSPACE_PREFERENCES_KEY = 'auto-bdsp-rng.sample.workspace';

function sampleWorkspacePreferences(): Commands['prefs.get']['res'] {
  try {
    const saved = JSON.parse(globalThis.localStorage?.getItem(SAMPLE_WORKSPACE_PREFERENCES_KEY) ?? '{}');
    return { previewAlwaysOnTop: false, previewShowRegions: true, zoomFactor: null, monitorCollapsed: false, monitorWidth: typeof saved?.monitorWidth === 'number' ? saved.monitorWidth : null };
  } catch {
    return { previewAlwaysOnTop: false, previewShowRegions: true, zoomFactor: null, monitorCollapsed: false, monitorWidth: null };
  }
}

function samplePreviewPreferences(): Commands['preview.prefs.get']['res'] {
  try {
    const saved = JSON.parse(globalThis.localStorage?.getItem(PREVIEW_PREFERENCES_KEY) ?? '{}');
    return { alwaysOnTop: saved?.alwaysOnTop === true, showOverlay: saved?.showOverlay !== false };
  } catch {
    return { alwaysOnTop: false, showOverlay: true };
  }
}

export const SAMPLE_FRAME = { url: './sample/frame-cave.jpg', sourceWidth: 1920, sourceHeight: 1080 };
/** 样例帧中眼睛模板所在位置（源像素） */
const EYE_TEMPLATE: Rect = { x: 884, y: 426, w: 156, h: 63 };

import { PHASE_LABEL } from '../lib/phase';

const rid = () => 'R' + Date.now().toString(36).slice(-5).toUpperCase();

export class SampleBackend implements Backend {
  private disposed = false;
  private listeners = new Set<Listener>();
  private logId = 1;
  private tlId = 1;
  private logs: LogEntry[] = [];
  private timeline: TimelineItem[] = [];
  private rounds: RoundSummary[] = [];
  private candidates = new Map<string, Candidate[]>(); // key `${runId}:${round}`
  private timers = new Set<number>();

  devices: Devices = {
    video: { status: 'connected', sourceId: 'sample-0', device: 'USB3.0 HD Video Capture', api: 'mf', sourceWidth: 1920, sourceHeight: 1080, fps: 30 },
    easycon: { status: 'connected', port: 'COM3', busyBy: null },
    ports: ['COM3', 'COM5'],
    cameras: ['USB3.0 HD Video Capture', 'OBS Virtual Camera'],
  };

  seedConfigs: SeedConfig[] = [
    {
      id: 'config_cave.json', kind: 'normal', roi: { x: 840, y: 392, w: 250, h: 128 }, threshold: 0.8, hasTemplate: true,
      npc: 0, advanced: { timeDelay: 3, advanceDelay: 0, advanceDelay2: 0, timelineNpc: 0, pokemonNpc: 0 }, onePkNpc: false,
      usedBy: ['定点乱数', '手动测种'],
    },
    {
      id: 'config_bebe.json', kind: 'normal', roi: { x: 860, y: 400, w: 210, h: 110 }, threshold: 0.75, hasTemplate: true,
      npc: 1, advanced: { timeDelay: 3, advanceDelay: 0, advanceDelay2: 0, timelineNpc: 0, pokemonNpc: 0 }, onePkNpc: false, usedBy: [],
    },
    {
      id: 'config_munchlax.json', kind: 'tid', roi: { x: 840, y: 392, w: 250, h: 128 }, threshold: 0.8, hasTemplate: true,
      npc: 0, advanced: { timeDelay: 3, advanceDelay: 0, advanceDelay2: 0, timelineNpc: 0, pokemonNpc: 0 }, onePkNpc: false, usedBy: ['TID 乱数'],
    },
    {
      id: 'config_transition.json', kind: 'transition', roi: { x: 840, y: 392, w: 250, h: 128 }, threshold: 0.8, hasTemplate: true,
      npc: 1, advanced: { timeDelay: 3, advanceDelay: 0, advanceDelay2: 0, timelineNpc: 0, pokemonNpc: 1 }, onePkNpc: false, usedBy: ['定点乱数 · 过场'],
    },
    {
      id: 'config_starter.json', kind: 'starter', roi: { x: 846, y: 398, w: 236, h: 118 }, threshold: 0.78, hasTemplate: true,
      npc: 1, advanced: { timeDelay: 0, advanceDelay: 41, advanceDelay2: 48, timelineNpc: -1, pokemonNpc: 2 }, onePkNpc: false,
      locked: ['npc', 'advanced', 'onePkNpc'],
      lockedReason: '御三家使用固定 NPC 与流程时序。',
      usedBy: ['御三家全自动'],
    },
  ];
  /** 每份配置已保存的模板；草稿模板单独存放，保存配置时才写入 */
  private templates = new Map<string, Template>();
  private drafts = new Map<string, Template>();
  private draftSeq = 1;

  hunt: HuntConfig = {
    target: { species: 493, groups: [{ shiny: 'star', natures: ['胆小'] }, { shiny: 'square', natures: ['内敛'] }] },
    seedConfigId: 'config_cave.json',
    transitionConfigId: 'config_transition.json',
    range: 1_000_000,
    maxWait: 300,
    start: 'script',
    loop: { kind: 'infinite' },
    delay: { strategy: 'fixed', base: 100, nextEstimate: 100, window: 5 },
    scripts: { seed: 'BDSP测种.txt', advance: 'bdsp过帧.txt', shiny: null, reverse: '捕捉反查脚本.txt' },
    starterAuto: false,
    autoRecordOnShiny: true,
    starterShinyThresholdSec: 5,
    syncMode: 'off',
    shinyThresholdSec: 4,
    escapeContinue: false,
    correction: { maxAdv: 900_000, attempts: 2, onFail: 'nextRound', reseedAttempts: 1 },
    transitionReserve: 500_000,
  };

  tid: TidConfig = {
    targets: [123, 777777, 202612],
    seedConfigId: 'config_munchlax.json',
    range: 30_000,
    delay: 118,
    start: 'script',
    loop: { kind: 'infinite' },
    scripts: { seed: 'id测种.txt', naming: '取名.txt' },
  };

  ocrRegions: OcrRegion[] = [
    { id: 'nature', label: '性格', group: 'pokemon', rect: { x: 1320, y: 168, w: 260, h: 56 }, isDefault: true },
    { id: 'characteristic', label: '个性', group: 'pokemon', rect: { x: 1180, y: 812, w: 560, h: 60 }, isDefault: true },
    { id: 'hp', label: 'HP', group: 'pokemon', rect: { x: 1500, y: 300, w: 180, h: 50 }, isDefault: true },
    { id: 'atk', label: '攻击', group: 'pokemon', rect: { x: 1500, y: 370, w: 180, h: 50 }, isDefault: true },
    { id: 'def', label: '防御', group: 'pokemon', rect: { x: 1500, y: 440, w: 180, h: 50 }, isDefault: true },
    { id: 'spa', label: '特攻', group: 'pokemon', rect: { x: 1500, y: 510, w: 180, h: 50 }, isDefault: true },
    { id: 'spd', label: '特防', group: 'pokemon', rect: { x: 1500, y: 580, w: 180, h: 50 }, isDefault: true },
    { id: 'spe', label: '速度', group: 'pokemon', rect: { x: 1500, y: 650, w: 180, h: 50 }, isDefault: true },
    { id: 'shinyDialog', label: '判闪对话', group: 'shiny', rect: { x: 6, y: 895, w: 1914, h: 175 }, isDefault: true },
    { id: 'starterBattle', label: '御三家战斗按钮', group: 'shiny', rect: { x: 1560, y: 700, w: 320, h: 320 }, isDefault: true },
  ];

  private defaultOcrRegions = structuredClone(this.ocrRegions);
  private matcher = new SampleMatcher(SAMPLE_FRAME.url, SAMPLE_FRAME.sourceWidth, SAMPLE_FRAME.sourceHeight);
  private preview: { configId: string; roi: Rect; threshold: number; templateDraftId?: string } | null = null;
  private liveAdv = 0;
  private preparing?: string;
  private run: null | {
    runId: string; kind: TaskKind; round: number; phase: Phase; startPoint: StartPoint; summary: RoundSummary;
    progress?: Progress; stopping?: boolean;
  } = null;
  private script: ScriptRunState = { status: 'idle', recording: 'off' };
  private scriptLines: string[] = [];
  private savedScripts = new Map<string, string>();
  private sourceSequence = 0;
  private lastStopReport: StopReport | null = null;
  private systemNotify = { enabled: false };
  private qqNotify: Commands['notify.getQqSettings']['res'] = {
    appId: '', hasSecret: false, rememberSecret: false, enabled: false, userBound: false, groupBound: false, groupOpenidCount: 0,
    userEnabled: false, groupEnabled: false, onCompleted: true, onFailed: true, onStopped: false, attachImage: false,
  };
  private qqBinding: Commands['notify.getQqBinding']['res'] = { ok: true, status: 'idle', remainingSeconds: 0, generation: 0 };
  private preferences: Commands['prefs.get']['res'] = sampleWorkspacePreferences();
  private previewPreferences = samplePreviewPreferences();
  private keyboard: Commands['controller.getKeyboard']['res'] = { enabled: false, available: true };
  private accepted: AcceptedCapture | undefined;
  private lastSuccessfulSeed: LastSuccessfulSeed | undefined;
  private manualRunning: { id: number; mode: CaptureMode; test: boolean } | null = null;
  private manualLive = false;
  private logSettings = { autoSave: true, logDirectory: '样例日志目录' };
  private updateSettings = { autoCheck: true };
  private updateStatus: Commands['app.getUpdateStatus']['res'] = { phase: 'idle' };
  private presets: Commands['static.presets']['res'] = [];
  private independentTables = new Map<string, { rows: TidRow[]; targets: Set<number> }>();
  // SPEC-09/LOOP：样例也要区分轮次记录与反查样本的生命周期，不能按时间戳跨模式划除。
  private delaySamples: { species: number; starter: boolean; round: number; value: number; excluded?: boolean }[] = [];
  /** 样例搜图标签：名称与坐标取自仓库 script/ImgLabel，模板从样例帧同位置裁出 */
  private labels: ImageLabel[] = [
    ['上吧嘴', [149, 893, 372, 78], [163, 901, 58, 61], ['红圣菇.txt', '美梦神.txt']],
    ['喷雾消失了', [416, 893, 288, 69], [433, 901, 58, 52], []],
    ['宝可表', [1850, 170, 60, 150], [1864, 199, 31, 76], ['红圣菇.txt', '美梦神.txt']],
    ['站在艾姆利多面前', [872, 305, 177, 105], [922, 334, 82, 55], []],
    ['艾姆利多出现了', [146, 890, 441, 84], [163, 898, 58, 61], []],
    ['艾姆利多在202路', [1478, 218, 75, 69], [1501, 241, 25, 25], []],
    ['艾姆利多在水域', [1454, 194, 66, 78], [1471, 220, 25, 28], []],
  ].map(([name, range, target, usedBy]) => {
    const rect = (v: unknown) => { const [x, y, w, h] = v as number[]; return { x, y, w, h }; };
    return { name: name as string, method: 1, range: rect(range), target: rect(target), matchDegree: 101, usedBy: usedBy as string[] };
  });
  private labelTemplates = new Map<string, Template>();
  private staticJobs = new Map<string, { rows: StaticRow[]; appliedProfile: AppliedStaticProfile; done: boolean; cancelled?: boolean }>();

  constructor() {
    this.matcher.ready.then(() => {
      if (this.disposed) return;
      // 样例：内置配置的模板都取自样例帧中的同一只眼睛（御三家略有不同）
      for (const c of this.seedConfigs) {
        if (!c.hasTemplate) continue;
        const r = c.kind === 'starter' ? { ...EYE_TEMPLATE, x: EYE_TEMPLATE.x + 4, y: EYE_TEMPLATE.y + 2, w: 148, h: 60 } : EYE_TEMPLATE;
        const t = this.matcher.makeTemplate(r);
        if (t) this.attachTemplate(c, t);
      }
      for (const label of this.labels) {
        const t = this.matcher.makeTemplate(label.target);
        if (t) this.attachLabelTemplate(label, t);
      }
      this.pushOverlay();
    });
  }
  /** 中文注释：窗口卸载时释放样例订阅、运行定时器和录制定时器，避免 StrictMode 重挂载串入旧场景。 */
  dispose() {
    this.disposed = true;
    this.clearRunTimers();
    clearInterval(this.recordTimer);
    this.recordTimer = 0;
    this.listeners.clear();
    this.preparing = undefined;
    this.run = null;
  }
  private attachLabelTemplate(label: ImageLabel, t: Template) {
    this.labelTemplates.set(label.name, t);
    label.templateUrl = t.url;
    label.templateSize = { w: t.rect.w, h: t.rect.h };
  }
  private attachTemplate(c: SeedConfig, t: Template) {
    this.templates.set(c.id, t);
    c.hasTemplate = true;
    c.templateUrl = t.url;
    c.templateSize = { w: t.rect.w, h: t.rect.h };
  }
  /** 实时画面使用的配置：运行中的任务优先，其次是定点任务当前选择 */
  private activeConfigId() {
    if (this.run?.kind === 'tid') return this.tid.seedConfigId;
    if (this.run?.kind === 'starter' || (this.hunt.starterAuto && isStarter(this.hunt.target.species))) return 'config_starter.json';
    return this.hunt.seedConfigId;
  }

  // ───────────── 基础设施 ─────────────
  subscribe(l: Listener) {
    // 中文注释：已卸载的样例实例禁止重新接收订阅，避免 StrictMode 旧实例被异步回调重新激活。
    if (this.disposed) return () => {};
    this.listeners.add(l);
    return () => this.listeners.delete(l);
  }
  private emit(e: BackendEvent) {
    // 卸载后的异步样例请求不得再向旧窗口发布事件，避免 StrictMode 重挂载串入旧实例。
    if (this.disposed) return;
    if (e.type === 'run.stopped') this.lastStopReport = e.report;
    for (const l of this.listeners) l(e);
  }

  private setKeyboard(enabled: boolean) {
    if (this.keyboard.enabled !== enabled) {
      this.keyboard = { ...this.keyboard, enabled };
      this.emit({ type: 'controller.keyboard', state: this.keyboard });
    }
    return { ...this.keyboard };
  }

  private announceActivity(runId?: string, preparing = false) {
    const activity: ActivitySnapshot = { busy: Boolean(runId), mode: 'normal', blockers: runId ? [{
      id: runId, kind: preparing ? 'prepare' : 'run', label: preparing ? '正在准备任务' : '正在运行任务',
      stage: preparing ? 'preparing' : 'running', cancellable: true,
    }] : [] };
    this.emit({ type: 'app.activity', activity });
  }

  private prepareRun(runId: string, kind: TaskKind, config: Pick<HuntConfig | TidConfig, 'start' | 'loop'>, run: () => void) {
    if (this.preparing || this.run) throw new Error('已有任务正在运行。');
    this.preparing = runId;
    // SPEC-LOCK/29：任务接管时结束手动录制，不把自动脚本或静态回放的按键写入玩家脚本。
    if (this.script.recording !== 'off') this.record('stop');
    this.setKeyboard(false);
    this.announceActivity(runId, true);
    this.emit({ type: 'run.preparing', runId, kind, startPoint: config.start, loop: config.loop, startedAt: Date.now() });
    this.after(350, () => {
      if (this.preparing !== runId) return;
      this.preparing = undefined;
      this.announceActivity(runId);
      run();
    });
  }

  private recordSnapshots(runId: string, round: number): SearchSnapshot[] {
    const summary = this.rounds.find((item) => item.runId === runId && item.round === round);
    const rows = this.candidates.get(`${runId}:${round}`);
    if (!summary || !rows) return [];
    const lockedRowId = rows.find((row) => row.tags?.includes('locked'))?.id;
    // SPEC-19：锁帧时的统计不含随后追加的反查证据，分页则保留两种来源。
    const rawCount = rows.filter((row) => row.source !== 'reverse').length;
    return [{ snapshotId: `${runId}:${round}:sample`, runId, round, searchId: 'sample', seedEpoch: 1,
      kind: 'initial', seed: { seed0: summary.seed0, seed1: summary.seed1 }, createdAt: summary.startedAt,
      status: 'completed', rawCount, reachableCount: rawCount, lockedRowId }];
  }
  private after(ms: number, fn: () => void) {
    // StrictMode 卸载后仍可能收到已排队的设备请求，旧实例不能重新启动计时。
    if (this.disposed) return 0;
    const id = globalThis.setTimeout(() => {
      this.timers.delete(id);
      fn();
    }, ms);
    this.timers.add(id);
    return id;
  }
  private clearRunTimers() {
    for (const timer of this.timers) globalThis.clearTimeout(timer);
    this.timers.clear();
  }
  log(source: LogSource, text: string, level: Level = 'info', ts = Date.now()) {
    const entry: LogEntry = { id: this.logId++, ts, level, source, text };
    if (this.run) {
      entry.runId = this.run.runId;
      entry.round = this.run.round;
    }
    this.logs.push(entry);
    if (this.logs.length > 10000) this.logs.shift();
    this.emit({ type: 'log', entry });
    return entry;
  }
  private tl(kind: TimelineItem['kind'], text: string, data?: TimelineItem['data'], ts = Date.now()) {
    if (!this.run) return;
    const item: TimelineItem = { id: this.tlId++, ts, runId: this.run.runId, round: this.run.round, phase: this.run.phase, kind, text, data };
    this.timeline.push(item);
    this.emit({ type: 'timeline', item });
  }

  /** 首次连接：推送当前全部状态 */
  boot(scene: SceneId) {
    // 场景与旧实例的任务、设备及预检完全独立，复用桌面重连的重置约定。
    this.emit({ type: 'sync.reset' });
    this.emit({ type: 'hello', sample: true, version: '4.0.0-ui-preview' });
    if (scene === 'fresh') {
      this.devices.video = { status: 'disconnected' };
      this.devices.easycon = { status: 'disconnected' };
    }
    this.emit({ type: 'devices', devices: this.devices });
    if (this.devices.video.status === 'connected') this.emitFrame();
    const t0 = Date.now() - 1000 * 60 * 42;
    this.log('app', '样例后端已启动：所有数据均为本地样例', 'info', t0);
    if (scene !== 'fresh') {
      this.log('easycon', '已连接 COM3（115200）', 'info', t0 + 2000);
      this.log('capture', '视频源已连接：USB3.0 HD Video Capture · Media Foundation · 1920×1080', 'info', t0 + 3000);
    }
    this.applyScene(scene);
  }

  private emitFrame() {
    this.emit({ type: 'frame', frame: { frameId: 1, sourceId: this.devices.video.sourceId, ts: Date.now(), ...SAMPLE_FRAME } });
  }

  private pushOverlay() {
    if (this.devices.video.status !== 'connected') {
      this.emit({ type: 'overlay', overlay: {} });
      return;
    }
    const p = this.preview;
    const cfgId = p?.configId ?? this.activeConfigId();
    const saved = this.seedConfigs.find((c) => c.id === cfgId) ?? this.seedConfigs[0];
    const roi = p?.roi ?? saved.roi;
    const threshold = p?.threshold ?? saved.threshold;
    const tpl = p?.templateDraftId ? this.drafts.get(p.templateDraftId) : this.templates.get(saved.id);
    const m = this.matcher.match(roi, tpl);
    const low = saved.kind === 'tid' ? 0.4 : 0.01;
    const blinking = m.score !== undefined && m.score > low && m.score < threshold;
    this.emit({
      type: 'overlay',
      overlay: {
        adv: this.run?.progress?.currentAdv ?? this.liveAdv,
        seed0: this.lastSeed?.[0],
        seed1: this.lastSeed?.[1],
        matchScore: m.score,
        threshold,
        blinking,
        matchAt: m.at,
        matchConfigId: saved.id,
        matchRoi: roi,
        matchPreview: !!p,
        matchReason: m.reason,
      },
    });
  }
  private lastSeed: [string, string] | null = ['52894F4C57C832DD', 'FB09215F46310E06'];

  private checkFrame({ frameId, sourceId }: { frameId?: number | string; sourceId?: string }) {
    if (this.devices.video.status !== 'connected' || (frameId !== undefined && frameId !== 1)
      || (sourceId !== undefined && sourceId !== this.devices.video.sourceId)) throw new Error('FRAME_EXPIRED');
  }

  // ───────────── 请求 ─────────────
  async request<K extends keyof Commands>(cmd: K, payload: Commands[K]['req']): Promise<Commands[K]['res']> {
    // SPEC-9C：与宿主一样在请求分发前拒绝位置数组，避免误写样例配置或删除历史。
    if (!isObject(payload)) throw new Error('请求参数必须是对象。');
    const p = payload as never as Record<string, any>;
    const r = (v: unknown) => v as Commands[K]['res'];
    if (cmd === 'hunt.saveConfig' || cmd === 'hunt.preflight' || cmd === 'hunt.start') {
      checkDelayUpdates(p, cmd === 'hunt.saveConfig');
    }
    // SPEC-03/15/27/30：样例也要在创建草稿、试匹配及写入前拦截数组，避免先改变页面再抛错。
    if (((cmd === 'config.captureTemplate' || cmd === 'labels.captureTemplate' || cmd === 'ocr.setRegion') && !isObject(p.rect))
      || (cmd === 'config.previewRoi' && !p.clear && !isObject(p.roi))
      || ((cmd === 'config.saveSeed' || cmd === 'labels.save') && p.mode !== 'create' && p.mode !== 'update')
      || (cmd === 'config.saveSeed' && (!isObject(p.config) || !isObject(p.config.roi)
        || (p.config.advanced !== undefined && !isObject(p.config.advanced)) || isObject(p.config.kind)))
      || ((cmd === 'labels.test' || cmd === 'labels.save') && (!isObject(p.label) || !isObject(p.label.range) || !isObject(p.label.target)))) {
      throw new Error('配置对象或选项格式无效，原配置未修改。');
    }
    // SPEC-22：样例已有预置配置，和正式网关一样在保存、预检、启动前拒绝缺字段的草稿。
    if (cmd === 'tid.saveConfig' || cmd === 'tid.preflight' || cmd === 'tid.start') {
      const fields = ['targets', 'seedConfigId', 'range', 'delay', 'start', 'loop', 'scripts'] as const;
      if (fields.some((key) => p.config?.[key] == null)) throw new Error('TID 配置不完整，原配置未修改。');
      checkRunOptions(p.config, false);
    }
    switch (cmd) {
      case 'devices.list':
        return r(structuredClone(this.devices));
      case 'devices.pinFrame':
        this.checkFrame(p);
        return r(undefined);
      case 'devices.captureSnapshot':
        this.checkFrame({});
        return r({ frameId: 1, sourceId: this.devices.video.sourceId, ts: Date.now(), ...SAMPLE_FRAME });
      case 'devices.releaseSnapshot':
        return r(undefined);
      case 'devices.connectVideo':
      case 'devices.reconnectVideo': {
        const device = p.device ?? this.devices.video.device ?? this.devices.cameras[0];
        const api = p.api ?? this.devices.video.api ?? 'auto';
        this.devices.video = { status: 'connecting', device, api };
        this.emit({ type: 'devices', devices: this.devices });
        this.after(900, () => {
          this.devices.video = { status: 'connected', device, api, sourceId: `sample-${++this.sourceSequence}`, sourceWidth: 1920, sourceHeight: 1080, fps: 30 };
          this.emit({ type: 'devices', devices: { ...this.devices } });
          this.emitFrame();
          this.pushOverlay();
          this.log('capture', `视频源已连接：${device} · 1920×1080`);
        });
        return r(undefined);
      }
      case 'devices.disconnectVideo':
        this.devices.video = { status: 'disconnected' };
        this.emit({ type: 'devices', devices: { ...this.devices } });
        this.pushOverlay();
        this.log('capture', '视频源已断开');
        return r(undefined);
      case 'devices.connectEasyCon':
      case 'devices.reconnectEasyCon': {
        const port = p.port ?? this.devices.easycon.port ?? this.devices.ports[0];
        this.devices.easycon = { status: 'connecting', port };
        this.emit({ type: 'devices', devices: { ...this.devices } });
        this.after(700, () => {
          this.devices.easycon = { status: 'connected', port, busyBy: null };
          this.emit({ type: 'devices', devices: { ...this.devices } });
          this.log('easycon', `已连接 ${port}（115200）`);
          this.refreshPreflight();
        });
        return r(undefined);
      }
      case 'devices.disconnectEasyCon':
        this.setKeyboard(false);
        if (this.script.recording !== 'off') this.record('stop');
        this.devices.easycon = { status: 'disconnected' };
        this.emit({ type: 'devices', devices: { ...this.devices } });
        this.log('easycon', '已断开伊机控');
        this.refreshPreflight();
        return r(undefined);

      case 'prefs.get': return r({ ...this.preferences });
      case 'prefs.save':
        this.preferences = { ...this.preferences, ...p };
        globalThis.localStorage?.setItem(SAMPLE_WORKSPACE_PREFERENCES_KEY, JSON.stringify({ monitorWidth: this.preferences.monitorWidth }));
        this.emit({ type: 'prefs.changed', preferences: { ...this.preferences } });
        return r({ ...this.preferences });
      case 'preview.prefs.get': return r({ ...this.previewPreferences });
      case 'preview.prefs.set': {
        if (Object.entries(p).some(([key, value]) => !['alwaysOnTop', 'showOverlay'].includes(key) || typeof value !== 'boolean')) {
          throw new Error('预览展示偏好无效。');
        }
        const next = { ...this.previewPreferences, ...p };
        globalThis.localStorage?.setItem(PREVIEW_PREFERENCES_KEY, JSON.stringify(next));
        this.previewPreferences = next;
        return r({ ...next });
      }
      case 'controller.getKeyboard': return r({ ...this.keyboard });
      case 'controller.setKeyboard':
      case 'controller.toggleKeyboard': {
        const enabled = cmd === 'controller.toggleKeyboard' ? !this.keyboard.enabled : p.enabled;
        if (typeof enabled !== 'boolean') throw new Error('键盘控制设置无效。');
        if (enabled && (this.devices.easycon.status !== 'connected' || this.devices.easycon.busyBy || this.run || this.preparing
          || ['running', 'paused', 'pausing', 'stopping'].includes(this.script.status))) {
          throw new Error('当前无法启用后台键盘控制。');
        }
        if (!enabled && this.keyboard.enabled && this.script.recording !== 'off') this.record('stop');
        return r(this.setKeyboard(enabled));
      }
      case 'controller.openGamepad':
        return r({ open: true });
      case 'pad.move':
      case 'pad.resetPosition':
        return r(undefined);
      case 'controller.standby':
      case 'controller.closeGamepad':
        this.setKeyboard(false);
        if (this.script.recording !== 'off') this.record('stop');
        if (cmd === 'controller.closeGamepad') this.emit({ type: 'controller.gamepadClosed' });
        return r(undefined);
      case 'controller.key':
      case 'controller.stick':
      case 'controller.release':
        return r(undefined);

      case 'config.listSeed':
        await this.matcher.ready;
        return r(structuredClone(this.seedConfigs));
      case 'config.saveSeed': {
        const c = p.config as SeedConfig;
        const mode = p.mode as 'create' | 'update';
        const id = String(c.id).trim();
        if (!/^[\w\-.\u4e00-\u9fa5]+\.json$/.test(id)) throw new Error('配置名只能包含字母、数字、中文、- _ .，并以 .json 结尾');
        const i = this.seedConfigs.findIndex((x) => x.id === id);
        if (mode === 'create' && i >= 0) throw new Error(`已存在同名配置 ${id}`);
        if (mode === 'update' && i < 0) throw new Error(`找不到配置 ${id}`);
        const prev = this.seedConfigs[i];
        let next: SeedConfig;
        if (prev?.locked?.length) {
          // SPEC-15: 御三家 NPC 与流程时序由文件锁定，模板、ROI 和阈值按编辑结果更新。
          next = { ...prev, roi: c.roi, threshold: c.threshold };
        } else {
          // SPEC-03/15: 预览与桌面保存共用非负有限秒数契约，避免预览接受实机无法使用的参数。
          if (!validSeedTimeDelay(c.advanced.timeDelay)) throw new Error('时间延迟必须为非负有限秒数');
          next = { ...c, id, locked: undefined, lockedReason: undefined, usedBy: prev?.usedBy ?? [] };
          if (mode === 'create' && p.copyTemplateFrom) {
            const src = this.templates.get(p.copyTemplateFrom);
            if (src) this.templates.set(id, src);
          }
        }
        if (!prev?.locked?.includes('template')) {
          const d = p.templateDraftId ? this.drafts.get(p.templateDraftId) : undefined;
          if (d) {
            this.templates.set(id, d);
            this.drafts.delete(p.templateDraftId);
          }
          const t = this.templates.get(id);
          if (t) this.attachTemplate(next, t);
          else if (!prev?.locked?.length) Object.assign(next, { hasTemplate: false, templateUrl: undefined, templateSize: undefined });
        }
        if (i >= 0) this.seedConfigs[i] = next;
        else this.seedConfigs.push(next);
        this.preview = null;
        this.pushOverlay();
        this.log('capture', `已${mode === 'create' ? '新建' : '保存'} ${id}：ROI ${next.roi.x},${next.roi.y} ${next.roi.w}×${next.roi.h} · 阈值 ${next.threshold.toFixed(2)}${p.templateDraftId ? ' · 已更新眼睛模板' : ''}`);
        this.refreshPreflight();
        return r(structuredClone(next));
      }
      case 'config.captureTemplate': {
        await this.matcher.ready;
        this.checkFrame(p);
        const t = this.matcher.makeTemplate(p.rect);
        if (!t) throw new Error('当前没有可用画面');
        const draftId = 'T' + this.draftSeq++;
        this.drafts.set(draftId, t);
        const draft: TemplateDraft = { draftId, frameId: p.frameId, sourceId: p.sourceId, rect: t.rect, url: t.url };
        return r(draft);
      }
      case 'config.previewRoi': {
        const q = p as SeedPreview;
        this.preview = 'clear' in q ? null : { configId: q.configId, roi: q.roi, threshold: q.threshold, templateDraftId: q.templateDraftId };
        await this.matcher.ready;
        this.pushOverlay();
        return r(undefined);
      }

      case 'scripts.list':
        return r(structuredClone([...SCRIPT_FILES, ...[...this.savedScripts.keys()].filter((path) => !SCRIPT_FILES.some((file) => file.path === path)).map((path) => ({ path, name: path.split('/').at(-1), category: 'misc', params: {} }))]));
      case 'scripts.read':
        return r({ text: this.savedScripts.get(p.path) ?? scriptText(p.path) });
      case 'scripts.save':
        this.savedScripts.set(p.path, p.text);
        this.log('script', `已保存 ${p.path}`);
        return r(undefined);
      case 'scripts.run':
        this.runScript(p.path, p.text);
        return r(undefined);
      case 'scripts.pause':
        if (this.script.status !== 'running') throw new Error('脚本未在运行。');
        this.setScript({ status: 'pausing' });
        this.after(300, () => {
          if (this.script.status === 'pausing') this.setScript({ status: 'paused' });
        });
        return r(undefined);
      case 'scripts.resume': {
        if (this.script.status !== 'paused') return r({ ok: false, reason: '脚本尚未暂停。' });
        const lines = (p.text as string).split('\n');
        const upto = this.script.line ?? 0;
        for (let i = 0; i < upto; i++) {
          if ((lines[i] ?? '') !== (this.scriptLines[i] ?? ''))
            return r({ ok: false, reason: `第 ${i + 1} 行已执行或正在等待，不能修改。请从第 ${upto + 1} 行开始编辑。` });
        }
        // SPEC-LOCK: 暂停后仅展示已执行行不可修改的反馈，语法及执行由 Rust 负责。
        this.scriptLines = lines;
        this.setScript({ status: 'running' });
        return r({ ok: true });
      }
      case 'scripts.stop':
        this.setScript({ status: 'stopping' });
        this.after(400, () => {
          this.setScript({ status: 'idle', action: undefined, waitLeftMs: undefined });
          this.devices.easycon.busyBy = null;
          this.emit({ type: 'devices', devices: { ...this.devices } });
          this.log('script', '脚本已停止，已释放按键');
        });
        return r(undefined);
      case 'scripts.record':
        this.record(p.action);
        return r(undefined);

      case 'hunt.delaySamples': {
        const cfg = { ...this.hunt, target: { ...this.hunt.target, species: p.species } };
        const delay = displayDelay(p.delay ?? huntDelay(cfg, p.starter, undefined, p.species));
        const samples = this.delaySamples.filter((row) => row.species === p.species && row.starter === !!p.starter)
          .sort((a, b) => b.round - a.round);
        const rows = samples.slice(p.offset, p.offset + p.limit).map(({ round, value, excluded = false }) => ({
          round, observedAt: new Date(round).toISOString(), candidates: [value], excluded,
          status: excluded ? 'excluded' : delay.strategy === 'fixed' ? 'fixed_strategy' : 'used',
        }));
        return r({ rows, total: samples.length, delay });
      }
      case 'hunt.setDelaySampleExcluded': {
        // SPEC-09：旧调用没有模式，只有一条时直接选中。重号时才按已保存的物种与模式判断。
        const matches = this.delaySamples.filter((row) => row.species === p.species && row.round === p.round);
        const starter = p.starter ?? (matches.length === 1 ? matches[0].starter : this.hunt.target.species === p.species && this.hunt.starterAuto);
        const sample = matches.find((row) => row.starter === starter);
        if (!sample) throw new Error('该轮样本已清除或属于只读旧版基线');
        sample.excluded = p.excluded;
        return r({ ok: true });
      }
      case 'hunt.clearDelaySamples':
        this.delaySamples = this.delaySamples.filter((row) => row.species !== p.species);
        return r({ ok: true });
      case 'hunt.getConfig':
        return r(this.normHunt(this.hunt));
      case 'hunt.saveConfig': {
        const request = payload as Commands['hunt.saveConfig']['req'];
        if ('calibrationThresholdSec' in request) {
          // SPEC-26/9C：与桌面事务一致，在写入时选择模式，不广播无关的 Delay 更新。
          if (['config', 'delayUpdate', 'delayUpdates', 'starterDelayUpdates'].some((key) => key in request)) throw new Error('校准阈值不能与其他配置更新混用');
          const seconds = request.calibrationThresholdSec;
          if (!Number.isFinite(seconds) || seconds < 0 || seconds > 300) throw new Error('判闪阈值必须为 0–300 秒。');
          const key = this.hunt.starterAuto ? 'starterShinyThresholdSec' : 'shinyThresholdSec';
          this.hunt = { ...this.hunt, [key]: seconds };
          return r(structuredClone(this.hunt));
        }
        if ('delayUpdate' in request) {
          const { delay, species, starter } = request.delayUpdate;
          const next = displayDelay(delay);
          if (starter && (!isStarter(species) || next.nextEstimate >= STARTER_DELAY_LIMIT)) {
            throw new Error(`御三家实际 Delay 须小于 ${STARTER_DELAY_LIMIT} 帧。`);
          }
          this.hunt = starter
            ? { ...this.hunt, starterDelaysBySpecies: { ...this.hunt.starterDelaysBySpecies, [species]: next } }
            : { ...this.hunt, delaysBySpecies: { ...this.hunt.delaysBySpecies, [species]: next }, delay: next, delaySpecies: species };
        } else {
          // SPEC-32: 越界或非整数 ID 不得覆盖已保存的玩家档案。
          if (!validHuntProfile(request.config.profile ?? DEFAULT_HUNT_PROFILE)) throw new Error(HUNT_PROFILE_ERROR);
          for (const { species, starter, delay } of request.delayUpdates ?? []) {
            if (starter && (!isStarter(species) || displayDelay(delay).nextEstimate >= STARTER_DELAY_LIMIT)) {
              throw new Error(`御三家实际 Delay 须小于 ${STARTER_DELAY_LIMIT} 帧。`);
            }
          }
          this.hunt = this.mergeHuntConfig(request.config, request.starterDelayUpdates, request.delayUpdates);
        }
        // SPEC-08/09: 样例只回显当前模式的夹具值，动态估算由真实后端负责。
        const { target: { species }, starterAuto: starter } = this.hunt;
        const { nextEstimate } = displayDelay(huntDelay(this.hunt, starter));
        this.emit({ type: 'delay.estimate', species, starter, nextEstimate, reason: 'strategy' });
        this.log('hunt', '已保存定点任务配置');
        this.pushOverlay();
        return r(structuredClone(this.hunt));
      }
      case 'hunt.preflight': {
        const items = this.huntPreflight(this.mergeHuntConfig(p.config, undefined, p.delayUpdates));
        const meta = { requestId: p.requestId, configRevision: p.configRevision };
        this.emit({ type: 'preflight', task: 'hunt', items, ...meta });
        return r(p.requestId ? { items, ...meta } : items);
      }
      case 'hunt.start': {
        const config = this.mergeHuntConfig(p.config, undefined, p.delayUpdates);
        const items = this.huntPreflight(config);
        if (items.some((i) => i.required && i.status === 'missing')) throw new Error('启动条件未满足');
        // SPEC-9C/32: 仅在启动被接收后回显已保存配置，拒绝重复启动时保留原档案。
        const runId = rid();
        this.prepareRun(runId, config.starterAuto ? 'starter' : 'hunt', config, () => this.startHuntRun(runId));
        this.hunt = config;
        return r({ runId, config: structuredClone(config) });
      }
      case 'tid.getConfig':
        return r(structuredClone(this.tid));
      case 'tid.saveConfig':
        this.tid = structuredClone(p.config);
        return r(undefined);
      case 'tid.preflight': {
        const items = this.tidPreflight(p.config);
        const meta = { requestId: p.requestId, configRevision: p.configRevision };
        this.emit({ type: 'preflight', task: 'tid', items, ...meta });
        return r(p.requestId ? { items, ...meta } : items);
      }
      case 'tid.start': {
        // SPEC-22/LOCK：显式保存允许空池，启动须先通过预检和独占准入。拒绝的草稿不参与后续回放。
        const config = structuredClone(p.config);
        if (this.tidPreflight(config).some((i) => i.required && i.status === 'missing')) throw new Error('启动条件未满足');
        const runId = rid();
        this.prepareRun(runId, 'tid', config, () => this.startTidRun(runId, config));
        this.tid = config;
        return r({ runId });
      }
      case 'tid.table.generate': return r(this.generateTidTable(p as Commands['tid.table.generate']['req']));
      case 'tid.table.cancelGeneration': return r(undefined);
      case 'tid.table.cancelTransfer': return r({ cancelled: false });
      case 'tid.rows': return r(this.pageTidTable(p as Commands['tid.rows']['req']));
      case 'tid.table.copy':
      case 'tid.table.export': {
        const request = p as Commands['tid.table.copy']['req'];
        const rows = this.pageTidTable({ ...request, offset: 0, limit: Number.MAX_SAFE_INTEGER }).rows.filter((row) => request.adv === undefined || row.adv === request.adv);
        if (!rows.length && !request.tableId) return r({ rows: 0 });
        const text = ['帧数,TID,SID,TSV,Display TID,累计用时 (ms),预计到达时间', ...rows.map((row) => [row.adv, row.tid, row.sid, row.tsv, tid6(row.display), row.elapsedMs ?? '', row.arrivalAt ? new Date(row.arrivalAt).toLocaleString() : ''].join(','))].join('\n');
        if (cmd === 'tid.table.copy') await copyText(text); else downloadText('ID 表.csv', text);
        return r({ rows: rows.length });
      }
      case 'task.stop':
        if (this.preparing === p.runId) {
          this.preparing = undefined;
          const report: StopReport = { runId: p.runId, round: 0, phase: 'idle', code: 'user', title: '已取消准备',
            detail: '任务已取消。', inputsStopped: true, controllerNeutral: { status: 'notNeeded' },
            evidence: [], candidateIds: [], suggestions: [] };
          this.announceActivity();
          this.emit({ type: 'run.stopped', report });
        } else if (this.run?.runId === p.runId) this.stopRun('user');
        return r(undefined);

      case 'records.rounds':
        return r(structuredClone(this.rounds.filter((x) => !p.runId || x.runId === p.runId)));
      case 'records.snapshots': return r(this.recordSnapshots(p.runId, p.round));
      case 'records.reverseEvidence': {
        // SPEC-19：样例只有保护停机现场包含一次唯一反查，按完整快照号定位，清空后不可重现旧行。
        const evidenceId = `${p.snapshotId}:reverse`;
        const key = this.rounds.find((item) => `${item.runId}:${item.round}:sample` === p.snapshotId);
        if (!key || (p.evidenceId && p.evidenceId !== evidenceId)) return r([]);
        const rows = this.candidates.get(`${key.runId}:${key.round}`)?.filter((row) => row.source === 'reverse');
        return r(rows?.length ? [{ snapshotId: p.snapshotId, evidenceId, matchKind: 'unique', rows }] : []);
      }
      case 'records.candidates': {
        if (!this.rounds.some((round) => round.runId === p.runId && round.round === p.round)) return r({ total: 0, rows: [] });
        const snapshot = this.recordSnapshots(p.runId, p.round)[0];
        if (p.snapshotId && snapshot?.snapshotId !== p.snapshotId) return r({ total: 0, rows: [] });
        const all = (this.candidates.get(`${p.runId}:${p.round}`) ?? []).map((row) => ({ ...row,
          snapshotId: snapshot?.snapshotId, rowId: row.rowId ?? row.id }));
        const rowId = p.rowId ?? p.candidateId;
        if (rowId) {
          const foundIndex = all.findIndex((candidate) => candidate.rowId === rowId || candidate.id === rowId);
          return r(foundIndex < 0 ? { total: all.length, rows: [] } : { total: all.length, rows: [all[foundIndex]], foundIndex });
        }
        const query = String(p.q ?? '').trim().toLowerCase();
        const rows = all.filter((row) => !query || [row.adv, row.pid, row.nature].some((value) => String(value).toLowerCase().includes(query)));
        return r({ total: rows.length, rows: rows.slice(p.offset, p.offset + p.limit) });
      }
      case 'records.clear': {
        // SPEC-LOOP/24：错误范围不能扩大成整次运行或整会话清理。仅精确命中时广播单轮事件。
        if (Object.keys(p).some((key) => key !== 'runId' && key !== 'round')
          || ('runId' in p && typeof p.runId !== 'string')
          || ('round' in p && (typeof p.runId !== 'string' || !Number.isInteger(p.round) || p.round < 0 || p.round > 0xffffffff))) {
          throw new Error('轮次记录清理范围无效');
        }
        const before = this.rounds.length;
        const active = this.run;
        // SPEC-LOOP：按真实账本的删除范围同步摘要、时间轴、候选和行表。活跃轮仍要用于反查与停机保护。
        const runId = p.runId ?? active?.runId ?? this.lastStopReport?.runId;
        const keep = (item: Pick<RoundSummary, 'runId' | 'round'>) =>
          (p.runId !== undefined && p.runId !== item.runId) || (p.round !== undefined && p.round !== item.round)
          || (active?.runId === item.runId && active.round === item.round);
        let throughRound: number | undefined;
        for (const summary of this.rounds) {
          if (keep(summary)) continue;
          const key = `${summary.runId}:${summary.round}`;
          this.candidates.delete(key);
          this.tidTables.delete(key);
          if (summary.runId === runId) throughRound = Math.max(throughRound ?? 0, summary.round);
        }
        this.rounds = this.rounds.filter(keep);
        this.timeline = this.timeline.filter(keep);
        const cleared = before - this.rounds.length;
        if (cleared) this.emit(p.round === undefined
          ? { type: 'records.cleared', runId, throughRound }
          : { type: 'records.cleared', runId: p.runId, round: p.round });
        return r({ cleared });
      }
      case 'records.copy':
      case 'records.export': {
        const lines: string[] = [];
        for (const round of this.rounds) {
          if ((p.runId && round.runId !== p.runId) || (p.round !== undefined && p.round !== round.round)) continue;
          if (p.snapshotId && p.snapshotId !== this.recordSnapshots(round.runId, round.round)[0]?.snapshotId) continue;
          const rowId = p.rowId ?? p.candidateId;
          const candidates = (this.candidates.get(`${round.runId}:${round.round}`) ?? []).filter((row) => !rowId || row.rowId === rowId || row.id === rowId);
          for (const row of candidates) lines.push([round.runId, round.round, row.adv, row.nature, row.pid, row.tags?.join(' ')].join(','));
          if (!candidates.length && !rowId) lines.push(`${round.runId},${round.round},,,,`);
        }
        // SPEC-19：已过期的所选行不能用空摘要覆盖剪贴板或触发下载。
        if (!lines.length) return r({ rows: 0 });
        const text = ['会话,轮次,Adv,性格,PID,标记', ...lines].join('\n');
        if (cmd === 'records.copy') await copyText(text); else downloadText('候选记录.csv', text);
        return r({ rows: lines.length });
      }
      case 'records.stopReport':
        return r(this.rounds.some((round) => round.runId === p.runId && round.round === p.round)
          && this.lastStopReport?.runId === p.runId && this.lastStopReport?.round === p.round ? this.lastStopReport : null);
      case 'records.timeline':
        return r(this.rounds.some((round) => round.runId === p.runId && round.round === p.round)
          ? this.timeline.filter((t) => t.runId === p.runId && t.round === p.round) : []);
      case 'logs.settings': return r({ ...this.logSettings });
      case 'logs.saveSettings':
        this.logSettings.autoSave = p.autoSave;
        this.emit({ type: 'logs.settings', settings: { ...this.logSettings } });
        return r({ ...this.logSettings });
      case 'logs.openFolder': return r({ path: this.logSettings.logDirectory });
      case 'logs.query':
      case 'logs.export': {
        const levels: Level[] = ['debug', 'info', 'warn', 'error'];
        const query = String(p.q ?? '').toLowerCase();
        const rows = this.logs.filter((row) =>
          (!p.runId || row.runId === p.runId) && (p.round === undefined || row.round === p.round) && row.id > (p.afterId ?? 0) &&
          (!p.sources?.length || p.sources.includes(row.source)) && (!p.level || row.level === p.level) &&
          (!p.minLevel || levels.indexOf(row.level) >= levels.indexOf(p.minLevel)) && (!query || row.text.toLowerCase().includes(query)),
        ).slice(-(p.limit ?? 10_000));
        if (cmd === 'logs.query') return r(rows);
        const path = '样例日志.txt';
        downloadText(path, rows.map((row) => `${new Date(row.ts).toISOString()} [${row.level}] [${row.source}] ${row.text}`).join('\n'), 'text/plain;charset=utf-8');
        return r({ path, rows: rows.length });
      }
      case 'static.presets': return r(structuredClone(this.presets));
      case 'static.savePreset': {
        // SPEC-21/9C：桌面按去除首尾空白的名称原位替换，不得在样例中追加同名方案。
        const name = typeof p.name === 'string' ? p.name.trim() : '';
        if (!name || [...name].length > 80) throw new Error('预设名称无效');
        const issue = staticFilterIssue(p.filter, p.groups);
        if (issue) throw new Error(issue);
        const entry = structuredClone({ ...p, name } as Commands['static.savePreset']['req']);
        const index = this.presets.findIndex((preset) => preset.name === name);
        if (index < 0) this.presets.push(entry);
        else this.presets[index] = entry;
        return r(structuredClone(this.presets));
      }
      case 'static.deletePreset':
        this.presets = this.presets.filter((preset) => preset.name !== p.name);
        return r(structuredClone(this.presets));
      case 'static.copy': {
        const job = this.staticJobs.get(p.jobId);
        if (!job) throw new Error('找不到查询结果');
        const rows = job.rows.filter((row) => p.adv === undefined || p.adv === row.adv);
        await copyText(rows.map((row) => [row.adv, row.shiny, row.nature, ...row.ivs, ...(row.stats ?? [])].join('\t')).join('\n'));
        return r({ rows: rows.length });
      }
      case 'static.generate':
        return r({ jobId: this.staticGenerate(p.query) });
      case 'static.cancel': {
        const j = this.staticJobs.get(p.jobId);
        if (j) j.cancelled = true;
        return r(undefined);
      }
      case 'static.page':
        return r(this.staticPage(p.jobId, p.offset, p.limit, p.sort, p.findPrefix));
      case 'static.export':
        return r(this.staticExport(p.jobId, p.format));

      case 'capture.start':
        this.manualCapture(p.mode, !!p.test);
        return r(undefined);
      case 'capture.correct':
        this.manualCapture('correction', !!p.test, [p.seed0, p.seed1]);
        return r(undefined);
      case 'capture.state': return r({ accepted: this.accepted, lastSuccessfulSeed: this.lastSuccessfulSeed, live: this.manualLive });
      case 'capture.liveStart': this.toggleManualLive(true); return r(undefined);
      case 'capture.liveStop': this.toggleManualLive(false); return r(undefined);
      case 'capture.stop':
        // SPEC-15/18：只停止发起页面所属的捕获。兼容旧调用不传来源。
        if (this.manualRunning && (p.test === undefined || p.test === this.manualRunning.test)) {
          const { id, mode, test } = this.manualRunning;
          clearInterval(id);
          this.manualRunning = null;
          this.emit({ type: 'capture.result', mode, test, ok: false, message: '已停止捕捉，保留上次已接受的 Seed' });
        }
        return r(undefined);

      case 'ocr.regions':
        return r(structuredClone(this.ocrRegions));
      case 'ocr.setRegion': {
        this.checkFrame(p);
        const reg = this.ocrRegions.find((x) => x.id === p.id);
        if (reg) {
          reg.rect = p.rect;
          reg.isDefault = false;
        }
        this.log('ocr', `已更新 OCR 区域「${reg?.label}」：${p.rect.x},${p.rect.y} ${p.rect.w}×${p.rect.h}`);
        return r(undefined);
      }
      case 'ocr.resetRegion': {
        const original = this.defaultOcrRegions.find((region) => region.id === p.id);
        if (original) this.ocrRegions = this.ocrRegions.map((region) => region.id === p.id ? structuredClone(original) : region);
        return r(undefined);
      }
      case 'ocr.cancel': return r(undefined);
      case 'ocr.calibrateShiny': {
        this.checkFrame(p);
        // SPEC-26: 两份固定回执只用于确认弹窗的秒和毫秒显示，校准计算归 Rust。
        return r(p.starter ? { intervalMs: 5400, suggestedThresholdSec: 6.48, mode: 'starter' }
          : { intervalMs: 1200, suggestedThresholdSec: 1.44, mode: 'normal' });
      }
      case 'ocr.test':
      case 'ocr.testAll': {
        this.checkFrame(p);
        // SPEC-27: 只读已保存的区域，能力值页需要手柄翻页。
        const saved = this.ocrRegions.filter(({ group, isDefault, rect }) => group === 'pokemon' && !isDefault && rect.w > 0 && rect.h > 0);
        if (cmd === 'ocr.testAll') {
          if (!saved.length) throw new Error('请先框选并保存至少 1 个 OCR 区域。');
          if (saved.some(({ id }) => id !== 'nature' && id !== 'characteristic') && this.devices.easycon.status !== 'connected') {
            throw new Error('请先连接伊机控，以便翻到能力值页。');
          }
        }
        const sample: Record<string, string> = {
          nature: '固执', characteristic: '喜欢胡闹', hp: '173', atk: '161', def: '130', spa: '129', spd: '135', spe: '146',
          shinyDialog: '野生的阿尔宙斯出现了！', starterBattle: '战斗',
        };
        const result = (id: string) => ({ text: sample[id] ?? '', ok: id in sample });
        return r(cmd === 'ocr.testAll' ? { results: Object.fromEntries(saved.map(({ id }) => [id, result(id)])) } : result(p.id));
      }
      case 'labels.list':
        await this.matcher.ready;
        return r(structuredClone([...this.labels].sort((a, b) => a.name.localeCompare(b.name, 'zh-CN'))));
      case 'labels.captureTemplate': {
        await this.matcher.ready;
        this.checkFrame(p);
        const t = this.matcher.makeTemplate(p.rect);
        if (!t) throw new Error('当前没有可用画面');
        const draftId = 'L' + this.draftSeq++;
        this.drafts.set(draftId, t);
        return r({ draftId, frameId: p.frameId, sourceId: p.sourceId, rect: t.rect, url: t.url } satisfies TemplateDraft);
      }
      case 'labels.test': {
        await this.matcher.ready;
        this.checkFrame(p);
        const label = p.label as ImageLabel;
        const started = performance.now();
        if (label.method === 107) {
          // 样例没有 OCR：固定返回一段文字，按字符重合率粗略估分（真实后端为编辑距离相似度 × 置信度）
          const text = '野生的阿尔宙斯出现了！';
          const want = (label.text ?? '').trim();
          const hit = [...want].filter((c) => text.includes(c)).length;
          const score = want ? Math.trunc((hit / Math.max(want.length, text.length)) * 0.96 * 100) : 0;
          return r({ text, score, elapsedMs: Math.round(performance.now() - started), reason: want ? undefined : '尚未填写期望文字' });
        }
        if ([6, 7, 8, 9, 13, 14].includes(label.method)) return r({ score: 0, reason: '该方法在兼容模式下始终返回 0' });
        const tpl = p.templateDraftId ? this.drafts.get(p.templateDraftId) : this.labelTemplates.get(label.name);
        const m = this.matcher.match(label.range, tpl);
        return r({ score: m.score === undefined ? undefined : Math.round(m.score * 1000) / 10, at: m.at,
          reason: tpl ? m.reason?.replace('眼睛', '') : '尚未截取模板', elapsedMs: Math.round(performance.now() - started) });
      }
      case 'labels.save': {
        const label = structuredClone(p.label as ImageLabel);
        const previous = (p.previousName as string | undefined) ?? label.name;
        const exists = (name: string) => this.labels.some((item) => item.name === name);
        if (p.mode === 'create' && exists(label.name)) throw new Error(`标签「${label.name}」已存在。`);
        if (p.mode === 'update' && !exists(previous)) throw new Error(`找不到标签「${previous}」。`);
        if (p.mode === 'update' && previous !== label.name && exists(label.name)) throw new Error(`标签「${label.name}」已存在。`);
        const draft = p.templateDraftId ? this.drafts.get(p.templateDraftId) : undefined;
        if (p.templateDraftId && !draft) throw new Error('模板草稿已失效，请重新截取。');
        const oldTemplate = this.labelTemplates.get(previous);
        const problems = labelProblems(label, { hasTemplate: !!(draft ?? oldTemplate) });
        if (problems.length) throw new Error(problems[0]);
        const old = this.labels.find((item) => item.name === previous);
        delete label.templateUrl;
        delete label.templateSize;
        label.usedBy = old?.usedBy ?? [];
        this.labels = [...this.labels.filter((item) => item.name !== previous), label];
        this.labelTemplates.delete(previous);
        if (label.method !== 107 && (draft ?? oldTemplate)) this.attachLabelTemplate(label, (draft ?? oldTemplate)!);
        if (p.templateDraftId) this.drafts.delete(p.templateDraftId);
        this.log('script', `已${p.mode === 'create' ? '新建' : '保存'}搜图标签 ${label.name}.IL`);
        return r(structuredClone(label));
      }
      case 'labels.delete': {
        if (!this.labels.some((item) => item.name === p.name)) throw new Error(`找不到标签「${p.name}」。`);
        this.labels = this.labels.filter((item) => item.name !== p.name);
        this.labelTemplates.delete(p.name);
        this.log('script', `已删除搜图标签 ${p.name}.IL`);
        return r(undefined);
      }

      case 'iv.species': return r(await this.sampleIvSpecies());
      case 'iv.calc':
        // 个体值范围、下一观察等级由桌面端计算，样例只覆盖不同宽度的表格单元格。
        return r([{ nature: p.nature ?? '固执', ranges: [[30, 31], [31, 31], [28, 29], [0, 1], [25, 27], [31, 31]],
          nextLevels: [51, null, 53, 54, 55, null] }] satisfies Commands['iv.calc']['res']);
      case 'app.activity': {
        const id = this.preparing ?? this.run?.runId;
        return r({ busy: Boolean(id), mode: 'normal', blockers: id ? [{ id, label: this.preparing ? '正在准备任务' : '正在运行任务',
          kind: this.preparing ? 'prepare' : 'run', stage: this.preparing ? 'preparing' : 'running', cancellable: true }] : [] });
      }
      case 'app.rendererReady': return r(undefined);
      case 'transfer.cancel':
      case 'records.cancelTransfer':
      case 'logs.cancelTransfer': return r({ cancelled: false });
      case 'app.getUpdateStatus': return r({ ...this.updateStatus });
      case 'app.getUpdateSettings': return r({ ...this.updateSettings });
      case 'app.saveUpdateSettings': this.updateSettings.autoCheck = p.autoCheck; return r({ ...this.updateSettings });
      case 'app.stageUpdate': {
        const mode = p.mode === 'full' ? 'full' : 'incremental';
        for (const phase of ['downloading', 'verifying', 'staged'] as const) {
          this.changeUpdate({ phase, mode, latest: '4.0.1', progress: phase === 'downloading' ? 0.45 : undefined });
        }
        return r({ mode, latest: '4.0.1' });
      }
      case 'app.installUpdate':
        if (!window.confirm('确认模拟重启安装？')) return r({ ok: false, cancelled: true });
        this.changeUpdate({ ...this.updateStatus, phase: 'installing' });
        this.changeUpdate({ ...this.updateStatus, phase: 'updated', message: '开发样例已完成。' });
        return r({ ok: true });
      case 'app.openRelease': return r({ ok: true });
      case 'app.checkUpdate':
        return r({ latest: '4.0.1', current: '4.0.0-ui-preview', hasUpdate: true, canInstall: true, notes: '· 修复 TID 等待阶段倒计时偶发跳变\n· 轮次记录支持按停机原因筛选' });
      case 'notify.getSettings': return r({ ...this.systemNotify });
      case 'notify.saveSettings':
        this.systemNotify = { enabled: p.enabled };
        return r({ ...this.systemNotify });
      case 'notify.getQqSettings': return r({ ...this.qqNotify });
      case 'notify.saveQqSettings': {
        const { secret, ...settings } = p as Commands['notify.saveQqSettings']['req'];
        const hasSecret = !!secret || (settings.appId === this.qqNotify.appId && this.qqNotify.hasSecret);
        const sameApp = settings.appId === this.qqNotify.appId;
        this.qqNotify = { ...this.qqNotify, ...settings, hasSecret,
          ...(!sameApp ? { userBound: false, groupBound: false, userEnabled: false, groupEnabled: false } : {}) };
        return r({ ...this.qqNotify });
      }
      case 'notify.verifyQq': return r({ ok: false, error: 'QQ 凭据验证需要桌面客户端' });
      case 'notify.startQqBinding':
        // SPEC-16: 浏览器样例没有官方网关会话，不能签发验证码或假装绑定成功。
        this.qqBinding = { ok: false, kind: p.kind, status: 'failed', remainingSeconds: 0, generation: 0, error: 'QQ 绑定需要桌面客户端' };
        return r({ ...this.qqBinding });
      case 'notify.getQqBinding': return r({ ...this.qqBinding });
      case 'notify.cancelQqBinding':
        this.qqBinding = { ok: true, status: 'cancelled', remainingSeconds: 0, generation: 0 };
        return r({ ...this.qqBinding });
      case 'notify.testQq': return r({ ok: false, error: 'QQ 测试通知需要桌面客户端' });
      case 'notify.test':
        return r({ ok: true });
    }
    throw new Error('样例后端未实现：' + String(cmd));
  }

  // ───────────── 启动检查 ─────────────
  private normHunt(c: HuntConfig): HuntConfig {
    const x = normalizeHuntConfig(structuredClone(c));
    x.target = migrateTarget(x);
    delete (x as any).targets;
    x.starterShinyThresholdSec = huntShinyThreshold(x, true);
    x.shinyThresholdSec = huntShinyThreshold(x, false);
    return x;
  }
  private mergeHuntConfig(input: HuntConfig, updates?: HuntConfig['starterDelaysBySpecies'], delayUpdates?: HuntDelayUpdate[]): HuntConfig {
    // SPEC-09/10/9C：先按接口核对选项。旧版可省略同步模式，未知的失败策略不能被回退为重开。
    checkRunOptions(input, true);
    if ((input.syncMode !== undefined && !['off', 'sync', 'noSync'].includes(input.syncMode))
      || !['nextRound', 'reseed'].includes(input.correction?.onFail)
      || typeof input.delay?.strategy !== 'string'
      || (input.delay.multiCandidatePolicy != null && typeof input.delay.multiCandidatePolicy !== 'string')) {
      throw new Error('同步模式、校正或 Delay 策略无效，原配置未修改。');
    }
    // SPEC-9C：保存、预检和启动在移除全范围体型之前核对原始输入，避免越界或空组被改成不限。
    const issue = Array.isArray(input.target?.groups) && input.target.groups.length ? filterIssue(input.target.groups, 'hunt') : '定点至少需要一组目标条件';
    if (issue) throw new Error(`${issue}，原配置未修改。`);
    const config = this.normHunt(input);
    // SPEC-08/09：校准会传空更新列表。只要提供现代列表，同传的旧托管表不能覆盖已保存策略。
    return applyHuntDelayUpdates({ ...config, delay: this.hunt.delay, delaySpecies: this.hunt.delaySpecies,
      delaysBySpecies: this.hunt.delaysBySpecies,
      starterDelaysBySpecies: { ...this.hunt.starterDelaysBySpecies, ...(delayUpdates === undefined ? updates : {}) },
    }, (delayUpdates ?? []).map((update) => ({ ...update, delay: displayDelay(update.delay) })));
  }

  // SPEC-05：读取预览中真正存在的文件。编辑器的通用演示文本不能让已移走的文件通过预检。
  private scriptSource(path?: string | null) {
    if (!path) return undefined;
    return this.savedScripts.get(path) ?? (SCRIPT_FILES.some((f) => f.path === path) ? scriptText(path) : undefined);
  }

  // SPEC-02/31：脚本内等待单位为帧。样例仅复现固定值和槽位条件，不在浏览器编译 ECS。
  private flashFrames(config: HuntConfig) {
    return fixedFlashFrames(sampleAssignments(this.scriptSource(config.scripts.shiny))) ?? 0;
  }

  private checkScript(item: PreflightItem, path?: string | null, config?: HuntConfig): PreflightItem {
    if (!path) return item;
    const text = this.scriptSource(path);
    const fail = (detail: string): PreflightItem => ({ ...item, status: item.required ? 'missing' : 'warn', detail, why: detail });
    if (text === undefined) return fail(`脚本文件不存在：${path}`);
    if (!text.trim()) return fail('脚本为空');
    if (item.id !== 'advance' && item.id !== 'shiny') return item;
    const writes = sampleAssignments(text);
    const uniqueInteger = (name: string) => {
      const matches = writes.filter((w) => w.name === name);
      return matches.length === 1 && matches[0].topLevel && matches[0].value !== null;
    };
    const sync = config?.syncMode === 'sync' || config?.syncMode === 'noSync';
    if (item.id === 'advance') {
      if (!uniqueInteger('_目标帧数')) return fail('请在入口主流程最外层只写一次固定十进制整数，例如 _目标帧数 = 100');
      if (config?.scripts.transition && config.transitionReserve > 0
        && writes.some((w) => w.name === '$地下过帧' && w.value === null)) return fail('$地下过帧 每处都须直接赋固定十进制整数');
      const body = config?.target.groups.some((group) => activeFields(group).some((field) => field === 'height' || field === 'weight'));
      const switches = writes.filter((w) => w.name === '$精灵切换开关');
      if (sync && body && (!switches.some((w) => w.topLevel) || switches.some((w) => w.value === null))) {
        return fail('请在入口主流程最外层写 $精灵切换开关 = 0，每处写回都须直接赋固定十进制整数');
      }
    } else {
      if (fixedFlashFrames(writes) === null) return fail('_闪帧 每处都须直接赋 0 至 1000000 的固定十进制整数');
      if (sync && [481, 488].includes(config.target.species) && !uniqueInteger('_瞬移精灵槽位')) {
        return fail('请在入口主流程最外层只写一次固定十进制整数，例如 _瞬移精灵槽位 = 1');
      }
    }
    return item;
  }

  huntPreflight(c: HuntConfig): PreflightItem[] {
    const items: PreflightItem[] = [];
    const t = c.target;
    const starter = c.starterAuto && !!t && isStarter(t.species);
    const delay = displayDelay(huntDelay(c, starter));
    const startWhy: Record<StartPoint, string> = {
      script: '从测种脚本开始',
      capture: '直接捕获 Seed',
      correction: '用已有 Seed 从校正开始',
    };
    const hasT = !!t?.species && t.groups.length > 0;
    const profile = c.profile ?? DEFAULT_HUNT_PROFILE;
    const exclusive = t && VERSION_EXCLUSIVE_SPECIES[t.species];
    // SPEC-32: 拒绝档案选中另一个版本的独占目标，兼容档案照常通过。
    const conflict = !!exclusive && profile.version !== 'BDSP' && profile.version !== exclusive;
    const issue = hasT ? filterIssue(t.groups, 'hunt') : undefined;
    const targetReady = hasT && !conflict && !issue;
    items.push({ id: 'target', group: 'target', label: '目标精灵', status: targetReady ? 'ok' : 'missing', required: true,
      detail: issue ?? (conflict ? `${spName(t.species)}属于${HUNT_VERSION_LABELS[exclusive]}独占定点。`
        : hasT ? targetSummary(t) : t?.species ? `${spName(t.species)} · 至少需要 1 组条件` : '选择 1 种宝可梦'),
      why: targetReady ? `${targetDetail(t)}。同组条件全部满足，任一组满足即可` : undefined, fix: { kind: 'addTarget' } });
    if (!validHuntProfile(profile)) items.push({ id: 'profile', group: 'target', label: '玩家档案', status: 'missing', required: true, detail: HUNT_PROFILE_ERROR });
    const v = this.devices.video.status === 'connected';
    items.push({ id: 'video', group: 'device', label: '视频源', status: v ? 'ok' : 'missing', required: c.start !== 'correction' || true,
      detail: v ? `${this.devices.video.device}` : '未连接', why: '捕获 Seed、校正与 OCR 判闪需要画面', fix: { kind: 'connectVideo' } });
    const e = this.devices.easycon.status === 'connected';
    items.push({ id: 'easycon', group: 'device', label: '伊机控', status: e ? 'ok' : 'missing', required: true,
      detail: e ? this.devices.easycon.port : '未连接', why: '运行脚本需要单片机', fix: { kind: 'connectEasyCon' } });
    const cfgId = starter ? 'config_starter.json' : c.seedConfigId;
    const cfg = this.seedConfigs.find((x) => x.id === cfgId);
    items.push({ id: 'seedConfig', group: 'seed', label: 'Seed 配置', status: cfg?.hasTemplate ? 'ok' : 'missing', required: true,
      detail: cfg ? `${cfg.id}${starter ? '（御三家固定）' : ''}` : '未选择', fix: { kind: 'editSeedConfig', configId: cfgId } });
    if (c.start === 'correction') {
      items.push({ id: 'existingSeed', group: 'seed', label: '已有 Seed', status: c.existingSeed?.seed0 ? 'ok' : 'missing', required: true,
        detail: c.existingSeed?.seed0 ? `Adv ${fmtInt(c.existingSeed.adv)}` : '需要输入 Seed0 / Seed1 和当前 Adv', why: startWhy.correction + '需要', fix: { kind: 'enterSeed' } });
    }
    if (starter) {
      items.push({ id: 'starterScripts', group: 'script', label: '御三家脚本', status: 'ok', required: true, detail: '已自动绑定内置测种与反查脚本（bdsp-starter-reverse 0.0.5）' });
    } else {
      const s = c.scripts;
      // SPEC-02/03: 有脚本且预留为正才启用过场，启动前只检查玩家选中的过场配置。
      const enabled = !!s.transition && c.transitionReserve > 0;
      if (enabled) {
        items.push({ id: 'transition', group: 'script', label: '过场脚本', required: true, status: 'ok',
          detail: s.transition!, fix: { kind: 'pickScript', slot: 'transition' } });
        const transition = this.seedConfigs.find((config) => config.kind === 'transition' && config.id === c.transitionConfigId);
        items.push({ id: 'transitionConfig', group: 'seed', label: '过场校正配置', required: true,
          status: transition?.hasTemplate ? 'ok' : 'missing',
          detail: transition?.id ?? (c.transitionConfigId ? `${c.transitionConfigId}（未找到）` : '请选择过场配置'),
          fix: transition ? { kind: 'editSeedConfig', configId: transition.id } : undefined });
      }
      items.push(seedScriptCheck(c, 'seed'));
      // SPEC-02/05：最大等待覆盖上限时，还要检查最晚触发点是否已在过场预留内。
      const advance = s.advance?.trim();
      const needsTransition = enabled && c.range - delay.nextEstimate - this.flashFrames(c) > c.transitionReserve;
      const required = !!advance || c.maxWait < c.range || needsTransition;
      items.push({ id: 'advance', group: 'script', label: '过帧脚本', status: advance ? 'ok' : required ? 'missing' : 'warn', required,
        detail: advance || '未选择', why: advance ? '把 RNG 推进到目标附近' : needsTransition ? '最晚触发帧超过过场预留，请选择过帧脚本' : required
          ? `请选择过帧脚本，或将最大等待调至不低于搜索上限（${fmtInt(c.range)} 帧）` : '最大等待已覆盖搜索上限，可原地等待',
        fix: { kind: 'pickScript', slot: 'advance' } });
      items.push({ id: 'shiny', group: 'script', label: '撞闪脚本', status: s.shiny ? 'ok' : 'missing', required: true,
        detail: s.shiny ?? '未选择', why: '在触发帧与目标遭遇', fix: { kind: 'pickScript', slot: 'shiny' } });
      items.push({ id: 'reverse', group: 'script', label: '捕捉反查脚本', status: s.reverse ? 'ok' : 'warn', required: !!s.reverse,
        detail: s.reverse ?? '未选择：不出闪时不会反查，也不会产生 delay 样本', fix: { kind: 'pickScript', slot: 'reverse' } });
      // SPEC-19: 只有选择了逃跑脚本才会执行续搜，缺少脚本不妨碍反查。
      if (c.escapeContinue)
        items.push({ id: 'escape', group: 'script', label: '逃跑脚本', status: s.escape ? 'ok' : 'warn', required: !!s.escape,
          detail: s.escape ?? '未选择，不执行逃跑续搜', fix: { kind: 'pickScript', slot: 'escape' } });
    }
    const invalidDelay = starter && delay.nextEstimate >= STARTER_DELAY_LIMIT;
    items.push({ id: 'delay', group: 'target', label: 'Delay 策略', status: invalidDelay ? 'missing' : 'ok', required: true, delay,
      detail: invalidDelay ? '御三家固定 200 帧窗口要求 Delay 小于 78 帧。' : '预计 Delay ' + delay.nextEstimate });
    // SPEC-09: 两种起始队首共用过帧和撞闪脚本，预检只补齐同步性格。
    if (!starter && c.syncMode && c.syncMode !== 'off' && !NATURES.some((nature) => nature === c.syncNature)) {
      items.push({ id: 'sync', group: 'target', label: '同步性格', status: 'missing', required: true, detail: '请选择同步精灵的性格。' });
    }
    const usesOcr = huntShinyThreshold(c, starter) > 0;
    if (!starter && c.escapeContinue && !usesOcr) items.push({ id: 'parameters', group: 'target', label: '运行参数', status: 'missing', required: true, detail: '启用逃跑续搜后必须将判闪阈值设为大于 0。' });
    // SPEC-12: 自定义脚本刷御三家也要显示战斗按钮区域。
    if (usesOcr) items.push({ id: 'shinyDialog', group: 'ocr', label: 'OCR 判闪对话', status: 'ok', required: true, detail: isStarter(c.target.species) ? '判闪对话与御三家战斗按钮' : '判闪对话', fix: { kind: 'openOcr', region: 'shinyDialog' } });
    if (starter || c.scripts.reverse) items.push({ id: 'reverseOcr', group: 'ocr', label: '反查 OCR 区域', status: 'ok', required: true, detail: '性格、个性、六项能力值', fix: { kind: 'openOcr' } });
    return items.map((item) => item.fix?.kind === 'pickScript' && item.fix.slot in c.scripts
      ? this.checkScript(item, c.scripts[item.fix.slot as keyof HuntConfig['scripts']], issue ? undefined : c) : item);
  }
  tidPreflight(c: TidConfig): PreflightItem[] {
    const v = this.devices.video.status === 'connected';
    const e = this.devices.easycon.status === 'connected';
    // SPEC-22: 与自动 TID 实际搜索上限对齐，目标号码仍为六位。
    const validRange = Number.isInteger(c.range) && c.range >= 0 && c.range <= 1_000_000_000;
    return [
      { id: 'parameters', group: 'target', label: '搜索范围', status: validRange ? 'ok' : 'missing', required: true, detail: validRange ? `${fmtInt(c.range)} 帧` : '搜索范围必须为 0～1,000,000,000 帧' },
      { id: 'targets', group: 'target', label: '目标 Display TID', status: c.targets.length ? 'ok' : 'missing', required: true, detail: c.targets.length ? c.targets.map(tid6).join('、') : '至少加入 1 个号码', fix: { kind: 'addTarget' } },
      { id: 'video', group: 'device', label: '视频源', status: v ? 'ok' : 'missing', required: true, detail: v ? this.devices.video.device : '未连接', fix: { kind: 'connectVideo' } },
      { id: 'easycon', group: 'device', label: '伊机控', status: e ? 'ok' : 'missing', required: true, detail: e ? this.devices.easycon.port : '未连接', fix: { kind: 'connectEasyCon' } },
      { id: 'seedConfig', group: 'seed', label: 'TID Seed 配置', status: 'ok', required: true, detail: c.seedConfigId, fix: { kind: 'editSeedConfig', configId: c.seedConfigId } },
      this.checkScript(seedScriptCheck(c, 'tidSeed'), c.scripts.seed),
      this.checkScript({ id: 'tidNaming', group: 'script', label: '取名脚本', status: c.scripts.naming ? 'ok' : 'missing', required: true, detail: c.scripts.naming ?? '未选择', why: '在触发帧运行', fix: { kind: 'pickScript', slot: 'tidNaming' } }, c.scripts.naming),
    ];
  }
  private refreshPreflight() {
    this.emit({ type: 'preflight', task: 'hunt', items: this.huntPreflight(this.hunt) });
    this.emit({ type: 'preflight', task: 'tid', items: this.tidPreflight(this.tid) });
  }

  // ───────────── 静态场景回放 ─────────────
  private setPhase(phase: Phase, attempt?: number, of?: number, label?: string) {
    if (!this.run) return;
    this.run.phase = phase;
    this.emit({ type: 'phase', runId: this.run.runId, round: this.run.round, phase, label: label ?? PHASE_LABEL[phase], attempt, of });
  }
  private newRound(round: number, kind: TaskKind, species: number, delay: number, waitFrames: number, startedAt = Date.now()): RoundSummary {
    return { runId: this.run!.runId, round, startedAt, kind, outcome: 'running',
      frozen: { delay, strategy: 'fixed', species, scriptWaitFrames: waitFrames,
        ...(kind === 'tid' ? {} : { target: structuredClone(this.hunt.target), shinyThresholdSec: huntShinyThreshold(this.hunt, kind === 'starter') }) },
      candidateCount: 0, warnings: [], researchCount: 0 };
  }
  private updateRound(patch: Partial<RoundSummary>) {
    if (!this.run) return;
    // SPEC-09：只在本轮首次收到实际 Delay 时留存读数，不因后续进度或清除历史重新生成。
    if (patch.actualDelay !== undefined && this.run.summary.actualDelay === undefined) {
      const { frozen, kind, startedAt } = this.run.summary;
      this.delaySamples.push({ species: frozen.species, starter: kind === 'starter', round: startedAt, value: patch.actualDelay });
    }
    Object.assign(this.run.summary, patch);
    const index = this.rounds.findIndex((item) => item.runId === this.run!.runId && item.round === this.run!.round);
    if (index >= 0) this.rounds[index] = { ...this.run.summary };
    this.emit({ type: 'round.updated', summary: { ...this.run.summary } });
  }
  private beginRound(summary: RoundSummary) {
    this.run!.summary = summary;
    this.rounds.push({ ...summary });
    this.emit({ type: 'round.started', summary: { ...summary } });
  }
  /** 固定候选只用于浏览器场景回放，真实候选计算由 Rust 后端负责。 */
  private fixtureCandidates(species: number, count: number, base: number, round?: number): Candidate[] {
    const natures = ['胆小', '内敛'];
    return Array.from({ length: count }, (_, index) => ({
      // SPEC-LOOP：记录内的 ID 按轮次唯一，独立表继续使用原固定样例。
      id: round ? `${round}:${base + index * 97}` : `fixture-${species}-${index + 1}`, adv: base + index * 97, species,
      shiny: index % 2 ? 'square' : 'star', nature: natures[index % natures.length], characteristic: '喜欢胡闹',
      ivs: [31, 30, 29, 28, 27, 26 - index % 5], ability: 0, gender: 'genderless',
      ec: `EC${String(index + 1).padStart(6, '0')}`, pid: `AD${String(index + 1).padStart(6, '0')}`,
      height: 128, weight: 256, matchedGroups: [index % Math.max(1, this.hunt.target.groups.length)],
    }));
  }
  private startHuntRun(runId: string) {
    const starter = this.hunt.starterAuto && isStarter(this.hunt.target.species);
    const kind: TaskKind = starter ? 'starter' : 'hunt';
    const species = this.hunt.target.species;
    this.run = { runId, kind, round: 1, phase: 'idle', startPoint: this.hunt.start, summary: null as never };
    this.emit({ type: 'run.started', runId, kind, startPoint: this.hunt.start, loop: this.hunt.loop, startedAt: Date.now() });
    // 手动启动只进入捕获画面，保持到用户停止；不根据表单推演判闪、历史或后续轮次。
    this.beginRound(this.newRound(1, kind, species, huntDelay(this.hunt, starter).nextEstimate, starter ? 0 : this.flashFrames(this.hunt)));
    this.showCapture();
  }
  private showCapture() {
    this.setPhase('capture');
    this.emit({ type: 'capture.progress', runId: this.run!.runId, round: this.run!.round, mode: 'seed', done: 17, total: 40 });
  }
  private showProgress(values: Omit<Progress, 'at' | 'runId' | 'round'>) {
    if (!this.run) return;
    this.run.progress = { ...values, at: Date.now(), runId: this.run.runId, round: this.run.round };
    this.emit({ type: 'progress', progress: this.run.progress });
  }
  /** SPEC-02: 仅在定点等待场景手动回放下一条固定进度，Adv 单位为帧，剩余时间以毫秒计。 */
  replayWaitingProgress() {
    if (this.run?.kind === 'hunt' && this.run.phase === 'waitTrigger') {
      this.showProgress({ currentAdv: 2260, baseAdv: 0, targetAdv: 2485, triggerAdv: 2369, etaMs: 54000 });
    }
  }
  private finishRun(report: StopReport) {
    if (!this.run) return;
    this.clearRunTimers();
    this.emit({ type: 'progress.clear', runId: this.run.runId });
    this.run.phase = 'idle';
    this.emit({ type: 'run.stopped', report });
    this.run = null;
    this.announceActivity();
    this.pushOverlay();
  }
  private stopRun(by: 'user' | 'system') {
    if (!this.run || this.run.stopping) return;
    this.run.stopping = true;
    const run = this.run;
    this.emit({ type: 'run.stopping', runId: run.runId, by });
    this.emit({ type: 'run.releasing', runId: run.runId });
    this.clearRunTimers();
    this.after(100, () => {
      if (this.run !== run) return;
      this.updateRound({ outcome: 'stopped', endedAt: Date.now() });
      this.finishRun({ runId: run.runId, round: run.round, phase: run.phase, code: 'user', title: '已停止', detail: '静态样例任务已停止。', evidence: [], candidateIds: [], suggestions: [] });
    });
  }

  // ───────────── TID 静态表 ─────────────
  private tidSeed: [string, string] = ['7D3A19C24E81F05B', '0A55E6D1983BC247'];
  private tidTables = new Map<string, { runId: string; round: number; rows: TidRow[]; targets: Set<number>; matches: number[] }>();
  private fixedTidRows(range: number, targets: Set<number>, measuredAt?: number, startAdv = 0) {
    // 五种固定展示数据，保留手动表的起点和目标标记，不生成虚构的整段 RNG 结果。
    const fixture = [
      { adv: 0, tid: 1897, sid: 2501, tsv: 202, display: 458121, elapsedMs: 0 },
      { adv: 1, tid: 2302, sid: 1155, tsv: 425, display: 991005, elapsedMs: 16 },
      { adv: 2, tid: 1435, sid: 5122, tsv: 153, display: 686042, elapsedMs: 32 },
      { adv: 3, tid: 3917, sid: 4025, tsv: 305, display: 110693, elapsedMs: 48 },
      { adv: 4, tid: 1208, sid: 3245, tsv: 571, display: 123, elapsedMs: 64 },
    ];
    // 自动表按 Adv 作偏移查询，保留连续下标，展示上限覆盖三页。
    const count = Math.min(range + 1, 512);
    const rows: TidRow[] = Array.from({ length: count }, (_, index) => {
      const row = fixture[index === count - 1 ? 4 : index % 4];
      return { ...row, adv: index + startAdv, elapsedMs: index * 16,
        arrivalAt: measuredAt === undefined ? undefined : measuredAt + index * 16 };
    });
    return { rows, targets, matches: rows.filter((row) => targets.has(row.display)).map((row) => row.adv) };
  }
  private computeTid(runId: string, round: number) {
    const table = this.fixedTidRows(511, new Set([123]));
    this.tidTables.set(`${runId}:${round}`, { runId, round, ...table });
  }
  private generateTidTable(query: Commands['tid.table.generate']['req']) {
    const tableId = 'T' + rid();
    const table = this.fixedTidRows(query.range, new Set(query.targets ?? []), query.measuredAt, query.adv ?? 0);
    this.independentTables.clear();
    this.independentTables.set(tableId, table);
    return { tableId, total: table.rows.length, matches: table.matches, matchCount: table.matches.length, targetAdv: table.matches[0] };
  }
  private pageTidTable(query: Commands['tid.rows']['req']) {
    const saved = query.tableId ? this.independentTables.get(query.tableId) : this.tidTables.get(`${query.runId}:${query.round}`);
    if (!saved) {
      if (query.tableId) throw new Error('找不到 ID 表，请重新生成。');
      return { total: 0, rows: [] };
    }
    let rows = saved.rows;
    if (query.onlyTargets) rows = rows.filter((row) => saved.targets.has(row.display));
    if (query.sort) {
      const { key, dir } = query.sort;
      rows = [...rows].sort((a, b) => ((a[key] ?? -1) - (b[key] ?? -1)) * dir || a.adv - b.adv);
    }
    const q = query.findPrefix?.trim();
    const index = query.targetAdv !== undefined ? rows.findIndex((row) => row.adv === query.targetAdv)
      : q ? rows.findIndex((row) => [row.adv, row.tid, row.sid, row.tsv, tid6(row.display)].some((value) => String(value).startsWith(q))) : -1;
    return { total: rows.length, rows: rows.slice(query.offset, query.offset + query.limit), foundIndex: index < 0 ? undefined : index };
  }
  private startTidRun(runId: string, config: TidConfig) {
    // SPEC-22：准备期间另外保存参数不改变已受理任务的起点、轮次和 Delay。
    this.run = { runId, kind: 'tid', round: 1, phase: 'idle', startPoint: config.start, summary: null as never };
    this.emit({ type: 'run.started', runId, kind: 'tid', startPoint: config.start, loop: config.loop, startedAt: Date.now() });
    this.run.round = 1;
    this.beginRound({ ...this.newRound(1, 'tid', 0, config.delay, 0), seed0: this.tidSeed[0], seed1: this.tidSeed[1] });
    this.setPhase('waitTrigger');
    this.computeTid(runId, 1);
    const table = this.tidTables.get(`${runId}:1`)!;
    this.updateRound({ candidateCount: table.matches.length, lockedAdv: table.matches[0] ?? 0 });
    this.emit({ type: 'tid.rows', runId, round: 1, total: table.rows.length, matches: table.matches });
  }

  // ───────────── 场景回放 ─────────────
  applyScene(scene: SceneId) {
    this.clearRunTimers();
    this.preparing = undefined;
    this.run = null;
    this.timeline = [];
    this.rounds = [];
    this.delaySamples = [];
    this.candidates.clear();
    this.tidTables.clear();
    this.emit({ type: 'progress.clear', runId: '*' });
    const now = Date.now();
    if (scene === 'setup' || scene === 'fresh') {
      if (scene === 'fresh') {
        this.devices.video = { status: 'disconnected' };
        this.devices.easycon = { status: 'disconnected' };
        this.emit({ type: 'devices', devices: this.devices });
      }
      this.refreshPreflight();
      return;
    }
    if (scene === 'tid' || scene === 'tidDone') {
      const runId = 'R7T2Q';
      this.run = { runId, kind: 'tid', round: 2, phase: 'waitTrigger', startPoint: 'script', summary: null as never };
      this.emit({ type: 'run.started', runId, kind: 'tid', startPoint: 'script', loop: this.tid.loop, startedAt: now - 9 * 60_000 });
      this.run.round = 1;
      this.beginRound({ ...this.newRound(1, 'tid', 0, this.tid.delay, 0, now - 9 * 60_000), outcome: 'missed', endedAt: now - 5 * 60_000, seed0: '1B0F3C9A7E2D4410', seed1: '9C3E02B7A1D5F688', warnings: ['搜索范围内未命中目标'] });
      this.run.round = 2;
      this.computeTid(runId, 2);
      this.beginRound({ ...this.newRound(2, 'tid', 0, this.tid.delay, 0, now - 5 * 60_000), seed0: this.tidSeed[0], seed1: this.tidSeed[1] });
      this.emit({ type: 'phase', runId, round: 2, phase: 'waitTrigger', label: PHASE_LABEL.waitTrigger });
      const table = this.tidTables.get(`${runId}:2`)!;
      const target = table.matches[0] ?? 0;
      this.updateRound({ lockedAdv: target, candidateCount: table.matches.length });
      this.emit({ type: 'tid.rows', runId, round: 2, total: table.rows.length, matches: table.matches });
      if (scene === 'tid') this.showProgress({ baseAdv: 0, currentAdv: 115, targetAdv: 511, triggerAdv: 393, etaMs: 4633 });
      if (scene === 'tidDone') {
        const row = table.rows.find((entry) => entry.adv === target)!;
        const result: NamingResult = { runId, round: 2, status: 'done', targetTid: row.display, targetAdv: target, triggerAdv: target - this.tid.delay, actualAdv: target - this.tid.delay + 1, waitedMs: 6288 };
        this.emit({ type: 'naming.result', result });
        this.updateRound({ outcome: 'named', endedAt: now });
        this.finishRun({ runId, round: 2, phase: 'naming', code: 'completed', outcome: 'named', title: '取名脚本已执行完毕', detail: '静态样例已完成取名回放。', evidence: [], candidateIds: [], suggestions: [] });
      }
      return;
    }
    const starter = scene === 'starter' || scene === 'starterUnknown';
    this.hunt = starter
      ? { ...this.hunt, target: { species: 387, groups: [{ shiny: 'either' }] }, starterAuto: true }
      : { ...this.hunt, target: { species: 493, groups: [{ shiny: 'star', natures: ['胆小'] }, { shiny: 'square', natures: ['内敛'] }] }, starterAuto: false, shinyThresholdSec: 5, scripts: { ...this.hunt.scripts, shiny: '阿尔宙斯.txt' } };
    const species = this.hunt.target.species;
    const kind: TaskKind = starter ? 'starter' : 'hunt';
    const runId = starter ? 'R5S8K' : 'R3M9A';
    const t0 = now - 31 * 60_000;
    this.run = { runId, kind, round: 4, phase: 'idle', startPoint: 'script', summary: null as never };
    this.emit({ type: 'run.started', runId, kind, startPoint: 'script', loop: this.hunt.loop, startedAt: t0 });
    for (let round = 1; round <= 3; round++) {
      this.run.round = round;
      const outcome: RoundSummary['outcome'] = round === 2 && !starter ? 'noCandidate' : round === 1 && starter ? 'starterMissed' : 'notShiny';
      const summary = { ...this.newRound(round, kind, species, starter ? 66 : 78 + round - 1, starter ? 0 : 36, t0 + round * 9 * 60_000), outcome, endedAt: t0 + round * 9 * 60_000 + 8 * 60_000, warnings: outcome === 'starterMissed' ? ['错过选择时机'] : [] };
      this.beginRound(summary);
      const rows = outcome === 'noCandidate' ? [] : this.fixtureCandidates(species, 12 + round, 1200, round);
      this.candidates.set(`${runId}:${round}`, rows);
      this.updateRound({ candidateCount: rows.length, lockedAdv: rows[3]?.adv, actualDelay: outcome === 'notShiny' ? summary.frozen.delay + 1 : undefined });
    }
    this.run.round = 4;
    if (scene === 'capture') {
      this.beginRound(this.newRound(4, kind, species, 80, 36));
      this.showCapture();
      return;
    }
    const rows = this.fixtureCandidates(species, 12, 2000, 4);
    this.beginRound({ ...this.newRound(4, kind, species, starter ? 67 : 80, starter ? 0 : 36, now - 4 * 60_000), seed0: 'E4C1A9077B2D53F0', seed1: '19A0BC77D3E2F481' });
    this.candidates.set(`${runId}:4`, rows);
    this.updateRound({ candidateCount: rows.length, lockedAdv: rows[5].adv, researchCount: starter ? 0 : 1 });
    if (scene === 'guard') {
      // SPEC-12: 反查命中第 1 组的星闪和胆小，不能保留等待场景第 2 组的方闪徽标。
      rows[5] = { ...rows[5], shiny: 'star', nature: '胆小', matchedGroups: [0], source: 'normal', tags: ['locked'] };
    }
    this.emit({ type: 'target.locked', runId, round: 4, candidate: rows[5], researched: !starter });
    if (scene === 'waiting') {
      this.setPhase('waitTrigger');
      this.showProgress({ currentAdv: 2180, baseAdv: 0, targetAdv: 2485, triggerAdv: 2369, etaMs: 94000 });
      this.tl('info', '同轮重新搜索完成', { reason: '静态样例回放' });
    } else if (scene === 'ocr') {
      this.setPhase('ocr');
    } else if (scene === 'guard') {
      this.setPhase('reverse');
      // SPEC-19：反查追加到本轮快照，不能改写同 Adv 的锁定行。生产唯一证据只标 unique。
      const rowId = `reverse:0:${rows[5].adv}`;
      const ref = { snapshotId: `${runId}:4:sample`, rowId };
      const id = `4:${rowId}`;
      rows.push({ ...rows[5], ...ref, id, source: 'reverse', tags: ['unique'] });
      this.updateRound({ outcome: 'reverseGuard', endedAt: now, candidateCount: rows.length });
      this.log('hunt', '反查保护：唯一匹配个体为星闪', 'warn');
      this.finishRun({ runId, round: 4, phase: 'reverse', code: 'reverseGuard', title: '反查保护停机：唯一匹配个体是星闪', detail: '静态样例展示反查保护停机。', evidence: [], candidateIds: [id], candidateRefs: [ref], suggestions: [] });
    } else if (scene === 'starter') {
      this.setPhase('starterDialog', 2, 4, '御三家对话推进');
      this.showProgress({ currentAdv: 2230, baseAdv: 1, targetAdv: 2485, triggerAdv: 2418, etaMs: 35400 });
    } else if (scene === 'starterUnknown') {
      this.updateRound({ outcome: 'unknown', endedAt: now });
      this.finishRun({ runId, round: 4, phase: 'starterDialog', code: 'starterUnknown', title: '判定未知：未识别到战斗按钮', detail: '静态样例展示御三家异常停机。', evidence: [], candidateIds: [], suggestions: [] });
    }
  }

  // ───────────── 定点数据（离线） ─────────────
  private staticGenerate(q: Commands['static.generate']['req']['query']) {
    // SPEC-21：独立表查询与档案是具名对象，档案版本不能从嵌套对象推断。
    if (!isObject(q) || (q.profile !== undefined && (!isObject(q.profile) || isObject(q.profile.version)))) {
      throw new Error('定点查询或档案格式无效。');
    }
    const issue = staticFilterIssue(q.filter, q.groups);
    if (issue) throw new Error(issue);
    const jobId = 'J' + rid();
    const profile: AppliedStaticProfile = { version: q.profile?.version ?? 'BD', tid: q.profile?.tid ?? 12345, sid: q.profile?.sid ?? 54321, pid: q.pid?.toUpperCase() };
    // 浏览器样例只提供固定候选夹具，数量覆盖分页走查；实际百万帧计算由 Rust 入口负责。
    const rows = this.fixtureCandidates(q.species, Math.min(512, q.extraAdv + 1), q.initialAdv + q.offset)
      .map(({ id: _id, tags: _tags, matchedGroups: _groups, ...row }): StaticRow => ({ ...row,
        shiny: !q.filter.shiny || q.filter.shiny === 'either' || q.filter.shiny === 'any' ? row.shiny : q.filter.shiny,
      }));
    this.staticJobs.set(jobId, { rows, appliedProfile: profile, done: true });
    this.emit({ type: 'static.progress', jobId, scanned: rows.length, range: q.extraAdv + 1, matched: rows.length, done: true, appliedProfile: profile });
    return jobId;
  }
  private staticPage(jobId: string, offset: number, limit: number, sort?: { key: string; dir: 1 | -1 }, findPrefix?: string) {
    const job = this.staticJobs.get(jobId);
    if (!job) return { jobId, total: 0, scanned: 0, rows: [], offset };
    let rows = [...job.rows];
    if (sort) {
      const value = (row: StaticRow) => sort.key === 'ivsum' ? row.ivs.reduce((a, b) => a + b, 0) : sort.key.startsWith('iv') ? row.ivs[+sort.key.slice(2)] : (row as any)[sort.key];
      rows.sort((a, b) => (value(a) > value(b) ? 1 : value(a) < value(b) ? -1 : a.adv - b.adv) * sort.dir);
    }
    const foundIndex = findPrefix ? rows.findIndex((row) => String(row.adv).startsWith(findPrefix) || row.pid.startsWith(findPrefix.toUpperCase()) || row.ec.startsWith(findPrefix.toUpperCase())) : undefined;
    return { jobId, total: rows.length, scanned: rows.length, rows: rows.slice(offset, offset + limit), offset, foundIndex, appliedProfile: job.appliedProfile };
  }
  private staticExport(jobId: string, format: 'csv' | 'txt') {
    const job = this.staticJobs.get(jobId);
    if (!job) return { path: '', rows: 0 };
    const sep = format === 'csv' ? ',' : '\t';
    const lines = [['Adv', '异色', '性格', '个性', 'HP', '攻击', '防御', '特攻', '特防', '速度', '特性', '性别', 'EC', 'PID', '身高', '体重'].join(sep), ...job.rows.map((row) => [row.adv, row.shiny, row.nature, row.characteristic, ...row.ivs, row.ability, row.gender, row.ec, row.pid, row.height, row.weight].join(sep))];
    const path = `定点候选_${spName(job.rows[0]?.species ?? 0)}_${job.rows.length}条.${format}`;
    downloadText(path, lines.join('\r\n'));
    return { path, rows: job.rows.length };
  }

  // ───────────── 手动测种 ─────────────
  private manualCapture(mode: CaptureMode, test: boolean, seedPair?: [string, string]) {
    if (this.manualRunning) throw new Error('测种已在进行中');
    if (!test) this.toggleManualLive(false);
    const total = mode === 'tid' ? 64 : mode === 'correction' ? 20 : 40;
    this.emit({ type: 'capture.progress', done: 0, total, mode, test });
    const id = this.after(120, () => {
      this.manualRunning = null;
      const [seed0, seed1] = seedPair ?? ['52894F4C57C832DD', 'FB09215F46310E06'];
      const adv = mode === 'correction' ? 48213 : 0;
      const measuredAt = Date.now();
      this.recordRecentSeed([seed0, seed1], test ? 'probe' : 'manual');
      this.emit({ type: 'capture.progress', done: total, total, mode, test });
      this.emit({ type: 'capture.result', mode, test, ok: true, seed0, seed1, adv, measuredAt, message: mode === 'correction' ? `校正成功：当前 Adv ${fmtInt(adv)}` : '捕获成功' });
      if (!test) { this.accepted = { mode, seed0, seed1, adv, measuredAt }; this.toggleManualLive(true); }
    });
    this.manualRunning = { id, mode, test };
  }
  private recordRecentSeed([seed0, seed1]: [string, string], source: LastSuccessfulSeed['source']) {
    this.lastSuccessfulSeed = { seed0, seed1, source };
    this.lastSeed = [seed0, seed1];
    this.emit({ type: 'capture.lastSuccessfulSeed', lastSuccessfulSeed: this.lastSuccessfulSeed });
  }
  private toggleManualLive(active: boolean) {
    this.manualLive = active && !!this.accepted;
    if (this.accepted) this.emit({ type: 'capture.live', ...this.accepted, active: this.manualLive });
  }

  private changeUpdate(status: Commands['app.getUpdateStatus']['res']) {
    this.updateStatus = status;
    this.emit({ type: 'app.updateStatus', status });
  }

  // ───────────── 脚本 ─────────────
  private setScript(s: Partial<ScriptRunState>) {
    this.script = { ...this.script, ...s };
    this.emit({ type: 'script.state', state: { ...this.script } });
  }
  private runScript(path: string, text: string) {
    // 中文注释：脚本由桌面后端执行，浏览器样例只展示固定状态，不解释指令。
    this.scriptLines = text.split('\n');
    this.setKeyboard(false);
    this.devices.easycon.busyBy = 'editor';
    this.emit({ type: 'devices', devices: { ...this.devices } });
    this.log('script', `开始运行 ${path}`);
    this.setScript({ status: 'running', canPause: true, file: path, source: path, line: 1, action: '静态回放', waitLeftMs: undefined, loop: undefined, error: undefined });
  }
  private recordTimer = 0;
  private record(action: 'start' | 'pause' | 'resume' | 'stop') {
    if (this.disposed) return;
    // SPEC-LOCK/29：无效转换保持原样，自动任务准备、倒计时和收尾期间不得重新接管控制器。
    if (action === 'start' || action === 'resume') {
      if (this.script.recording !== (action === 'start' ? 'off' : 'paused')) return;
      if (this.preparing || this.run || this.devices.easycon.busyBy || this.devices.easycon.status !== 'connected') {
        throw new Error('请连接伊机控并结束自动脚本后再录制。');
      }
    } else if (this.script.recording === 'off') return;
    clearInterval(this.recordTimer);
    if (action === 'start' || action === 'resume') {
      this.setScript({ recording: 'on' });
      const keys = ['A', 'B', 'LS UP,200', 'X', 'A', 'DOWN', 'A'];
      let i = 0;
      this.recordTimer = window.setInterval(() => {
        this.emit({ type: 'script.recorded', lines: ['WAIT 500', keys[i++ % keys.length]] });
      }, 1600);
    } else if (action === 'pause') this.setScript({ recording: 'paused' });
    else this.setScript({ recording: 'off' });
  }

  // ───────────── 个体值 ─────────────
  private ivCatalog: Promise<ReadonlyArray<readonly [string, ...number[]]>> | undefined;
  private async sampleIvCatalog() {
    this.ivCatalog ??= fetch('./sample/iv-species-bdsp.json').then(async (response) => {
      if (!response.ok) return [];
      return (await response.json()).species ?? [];
    }).catch(() => []);
    return this.ivCatalog;
  }
  private async sampleIvSpecies() {
    const catalog = await this.sampleIvCatalog();
    return catalog.length ? catalog.map(([name], index) => ({ id: index + 1, name })) : [...speciesById].map(([id]) => ({ id, name: spName(id) }));
  }
}
