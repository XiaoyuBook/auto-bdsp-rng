/**
 * 样例后端：实现 Backend 接口，用本地样例数据与事件回放驱动前端。
 * 只用于开发与验收；所有数据带「样例数据」标记，不代表真实计算结果。
 */
import type {
  ActivitySnapshot, AppliedStaticProfile, SearchSnapshot, AcceptedCapture, LastSuccessfulSeed, CaptureMode, HuntDelayUpdate, Backend, BackendEvent, Candidate, Commands, Devices, HuntConfig, HuntDelay, LogEntry, LogSource, Level, OcrRegion,
  Phase, PreflightItem, Progress, RoundSummary, ScriptRunState, SeedConfig, StaticRow, StopReport, TidConfig,
  TidRow, TimelineItem, StartPoint, TaskKind, NamingResult, Rect, SeedPreview, TemplateDraft, ImageLabel,
} from '../contract/types';
import { BASE_STATS, NATURES, natureMods, isStarter, spName, calcStats, speciesById } from '../data/game';
import { SCRIPT_FILES, scriptText } from './scripts';
import { CompactResults, Xorshift128, makeRow, matchFilter, matchGroups, munchlaxIntervalMs, tidRowFrom } from './rng';
import { SampleMatcher, type Template } from './match';
import { copyText, downloadText, fmtInt, tid6 } from '../lib/format';
import { migrateTarget, targetDetail, targetSummary } from '../lib/target';
import { DEFAULT_HUNT_PROFILE, DEFAULT_STARTER_DELAY, huntDelay, huntShinyThreshold, HUNT_PROFILE_ERROR, HUNT_VERSION_LABELS, normalizeHuntConfig, STARTER_DELAY_LIMIT, validHuntProfile } from '../lib/hunt';
import { labelProblems } from '../lib/labels';
import { validSeedTimeDelay } from '../lib/seedConfig';

type Listener = (e: BackendEvent) => void;

// SPEC-32: 对齐 bdsp_rng 的定点物种表，双版本通用仍可查两边。
const VERSION_EXCLUSIVE_SPECIES: Partial<Record<number, 'BD' | 'SP'>> = {
  243: 'BD', 244: 'BD', 245: 'BD', 250: 'BD', 483: 'BD',
  144: 'SP', 145: 'SP', 146: 'SP', 249: 'SP', 484: 'SP',
};
export type SceneId = 'setup' | 'waiting' | 'guard' | 'starter' | 'tid' | 'tidDone' | 'fresh';

const PREVIEW_PREFERENCES_KEY = 'auto-bdsp-rng.sample.preview';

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

const PHASE_LABEL: Record<Phase, string> = {
  idle: '空闲', seedScript: '运行测种脚本', capture: '捕获 Seed', search: '搜索目标', advance: '过帧',
  transition: '过场', correction: '校正', reseed: '补救重测', waitTrigger: '等待触发帧', shiny: '撞闪',
  ocr: 'OCR 判闪', reverse: '自动反查', escape: '逃跑续搜', starterDialog: '御三家对话推进', naming: '取名',
  stopping: '正在停止',
};
export const phaseLabel = (p: Phase) => PHASE_LABEL[p];

const rid = () => 'R' + Date.now().toString(36).slice(-5).toUpperCase();

export class SampleBackend implements Backend {
  private listeners = new Set<Listener>();
  private logId = 1;
  private tlId = 1;
  private logs: LogEntry[] = [];
  private timeline: TimelineItem[] = [];
  private rounds: RoundSummary[] = [];
  private candidates = new Map<string, Candidate[]>(); // key `${runId}:${round}`
  private timers = new Set<number>();
  private tickers = new Set<number>();
  speed = 1;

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
      locked: ['template', 'npc', 'advanced', 'onePkNpc'],
      lockedReason: '御三家全自动按录像验证的固定对话时序推进，眼睛模板随软件内置，时序参数在采集时临时应用、不写回文件。',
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
  private advTicker = 0;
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
  private preferences: Commands['prefs.get']['res'] = { previewAlwaysOnTop: false, previewShowRegions: true, zoomFactor: null, monitorCollapsed: false };
  private previewPreferences = samplePreviewPreferences();
  private keyboard: Commands['controller.getKeyboard']['res'] = { enabled: false, available: true };
  private accepted: AcceptedCapture | undefined;
  private lastSuccessfulSeed: LastSuccessfulSeed | undefined;
  private manualRunning: { id: number; mode: CaptureMode; test: boolean } | null = null;
  private manualLive = false;
  private liveTicker = 0;
  private logSettings = { autoSave: true, logDirectory: '样例日志目录' };
  private updateSettings = { autoCheck: true };
  private updateStatus: Commands['app.getUpdateStatus']['res'] = { phase: 'idle' };
  private presets: Commands['static.presets']['res'] = [];
  private independentTables = new Map<string, { rows: TidRow[]; targets: Set<number> }>();
  private excludedSamples = new Map<number, Set<number>>();
  private clearedSamples = new Map<number, Set<number>>();
  private ocrSequence = 0;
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
  private staticJobs = new Map<string, { res: CompactResults; ctx: Parameters<typeof makeRow>[2]; appliedProfile: AppliedStaticProfile; sortKey?: string; sortIdx?: Uint32Array; done: boolean; cancelled?: boolean }>();

  constructor() {
    this.matcher.ready.then(() => {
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
    this.listeners.add(l);
    return () => this.listeners.delete(l);
  }
  private emit(e: BackendEvent) {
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
    return [{ snapshotId: `${runId}:${round}:sample`, runId, round, searchId: 'sample', seedEpoch: 1,
      kind: 'initial', seed: { seed0: summary.seed0, seed1: summary.seed1 }, createdAt: summary.startedAt,
      status: 'completed', rawCount: rows.length, reachableCount: rows.length, lockedRowId }];
  }
  private after(ms: number, fn: () => void) {
    const id = window.setTimeout(() => {
      this.timers.delete(id);
      fn();
    }, ms / this.speed);
    this.timers.add(id);
    return id;
  }
  private every(ms: number, fn: () => void) {
    const id = window.setInterval(fn, ms);
    this.tickers.add(id);
    return id;
  }
  private clearRunTimers() {
    for (const t of this.timers) clearTimeout(t);
    this.timers.clear();
    for (const t of this.tickers) clearInterval(t);
    this.tickers.clear();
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
    this.emit({ type: 'hello', sample: true, version: '4.0.0-ui-preview' });
    if (scene === 'fresh') {
      this.devices.video = { status: 'disconnected' };
      this.devices.easycon = { status: 'disconnected' };
    }
    this.emit({ type: 'devices', devices: this.devices });
    if (this.devices.video.status === 'connected') this.emitFrame();
    const t0 = Date.now() - 1000 * 60 * 42;
    this.log('app', '样例后端已启动：所有数据均为本地样例', 'info', t0);
    this.log('easycon', '已连接 COM3（115200）', 'info', t0 + 2000);
    this.log('capture', '视频源已连接：USB3.0 HD Video Capture · Media Foundation · 1920×1080', 'info', t0 + 3000);
    this.startAdvTicker();
    this.applyScene(scene);
  }

  private emitFrame() {
    this.emit({ type: 'frame', frame: { frameId: 1, sourceId: this.devices.video.sourceId, ts: Date.now(), ...SAMPLE_FRAME } });
  }

  private startAdvTicker() {
    clearInterval(this.advTicker);
    this.advTicker = window.setInterval(() => {
      if (this.devices.video.status !== 'connected') return;
      this.liveAdv += 1 + Math.round(Math.random() * 2);
      this.pushOverlay();
    }, 1000);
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
    await new Promise((r) => setTimeout(r, 60 + Math.random() * 90));
    const p = payload as never as Record<string, any>;
    const r = (v: unknown) => v as Commands[K]['res'];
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
        setTimeout(() => {
          this.devices.video = { status: 'connected', device, api, sourceId: `sample-${++this.sourceSequence}`, sourceWidth: 1920, sourceHeight: 1080, fps: 30 };
          this.emit({ type: 'devices', devices: { ...this.devices } });
          this.emitFrame();
          this.pushOverlay();
          this.log('capture', `视频源已连接：${device} · 1920×1080`);
        }, 900);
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
        setTimeout(() => {
          this.devices.easycon = { status: 'connected', port, busyBy: null };
          this.emit({ type: 'devices', devices: { ...this.devices } });
          this.log('easycon', `已连接 ${port}（115200）`);
          this.refreshPreflight();
        }, 700);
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
          // 锁定字段以文件为准，只接受 ROI 与阈值
          next = { ...prev, roi: c.roi, threshold: c.threshold };
        } else {
          // SPEC-03/15: 预览与桌面保存共用非负有限秒数契约，避免预览接受实机无法使用的参数。
          if (!validSeedTimeDelay(c.advanced.timeDelay)) throw new Error('时间延迟必须为非负有限秒数');
          next = { ...c, id, locked: undefined, lockedReason: undefined, usedBy: prev?.usedBy ?? [] };
          if (mode === 'create' && p.copyTemplateFrom) {
            const src = this.templates.get(p.copyTemplateFrom);
            if (src) this.templates.set(id, src);
          }
          const d = p.templateDraftId ? this.drafts.get(p.templateDraftId) : undefined;
          if (d) {
            this.templates.set(id, d);
            this.drafts.delete(p.templateDraftId);
          }
          const t = this.templates.get(id);
          if (t) this.attachTemplate(next, t);
          else Object.assign(next, { hasTemplate: false, templateUrl: undefined, templateSize: undefined });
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
        setTimeout(() => {
          if (this.script.status === 'pausing') this.setScript({ status: 'paused' });
        }, 300);
        return r(undefined);
      case 'scripts.resume': {
        if (this.script.status !== 'paused') return r({ ok: false, reason: '脚本尚未暂停。' });
        const lines = (p.text as string).split('\n');
        const upto = this.script.line ?? 0;
        for (let i = 0; i < upto; i++) {
          if ((lines[i] ?? '') !== (this.scriptLines[i] ?? ''))
            return r({ ok: false, reason: `第 ${i + 1} 行已执行或正在等待，不能修改。请从第 ${upto + 1} 行开始编辑。` });
        }
        // The demo only validates the basic instructions it simulates. The desktop uses the EasyCon compiler.
        const invalid = lines.findIndex((line) => {
          const source = line.trim();
          return (/^WAIT\b/i.test(source) && !/^WAIT\s+\d+$/i.test(source))
            || (/^PRINT\s+"/.test(source.toUpperCase()) && !/^PRINT\s+"(?:[^"\\]|\\.)*"$/i.test(source));
        });
        if (invalid !== -1) return r({ ok: false, reason: `第 ${invalid + 1} 行：指令格式无效。` });
        this.scriptLines = lines;
        this.setScript({ status: 'running' });
        return r({ ok: true });
      }
      case 'scripts.stop':
        this.setScript({ status: 'stopping' });
        setTimeout(() => {
          this.setScript({ status: 'idle', action: undefined, waitLeftMs: undefined });
          this.devices.easycon.busyBy = null;
          this.emit({ type: 'devices', devices: { ...this.devices } });
          this.log('script', '脚本已停止，已释放按键');
        }, 400);
        return r(undefined);
      case 'scripts.record':
        this.record(p.action);
        return r(undefined);

      case 'hunt.delaySamples': {
        const cfg = { ...this.hunt, target: { ...this.hunt.target, species: p.species } };
        const delay = this.estimateHuntDelay(p.delay ?? huntDelay(cfg, p.starter, undefined, p.species), p.species);
        const rows = this.sampleRounds(p.species).map((round, index) => {
          const excluded = this.excludedSamples.get(p.species)?.has(round.startedAt) ?? false;
          return { round: round.startedAt, observedAt: new Date(round.startedAt).toISOString(), candidates: [round.actualDelay!], excluded,
            status: excluded ? 'excluded' : delay.strategy === 'fixed' ? 'fixed_strategy' : index < delay.window ? 'used' : 'outside_window' };
        });
        return r({ rows: rows.slice(p.offset, p.offset + p.limit), total: rows.length, delay });
      }
      case 'hunt.setDelaySampleExcluded': {
        const excluded = this.excludedSamples.get(p.species) ?? new Set<number>();
        if (p.excluded) excluded.add(p.round); else excluded.delete(p.round);
        this.excludedSamples.set(p.species, excluded);
        return r({ ok: true });
      }
      case 'hunt.clearDelaySamples':
        this.clearedSamples.set(p.species, new Set([...(this.clearedSamples.get(p.species) ?? []), ...this.sampleRounds(p.species).map((round) => round.startedAt)]));
        return r({ ok: true });
      case 'hunt.getConfig':
        return r(this.normHunt(this.hunt));
      case 'hunt.saveConfig': {
        const request = payload as Commands['hunt.saveConfig']['req'];
        if ('delayUpdate' in request) {
          const { delay, species, starter } = request.delayUpdate;
          const next = this.estimateHuntDelay(delay, species);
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
            if (starter && (!isStarter(species) || this.estimateHuntDelay(delay, species).nextEstimate >= STARTER_DELAY_LIMIT)) {
              throw new Error(`御三家实际 Delay 须小于 ${STARTER_DELAY_LIMIT} 帧。`);
            }
          }
          this.hunt = this.mergeHuntConfig(request.config, request.starterDelayUpdates, request.delayUpdates);
        }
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
        const config = this.mergeHuntConfig(p.config);
        const items = this.huntPreflight(config);
        if (items.some((i) => i.required && i.status === 'missing')) throw new Error('启动条件未满足');
        // SPEC-32: 预检通过后才接收任务，拒绝错误版本时保留已保存的档案。
        this.hunt = config;
        const runId = rid();
        this.prepareRun(runId, this.hunt.starterAuto ? 'starter' : 'hunt', this.hunt, () => this.startHuntRun(runId));
        return r({ runId });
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
        this.tid = structuredClone(p.config);
        const runId = rid();
        this.prepareRun(runId, 'tid', this.tid, () => this.startTidRun(runId));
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
      case 'records.reverseEvidence': return r([]);
      case 'records.candidates': {
        if (!this.rounds.some((round) => round.runId === p.runId && round.round === p.round)) return r({ total: 0, rows: [] });
        const snapshot = this.recordSnapshots(p.runId, p.round)[0];
        if (p.snapshotId && snapshot?.snapshotId !== p.snapshotId) return r({ total: 0, rows: [] });
        const all = (this.candidates.get(`${p.runId}:${p.round}`) ?? []).map((row) => ({ ...row,
          snapshotId: snapshot?.snapshotId, rowId: row.id }));
        const rowId = p.rowId ?? p.candidateId;
        if (rowId) {
          const foundIndex = all.findIndex((candidate) => candidate.id === rowId);
          return r(foundIndex < 0 ? { total: all.length, rows: [] } : { total: all.length, rows: [all[foundIndex]], foundIndex });
        }
        const query = String(p.q ?? '').trim().toLowerCase();
        const rows = all.filter((row) => !query || [row.adv, row.pid, row.nature].some((value) => String(value).toLowerCase().includes(query)));
        return r({ total: rows.length, rows: rows.slice(p.offset, p.offset + p.limit) });
      }
      case 'records.clear': {
        const before = this.rounds.length;
        const active = this.run;
        const latestRun = active?.runId ?? this.lastStopReport?.runId;
        let throughRound = this.rounds.filter((round) => round.runId === latestRun && (!p.runId || p.runId === latestRun)).at(-1)?.round;
        for (const [key, table] of this.tidTables) {
          if (p.runId && p.runId !== table.runId) continue;
          if (active?.runId === table.runId && active.round === table.round) continue;
          this.tidTables.delete(key);
          if (!latestRun || latestRun === table.runId) throughRound = Math.max(throughRound ?? 0, table.round);
        }
        for (const summary of this.rounds) {
          if (p.runId && p.runId !== summary.runId) continue;
          // The active sample round still needs its candidates for the reverse guard.
          if (summary.runId === this.run?.runId && summary.round === this.run.round) continue;
          this.candidates.delete(`${summary.runId}:${summary.round}`);
        }
        this.rounds = this.rounds.filter((summary) => p.runId && p.runId !== summary.runId);
        this.timeline = this.timeline.filter((item) => p.runId && p.runId !== item.runId);
        this.emit({ type: 'records.cleared', ...(p.runId ? { runId: p.runId } : {}), ...(throughRound !== undefined ? { throughRound } : {}) });
        return r({ cleared: before - this.rounds.length });
      }
      case 'records.copy':
      case 'records.export': {
        const lines: string[] = [];
        for (const round of this.rounds) {
          if ((p.runId && round.runId !== p.runId) || (p.round !== undefined && p.round !== round.round)) continue;
          if (p.snapshotId && p.snapshotId !== this.recordSnapshots(round.runId, round.round)[0]?.snapshotId) continue;
          const rowId = p.rowId ?? p.candidateId;
          const candidates = (this.candidates.get(`${round.runId}:${round.round}`) ?? []).filter((row) => !rowId || row.id === rowId);
          for (const row of candidates) lines.push([round.runId, round.round, row.adv, row.nature, row.pid, row.tags?.join(' ')].join(','));
          if (!candidates.length && !p.candidateId) lines.push(`${round.runId},${round.round},,,,`);
        }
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
      case 'static.savePreset':
        this.presets = [...this.presets.filter((preset) => preset.name !== p.name), structuredClone(p as Commands['static.savePreset']['req'])];
        return r(structuredClone(this.presets));
      case 'static.deletePreset':
        this.presets = this.presets.filter((preset) => preset.name !== p.name);
        return r(structuredClone(this.presets));
      case 'static.copy': {
        const job = this.staticJobs.get(p.jobId);
        if (!job) throw new Error('找不到查询结果');
        const lines: string[] = [];
        for (let i = 0; i < job.res.n; i++) {
          if (p.adv !== undefined && p.adv !== job.res.adv[i]) continue;
          const row = this.rowAt(job, i);
          lines.push([row.adv, row.shiny, row.nature, ...row.ivs, ...(row.stats ?? [])].join('\t'));
        }
        await copyText(lines.join('\n'));
        return r({ rows: lines.length });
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
        if (this.manualRunning) {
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
      case 'ocr.cancel': this.ocrSequence++; return r(undefined);
      case 'ocr.calibrateShiny': {
        this.checkFrame(p);
        const sequence = ++this.ocrSequence;
        await new Promise((resolve) => setTimeout(resolve, 700));
        if (sequence !== this.ocrSequence) throw new Error('已取消识别');
        // SPEC-26: 建议阈值使用秒，按实测间隔上浮 20%。
        const intervalMs = p.starter ? 5400 : 1200;
        return r({ intervalMs, suggestedThresholdSec: intervalMs / 1000 * 1.2, mode: p.starter ? 'starter' : 'normal' });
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
        const sequence = ++this.ocrSequence;
        await new Promise((resolve) => setTimeout(resolve, 500));
        if (sequence !== this.ocrSequence) throw new Error('已取消识别');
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
      case 'iv.calc': return r(await this.ivCalc(p as Commands['iv.calc']['req']));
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
          if (phase !== 'staged') await new Promise((resolve) => setTimeout(resolve, 500));
        }
        return r({ mode, latest: '4.0.1' });
      }
      case 'app.installUpdate':
        if (!window.confirm('确认模拟重启安装？')) return r({ ok: false, cancelled: true });
        this.changeUpdate({ ...this.updateStatus, phase: 'installing' });
        await new Promise((resolve) => setTimeout(resolve, 400));
        this.changeUpdate({ ...this.updateStatus, phase: 'updated', message: '开发样例已完成。' });
        return r({ ok: true });
      case 'app.openRelease': return r({ ok: true });
      case 'app.checkUpdate':
        await new Promise((res) => setTimeout(res, 350));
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
        await new Promise((res) => setTimeout(res, 600));
        return r({ ok: true });
    }
    throw new Error('样例后端未实现：' + String(cmd));
  }

  // ───────────── 启动检查 ─────────────
  private normHunt(c: HuntConfig): HuntConfig {
    const x = normalizeHuntConfig(structuredClone(c));
    x.target = migrateTarget(x);
    delete (x as any).targets;
    if (x.starterDelay && isStarter(x.target.species)) {
      x.starterDelaysBySpecies = { [x.target.species]: x.starterDelay, ...x.starterDelaysBySpecies };
    }
    delete x.starterDelay;
    x.starterShinyThresholdSec = huntShinyThreshold(x, true);
    x.shinyThresholdSec = huntShinyThreshold(c, false);
    return x;
  }
  private mergeHuntConfig(input: HuntConfig, updates?: HuntConfig['starterDelaysBySpecies'], delayUpdates?: HuntDelayUpdate[]): HuntConfig {
    const config = this.normHunt(input);
    const species = config.target.species;
    const starter = config.starterAuto && isStarter(species);
    const starterDelaysBySpecies = { ...this.normHunt(this.hunt).starterDelaysBySpecies, ...updates };
    const delaysBySpecies = { ...this.hunt.delaysBySpecies };
    for (const update of delayUpdates ?? []) {
      const profiles = update.starter ? starterDelaysBySpecies : delaysBySpecies;
      profiles[update.species] = this.estimateHuntDelay(update.delay, update.species);
    }
    const normalDelay = delaysBySpecies[species] ?? config.delay;
    const hasNormalOverride = normalDelay.strategy !== 'fixed' || normalDelay.base !== 100 || normalDelay.window !== 5;
    if (starter) {
      const incoming = updates === undefined ? config.starterDelaysBySpecies?.[species] : undefined;
      if (incoming) starterDelaysBySpecies[species] = incoming;
      if (!starterDelaysBySpecies[species]) {
        if (delaysBySpecies[species] || (config.delaySpecies === species && hasNormalOverride)) starterDelaysBySpecies[species] = normalDelay;
        else if (!this.delaySamples(species).length) starterDelaysBySpecies[species] = { ...DEFAULT_STARTER_DELAY };
      }
    }
    return { ...config, delay: normalDelay, delaysBySpecies, starterDelaysBySpecies };
  }
  private sampleRounds(species: number) {
    return this.rounds.filter((round) => round.frozen.species === species && round.actualDelay !== undefined && !this.clearedSamples.get(species)?.has(round.startedAt)).sort((a, b) => b.startedAt - a.startedAt);
  }
  private delaySamples(species: number) {
    return this.sampleRounds(species).filter((round) => !this.excludedSamples.get(species)?.has(round.startedAt)).map((round) => round.actualDelay!);
  }
  private estimateHuntDelay(delay: HuntDelay, species: number): HuntDelay {
    const samples = this.delaySamples(species).slice(0, delay.window);
    if (!samples.length || delay.strategy === 'fixed') return { ...delay, nextEstimate: delay.base };
    const sorted = [...samples].sort((a, b) => a - b);
    const mean = (values: number[]) => values.reduce((sum, value) => sum + value, 0) / values.length;
    let next = samples[0];
    switch (delay.strategy) {
      case 'median': next = mean(sorted.slice(Math.floor((sorted.length - 1) / 2), Math.ceil((sorted.length + 1) / 2))); break;
      case 'rolling': next = mean(samples); break;
      case 'trimmed': {
        const trim = Math.floor(sorted.length * 0.1);
        next = mean(sorted.slice(trim, sorted.length - trim));
        break;
      }
      case 'ema': {
        const alpha = delay.ewmaAlpha ?? 0.5;
        next = samples.reduceRight((estimate, value) => alpha * value + (1 - alpha) * estimate);
        break;
      }
      case 'mode':
      case 'dense': {
        const width = delay.strategy === 'mode' ? 0 : delay.denseIntervalWidth ?? 2;
        let lo = 0;
        let count = 0;
        for (let hi = 0; hi < sorted.length; hi++) {
          while (sorted[hi] - sorted[lo] > width) lo++;
          if (hi - lo + 1 > count) {
            count = hi - lo + 1;
            next = mean(sorted.slice(lo, hi + 1));
          }
        }
        break;
      }
    }
    return { ...delay, nextEstimate: Math.round(next) };
  }
  huntPreflight(c: HuntConfig): PreflightItem[] {
    const items: PreflightItem[] = [];
    const t = c.target;
    const starter = c.starterAuto && !!t && isStarter(t.species);
    const looping = c.loop.kind !== 'once';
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
    items.push({ id: 'target', group: 'target', label: '目标精灵', status: hasT && !conflict ? 'ok' : 'missing', required: true,
      detail: conflict ? `${spName(t.species)}属于${HUNT_VERSION_LABELS[exclusive]}独占定点。`
        : hasT ? targetSummary(t) : t?.species ? `${spName(t.species)} · 至少需要 1 组条件` : '选择 1 种宝可梦',
      why: hasT && !conflict ? `${targetDetail(t)}。同组条件全部满足，任一组满足即可` : undefined, fix: { kind: 'addTarget' } });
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
      if (s.transition && c.transitionReserve > 0) {
        const transition = this.seedConfigs.find((config) => config.kind === 'transition' && config.id === c.transitionConfigId);
        items.push({ id: 'transitionConfig', group: 'seed', label: '过场校正配置', required: true,
          status: transition?.hasTemplate ? 'ok' : 'missing',
          detail: transition?.id ?? (c.transitionConfigId ? `${c.transitionConfigId}（未找到）` : '请选择过场配置'),
          fix: transition ? { kind: 'editSeedConfig', configId: transition.id } : undefined });
      }
      const seedRequired = c.start === 'script' || looping;
      items.push({ id: 'seed', group: 'script', label: '测种脚本', status: s.seed ? 'ok' : 'missing', required: seedRequired,
        detail: s.seed ?? '未选择', why: c.start === 'script' ? '从测种脚本开始需要' : looping ? '循环的后续轮次需要重新测种' : '单次且不从测种开始时可不选', fix: { kind: 'pickScript', slot: 'seed' } });
      items.push({ id: 'advance', group: 'script', label: '过帧脚本', status: s.advance ? 'ok' : 'missing', required: true,
        detail: s.advance ?? '未选择', why: '把 RNG 推进到目标附近', fix: { kind: 'pickScript', slot: 'advance' } });
      items.push({ id: 'shiny', group: 'script', label: '撞闪脚本', status: s.shiny ? 'ok' : 'missing', required: true,
        detail: s.shiny ?? '未选择', why: '在触发帧与目标遭遇', fix: { kind: 'pickScript', slot: 'shiny' } });
      items.push({ id: 'reverse', group: 'script', label: '捕捉反查脚本', status: s.reverse ? 'ok' : 'warn', required: false,
        detail: s.reverse ?? '未选择：不出闪时不会反查，也不会产生 delay 样本', fix: { kind: 'pickScript', slot: 'reverse' } });
      if (c.escapeContinue)
        items.push({ id: 'escape', group: 'script', label: '逃跑脚本', status: s.escape ? 'ok' : 'missing', required: true,
          detail: s.escape ?? '未选择', why: '已开启逃跑续搜', fix: { kind: 'pickScript', slot: 'escape' } });
    }
    const delay = this.estimateHuntDelay(huntDelay(c, starter), c.target.species);
    const invalidDelay = starter && delay.nextEstimate >= STARTER_DELAY_LIMIT;
    items.push({ id: 'delay', group: 'target', label: 'Delay 策略', status: invalidDelay ? 'missing' : 'ok', required: true, delay,
      detail: invalidDelay ? '御三家固定 200 帧窗口要求 Delay 小于 78 帧。' : '预计 Delay ' + delay.nextEstimate });
    // SPEC-09: 两种起始队首共用过帧和撞闪脚本，预检只补齐同步性格。
    if (!starter && c.syncMode && c.syncMode !== 'off' && !NATURES.some((nature) => nature === c.syncNature)) {
      items.push({ id: 'sync', group: 'target', label: '同步性格', status: 'missing', required: true, detail: '请选择同步精灵的性格。' });
    }
    const usesOcr = huntShinyThreshold(c, starter) > 0;
    if (!starter && c.escapeContinue && !usesOcr) items.push({ id: 'parameters', group: 'target', label: '运行参数', status: 'missing', required: true, detail: '启用逃跑续搜后必须将判闪阈值设为大于 0。' });
    if (usesOcr) items.push({ id: 'shinyDialog', group: 'ocr', label: 'OCR 判闪对话', status: 'ok', required: true, detail: starter ? '判闪对话与御三家战斗按钮' : '判闪对话', fix: { kind: 'openOcr', region: 'shinyDialog' } });
    if (starter || c.scripts.reverse) items.push({ id: 'reverseOcr', group: 'ocr', label: '反查 OCR 区域', status: 'ok', required: true, detail: '性格、个性、六项能力值', fix: { kind: 'openOcr' } });
    return items;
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
      { id: 'tidSeed', group: 'script', label: 'id 测种脚本', status: c.scripts.seed ? 'ok' : 'missing', required: c.start === 'script' || c.loop.kind !== 'once', detail: c.scripts.seed ?? '未选择', why: c.start === 'script' ? '从测种脚本开始需要' : '循环的后续轮次需要', fix: { kind: 'pickScript', slot: 'tidSeed' } },
      { id: 'tidNaming', group: 'script', label: '取名脚本', status: c.scripts.naming ? 'ok' : 'missing', required: true, detail: c.scripts.naming ?? '未选择', why: '在触发帧运行', fix: { kind: 'pickScript', slot: 'tidNaming' } },
    ];
  }
  private refreshPreflight() {
    this.emit({ type: 'preflight', task: 'hunt', items: this.huntPreflight(this.hunt) });
    this.emit({ type: 'preflight', task: 'tid', items: this.tidPreflight(this.tid) });
  }

  // ───────────── 运行模拟 ─────────────
  private setPhase(phase: Phase, attempt?: number, of?: number, label?: string) {
    if (!this.run) return;
    this.run.phase = phase;
    this.emit({ type: 'phase', runId: this.run.runId, round: this.run.round, phase, label: label ?? PHASE_LABEL[phase], attempt, of });
  }
  private newRound(round: number, kind: TaskKind, species: number, delay: number, waitFrames: number, startedAt = Date.now()): RoundSummary {
    return {
      runId: this.run!.runId, round, startedAt, kind, outcome: 'running',
      frozen: { delay, strategy: huntDelay(this.hunt, kind === 'starter', undefined, species).strategy, species, scriptWaitFrames: waitFrames,
        ...(kind === 'tid' ? {} : { target: structuredClone(this.hunt.target), shinyThresholdSec: huntShinyThreshold(this.hunt, kind === 'starter') }) },
      candidateCount: 0, warnings: [], researchCount: 0,
    };
  }
  private updateRound(patch: Partial<RoundSummary>) {
    if (!this.run) return;
    Object.assign(this.run.summary, patch);
    const i = this.rounds.findIndex((x) => x.runId === this.run!.runId && x.round === this.run!.round);
    if (i >= 0) this.rounds[i] = { ...this.run.summary };
    this.emit({ type: 'round.updated', summary: { ...this.run.summary } });
  }
  private beginRound(summary: RoundSummary) {
    this.run!.summary = summary;
    this.rounds.push({ ...summary });
    this.emit({ type: 'round.started', summary: { ...summary } });
  }

  /** 样例候选：每个候选按条件组轮流构造成满足其中一组，并如实计算满足了哪些组 */
  private genCandidates(seed: [string, string], species: number, n: number, base: number, mark?: { idx: number }) {
    const rng = new Xorshift128(seed[0], seed[1]);
    const groups = this.hunt.target.groups;
    const out: Candidate[] = [];
    let adv = base;
    for (let i = 0; i < n; i++) {
      adv += 40 + (rng.next() % 9000);
      const row = makeRow(rng.next(), adv, { species, lead: 'none' });
      const g = groups[i % Math.max(1, groups.length)];
      if (g) {
        if (g.shiny === 'star' || g.shiny === 'either') row.shiny = g.shiny === 'either' && i % 3 === 1 ? 'square' : 'star';
        if (g.shiny === 'square') row.shiny = 'square';
        if (g.natures?.length) row.nature = g.natures[i % g.natures.length];
        if (g.characteristics?.length) row.characteristic = g.characteristics[0];
        if (g.ivMin) row.ivs = row.ivs.map((v, k) => Math.max(v, g.ivMin![k]));
        if (g.ivMax) row.ivs = row.ivs.map((v, k) => Math.min(v, g.ivMax![k]));
        if (g.height) row.height = Math.min(g.height[1], Math.max(g.height[0], row.height));
        if (g.weight) row.weight = Math.min(g.weight[1], Math.max(g.weight[0], row.weight));
      }
      out.push({ ...row, id: `${this.run?.round ?? 0}:${adv}`, matchedGroups: matchGroups(row, groups) });
    }
    if (mark) out[mark.idx] = { ...out[mark.idx], tags: ['locked'] };
    return out;
  }

  private startProgress(base: number, current: number, target: number, delay: number, waitFrames: number, rate: number, onArrive: () => void) {
    if (!this.run) return;
    const trigger = target - delay - waitFrames;
    let cur = current;
    const push = () => {
      if (!this.run) return;
      const remain = Math.max(0, trigger - cur);
      const p: Progress = {
        runId: this.run.runId, round: this.run.round, at: Date.now(), currentAdv: cur, baseAdv: base,
        targetAdv: target, triggerAdv: trigger, etaMs: (remain / rate) * 1000, advPerSec: rate,
      };
      this.run.progress = p;
      this.emit({ type: 'progress', progress: p });
      this.pushOverlay();
    };
    push();
    const id = this.every(1000, () => {
      cur += Math.round(rate * this.speed * (0.92 + Math.random() * 0.16));
      if (cur >= trigger) {
        cur = trigger;
        push();
        clearInterval(id);
        this.tickers.delete(id);
        onArrive();
        return;
      }
      push();
    });
  }

  private startHuntRun(runId: string) {
    const c = this.hunt;
    const starter = c.starterAuto && isStarter(c.target.species);
    const kind: TaskKind = starter ? 'starter' : 'hunt';
    const species = c.target.species;
    this.run = { runId, kind, round: 1, phase: 'idle', startPoint: c.start, summary: null as never };
    this.emit({ type: 'run.started', runId, kind, startPoint: c.start, loop: c.loop, startedAt: Date.now() });
    this.log('hunt', `任务开始：${targetSummary(c.target)}（${targetDetail(c.target)}）· 起点「${c.start === 'script' ? '测种脚本' : c.start === 'capture' ? '捕获 Seed' : '校正'}」`);
    this.huntRound(1, species, kind);
  }

  private huntRound(round: number, species: number, kind: TaskKind) {
    if (!this.run) return;
    this.run.round = round;
    const profile = this.estimateHuntDelay(huntDelay(this.hunt, kind === 'starter', undefined, species), species);
    const delay = profile.nextEstimate;
    const waitFrames = Number(SCRIPT_FILES.find((s) => s.path === this.hunt.scripts.shiny)?.params._闪帧 ?? 0);
    this.beginRound(this.newRound(round, kind, species, delay, waitFrames));
    this.tl('phase', `第 ${round} 轮开始，冻结 delay ${delay}（${profile.strategy === 'fixed' ? '固定' : '中位数'}）`, { delay });
    this.log('hunt', `第 ${round} 轮开始：本轮 delay 冻结为 ${delay}`);
    const steps: Array<[Phase, number, () => void]> = [];
    const go = (i: number) => {
      if (!this.run || this.run.stopping) return;
      if (i >= steps.length) return;
      const [ph, ms, fn] = steps[i];
      this.setPhase(ph);
      fn();
      this.after(ms, () => go(i + 1));
    };
    const seed: [string, string] = ['3A1F' + (round * 7919).toString(16).toUpperCase().padStart(12, '0'), 'C0DE' + (round * 104729).toString(16).toUpperCase().padStart(12, '0')];
    if (this.run.startPoint === 'script' || round > 1) steps.push(['seedScript', 1800, () => this.log('script', `运行 ${this.hunt.scripts.seed}`)]);
    steps.push(['capture', 3600, () => {
      let done = 0;
      const id = this.every(90, () => {
        done = Math.min(40, done + 1);
        this.emit({ type: 'capture.progress', done, total: 40, mode: 'seed' });
        if (done >= 40) { clearInterval(id); this.tickers.delete(id); }
      });
    }]);
    steps.push(['search', 900, () => {
      this.recordRecentSeed(seed, this.hunt.starterAuto ? 'starter' : 'hunt');
      this.updateRound({ seed0: seed[0], seed1: seed[1] });
      this.tl('result', `捕获 Seed 成功`, { Seed0: seed[0], Seed1: seed[1] });
    }]);
    steps.push(['advance', 2200, () => {
      const cands = this.genCandidates(seed, species, 24, 1000, { idx: 6 });
      this.candidates.set(`${this.run!.runId}:${round}`, cands);
      const locked = cands[6];
      this.updateRound({ candidateCount: cands.length, lockedAdv: locked.adv });
      this.emit({ type: 'target.locked', runId: this.run!.runId, round, candidate: locked, researched: false });
      this.tl('result', `搜索到 ${cands.length} 个符合条件的候选，锁定最早可达的 Adv ${fmtInt(locked.adv)}`, { 候选: cands.length, 'Adv': locked.adv });
      this.log('script', `运行 ${this.hunt.scripts.advance}`);
    }]);
    steps.push(['correction', 1600, () => {
      this.tl('info', '校正：采集 20 次玩家眨眼');
      let done = 0;
      this.emit({ type: 'capture.progress', done, total: 20, mode: 'correction' });
      const id = this.every(75, () => {
        done = Math.min(20, done + 1);
        this.emit({ type: 'capture.progress', done, total: 20, mode: 'correction' });
        if (done >= 20) { clearInterval(id); this.tickers.delete(id); }
      });
    }]);
    steps.push(['waitTrigger', 0, () => {
      const locked = this.run!.summary.lockedAdv!;
      const cur = locked - 2600;
      this.tl('result', `校正成功：当前 Adv ${fmtInt(cur)}`, { Adv: cur });
      this.startProgress(0, cur, locked, delay, waitFrames, 14, () => this.huntAfterTrigger(round, species, kind));
    }]);
    go(0);
  }

  private huntAfterTrigger(round: number, species: number, kind: TaskKind) {
    if (!this.run) return;
    this.emit({ type: 'progress.clear', runId: this.run.runId });
    this.setPhase('shiny');
    const starter = kind === 'starter';
    const threshold = this.run.summary.frozen.shinyThresholdSec ?? huntShinyThreshold(this.hunt, starter);
    const next = (outcome: 'notShiny' | 'unknown') => {
      if (!this.run) return;
      if (starter || this.hunt.scripts.reverse) {
        this.setPhase('reverse');
        this.after(2000, () => this.reverseGuardStop(round, species));
        return;
      }
      this.updateRound({ outcome, endedAt: Date.now() });
      const loop = this.hunt.loop;
      if (loop.kind === 'infinite' || loop.kind === 'count' && round < loop.count) {
        this.huntRound(round + 1, species, kind);
        return;
      }
      this.finishRun({ runId: this.run.runId, round, phase: this.run.phase, code: 'completed', title: '任务已完成',
        detail: threshold === 0 ? '撞闪脚本已执行完毕。自动 OCR 判闪已关闭。' : '撞闪脚本已执行完毕。',
        evidence: [], candidateIds: [], suggestions: [] });
    };
    this.log('script', starter ? '到达触发帧，选择御三家' : `到达触发帧，运行 ${this.hunt.scripts.shiny}`);
    this.after(2500, () => {
      if (!this.run) return;
      if (threshold === 0) {
        this.tl('info', '已跳过自动 OCR 判闪');
        // SPEC-11: 跳过判闪时没有未闪证据，按原轮次策略继续并保留未判定结果。
        next('unknown');
        return;
      }
      this.setPhase('ocr');
      this.after(1800, () => {
        if (!this.run) return;
        const region = this.ocrRegions.find(({ id }) => id === 'shinyDialog');
        // SPEC-12: 预览用不可识别的区域模拟 OCR 失败；没有间隔证据时保护现场以免漏闪。
        if (!region || region.rect.w <= 0 || region.rect.h <= 0) {
          this.updateRound({ outcome: 'unknown', endedAt: Date.now() });
          this.finishRun({ runId: this.run.runId, round, phase: 'ocr', code: starter ? 'starterUnknown' : 'completed',
            title: '未能完成自动判闪', detail: '请人工核对当前游戏画面。', framePreserved: true,
            evidence: [], candidateIds: [], suggestions: [{ label: '检查 OCR 区域', action: { kind: 'openOcr', region: 'shinyDialog' } }] });
          return;
        }
        const measured = 4.71;
        const shiny = measured > threshold;
        this.tl('result', `OCR 判闪：${shiny ? '出闪' : '未出闪'}（间隔 ${measured.toFixed(2)} 秒，阈值 ${threshold.toFixed(2)} 秒）`);
        if (!shiny) return next('notShiny');
        this.updateRound({ outcome: 'shiny', endedAt: Date.now() });
        this.finishRun({ runId: this.run.runId, round, phase: 'ocr', code: starter ? 'starterShiny' : 'shinyFound',
          title: 'OCR 判定出闪', detail: '判闪间隔已超过阈值，请在画面上确认。',
          evidence: [{ label: 'OCR 判闪间隔', value: `${measured.toFixed(2)} 秒`, compare: { measured, threshold, unit: '秒', higherMeans: '超过阈值判为出闪' } }],
          candidateIds: [], suggestions: [], inputsStopped: true, framePreserved: false });
      });
    });
  }

  private reverseGuardStop(round: number, species: number) {
    if (!this.run) return;
    const key = `${this.run.runId}:${round}`;
    const cands = this.candidates.get(key) ?? [];
    const idx = Math.min(9, cands.length - 1);
    const hit: Candidate = { ...cands[idx], shiny: 'star', nature: '固执', characteristic: '喜欢胡闹', tags: ['matched', 'unique'] };
    cands[idx] = hit;
    this.tl('warn', `自动反查只匹配到 1 个个体：Adv ${fmtInt(hit.adv)} ★ 星闪`, { Adv: hit.adv, 匹配: 1 });
    const threshold = this.run.summary.frozen.shinyThresholdSec ?? huntShinyThreshold(this.hunt, this.run.kind === 'starter');
    const cause = threshold > 0 ? 'OCR 初判未出闪' : '本轮关闭了自动 OCR 判闪';
    this.log('hunt', `反查保护：${cause}，唯一匹配个体 Adv ${hit.adv} 为星闪，停机`, 'warn');
    this.updateRound({ outcome: 'reverseGuard', endedAt: Date.now(), actualDelay: 81 });
    const report: StopReport = {
      runId: this.run.runId, round, phase: 'reverse', code: 'reverseGuard',
      title: '反查保护停机：唯一匹配个体是星闪',
      detail: `${cause}，自动反查只匹配到 1 个星闪个体。程序已停机，并保留当前画面供你确认。`,
      evidence: [
        ...(threshold > 0 ? [{ label: 'OCR 判闪间隔', value: '4.71 秒', compare: { measured: 4.71, threshold, unit: '秒', higherMeans: '超过阈值判为出闪' }, tone: 'warn' as const }] : []),
        { label: '反查输入', value: '性格 固执 · 个性 喜欢胡闹 · 能力值 173/161/130/129/135/146' },
        { label: '匹配个体数', value: '1 个', tone: 'danger' },
        { label: '实际 delay', value: `81（本轮冻结 ${this.run.summary.frozen.delay}）` },
      ],
      candidateIds: [hit.id],
      suggestions: [
        { label: '在画面上人工确认', action: { kind: 'connectVideo' } },
        { label: '调整判闪阈值', action: { kind: 'openThreshold' } },
        { label: '打开轮次记录', action: { kind: 'openRecord' } },
      ],
      inputsStopped: true, framePreserved: false,
    };
    this.finishRun(report);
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
    this.log(run.kind === 'tid' ? 'tid' : 'hunt', '收到停止请求：正在结束当前脚本…');
    // 停止确认需要等待脚本释放按键，样例中延迟 1.4 秒
    for (const t of this.timers) clearTimeout(t);
    this.timers.clear();
    for (const t of this.tickers) clearInterval(t);
    this.tickers.clear();
    window.setTimeout(() => {
      if (this.run !== run) return;
      this.tl('info', `用户在「${PHASE_LABEL[run.phase]}」阶段停止`);
      this.updateRound({ outcome: 'stopped', endedAt: Date.now() });
      this.log(run.kind === 'tid' ? 'tid' : 'hunt', '任务已停止，已释放按键');
      this.finishRun({
        runId: run.runId, round: run.round, phase: run.phase, code: 'user', title: '已停止',
        detail: `你在「${PHASE_LABEL[run.phase]}」阶段停止了任务。脚本已结束并释放按键，不会触发后续重试或测种脚本。`,
        evidence: [
          { label: '停止阶段', value: PHASE_LABEL[run.phase] },
          ...(run.progress ? [{ label: '停止时 Adv', value: fmtInt(run.progress.currentAdv) }] : []),
        ],
        candidateIds: [], suggestions: [],
      });
    }, 1400);
  }

  // ───────────── TID ─────────────
  private tidSeed: [string, string] = ['7D3A19C24E81F05B', '0A55E6D1983BC247'];
  private tidTables = new Map<string, { runId: string; round: number; rows: TidRow[]; targets: Set<number>; matches: number[] }>();
  private computeTid(runId: string, round: number) {
    const rng = new Xorshift128(this.tidSeed[0], this.tidSeed[1]);
    const rows: TidRow[] = [];
    let t = 0;
    const targets = new Set(this.tid.targets);
    const matches: number[] = [];
    for (let a = 0; a < this.tid.range; a++) {
      const v = rng.next();
      let row = tidRowFrom(v, a, t);
      // 样例：保证目标池中第一项在搜索范围内命中，方便演示
      if (a === 18342) row = { ...row, display: this.tid.targets[0] ?? row.display };
      if (targets.has(row.display)) matches.push(a);
      rows.push(row);
      t += munchlaxIntervalMs(a) / 16;
    }
    this.tidTables.set(`${runId}:${round}`, { runId, round, rows, targets, matches });
  }
  private generateTidTable(query: Commands['tid.table.generate']['req']) {
    if (query.range > 250_000) throw new Error('样例 ID 表最多生成 250,000 帧。');
    const rng = new Xorshift128(query.seed0, query.seed1);
    const rows: TidRow[] = [];
    const targets = new Set(query.targets ?? []);
    const matches: number[] = [];
    let elapsed = 0;
    for (let adv = 0; adv <= query.range; adv++) {
      const row = tidRowFrom(rng.next(), adv, elapsed);
      if (adv < (query.adv ?? 0)) row.elapsedMs = null;
      else {
        if (query.measuredAt !== undefined) row.arrivalAt = query.measuredAt + elapsed;
        elapsed += munchlaxIntervalMs(adv) / 16;
      }
      if (targets.has(row.display)) matches.push(adv);
      rows.push(row);
    }
    const tableId = 'T' + rid();
    this.independentTables.clear();
    this.independentTables.set(tableId, { rows, targets });
    return { tableId, total: rows.length, matches, matchCount: matches.length, targetAdv: matches[0] };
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
  private startTidRun(runId: string) {
    this.run = { runId, kind: 'tid', round: 1, phase: 'idle', startPoint: this.tid.start, summary: null as never };
    this.emit({ type: 'run.started', runId, kind: 'tid', startPoint: this.tid.start, loop: this.tid.loop, startedAt: Date.now() });
    this.tidRound(1, true);
  }
  private tidRound(round: number, fresh: boolean) {
    if (!this.run) return;
    this.run.round = round;
    this.beginRound(this.newRound(round, 'tid', 0, this.tid.delay, 0));
    this.log('tid', `第 ${round} 轮开始：delay ${this.tid.delay}`);
    const steps: Array<[Phase, number, () => void]> = [];
    if (fresh) steps.push(['seedScript', 1500, () => this.log('script', `运行 ${this.tid.scripts.seed}`)]);
    steps.push(['capture', 3000, () => {
      let done = 0;
      const id = this.every(45, () => {
        done = Math.min(64, done + 1);
        this.emit({ type: 'capture.progress', done, total: 64, mode: 'tid' });
        if (done >= 64) { clearInterval(id); this.tickers.delete(id); }
      });
    }]);
    steps.push(['search', 800, () => {
      this.recordRecentSeed(this.tidSeed, 'tid');
      this.updateRound({ seed0: this.tidSeed[0], seed1: this.tidSeed[1] });
      if (this.run) this.computeTid(this.run.runId, round);
      this.tl('result', 'TID/SID Seed 捕获成功', { Seed0: this.tidSeed[0], Seed1: this.tidSeed[1] });
    }]);
    steps.push(['waitTrigger', 0, () => this.tidWait(round)]);
    const go = (i: number) => {
      if (!this.run || this.run.stopping || i >= steps.length) return;
      const [ph, ms, fn] = steps[i];
      this.setPhase(ph);
      fn();
      this.after(ms, () => go(i + 1));
    };
    go(0);
  }
  private tidWait(round: number) {
    if (!this.run) return;
    const table = this.tidTables.get(`${this.run.runId}:${round}`);
    if (!table) return;
    const target = table.matches[0] ?? Math.min(18342, table.rows.length - 1);
    const row = table.rows[target];
    this.emit({ type: 'tid.rows', runId: this.run.runId, round, total: table.rows.length, matches: table.matches });
    this.updateRound({ lockedAdv: target, candidateCount: table.matches.length });
    this.tl('result', `命中 ${table.matches.length} 个目标，选择最早的 ${tid6(row.display)}（Adv ${fmtInt(target)}）`, { 'Display TID': tid6(row.display), Adv: target });
    const cur = target - this.tid.delay - 1460;
    this.startProgress(0, cur, target, this.tid.delay, 0, 8.4, () => {
      if (!this.run) return;
      this.emit({ type: 'progress.clear', runId: this.run.runId });
      this.setPhase('naming');
      this.log('script', `到达触发帧 ${fmtInt(target - this.tid.delay)}，运行 ${this.tid.scripts.naming}`);
      this.after(3200, () => {
        if (!this.run) return;
        const result: NamingResult = { runId: this.run.runId, round, status: 'done', targetTid: row.display, targetAdv: target, triggerAdv: target - this.tid.delay, actualAdv: target - this.tid.delay + 1, waitedMs: 174000 };
        this.emit({ type: 'naming.result', result });
        this.updateRound({ outcome: 'named', endedAt: Date.now() });
        this.tl('result', `取名脚本执行完毕：在 Adv ${fmtInt(result.actualAdv)} 触发（计划 ${fmtInt(result.triggerAdv)}）`);
        this.finishRun({
          runId: this.run.runId, round, phase: 'naming', code: 'completed', outcome: 'named', title: '取名脚本已执行完毕',
          detail: `目标 ${tid6(row.display)} 的取名脚本已按计划触发，请在游戏中确认训练家卡片上的 ID。`,
          evidence: [{ label: '触发帧', value: `${fmtInt(result.triggerAdv)}（实际 ${fmtInt(result.actualAdv)}）`, tone: 'good' }],
          candidateIds: [], suggestions: [],
        });
      });
    });
  }

  // ───────────── 场景 ─────────────
  applyScene(scene: SceneId) {
    this.clearRunTimers();
    this.run = null;
    this.timeline = [];
    this.rounds = [];
    this.candidates.clear();
    this.tidTables.clear();
    this.emit({ type: 'progress.clear', runId: '*' });
    const now = Date.now();
    if (scene === 'setup' || scene === 'fresh') {
      this.refreshPreflight();
      return;
    }
    if (scene === 'tid' || scene === 'tidDone') {
      const runId = 'R7T2Q';
      this.computeTid(runId, 2);
      this.run = { runId, kind: 'tid', round: 2, phase: 'waitTrigger', startPoint: 'script', summary: null as never };
      this.emit({ type: 'run.started', runId, kind: 'tid', startPoint: 'script', loop: this.tid.loop, startedAt: now - 9 * 60000 });
      this.run.round = 1;
      const r1 = this.newRound(1, 'tid', 0, this.tid.delay, 0, now - 9 * 60000);
      this.beginRound({ ...r1, outcome: 'missed', endedAt: now - 5 * 60000, seed0: '1B0F3C9A7E2D4410', seed1: '9C3E02B7A1D5F688', warnings: ['搜索范围内未命中目标'] });
      this.tl('warn', '搜索范围 30 000 内未命中目标，重新测种', {}, now - 5 * 60000);
      this.run.round = 2;
      this.beginRound(this.newRound(2, 'tid', 0, this.tid.delay, 0, now - 5 * 60000 + 1000));
      this.recordRecentSeed(this.tidSeed, 'tid');
      this.tl('result', 'TID/SID Seed 捕获成功', { Seed0: this.tidSeed[0], Seed1: this.tidSeed[1] }, now - 3 * 60000);
      this.updateRound({ seed0: this.tidSeed[0], seed1: this.tidSeed[1] });
      this.emit({ type: 'phase', runId, round: 2, phase: 'waitTrigger', label: PHASE_LABEL.waitTrigger });
      if (scene === 'tid') this.tidWait(2);
      else {
        this.tidWait(2);
        this.clearRunTimers();
        const { rows, matches } = this.tidTables.get(`${runId}:2`)!;
        const target = matches[0] ?? Math.min(18342, rows.length - 1);
        const row = rows[target];
        this.emit({ type: 'progress.clear', runId });
        const result: NamingResult = { runId, round: 2, status: 'done', targetTid: row.display, targetAdv: target, triggerAdv: target - this.tid.delay, actualAdv: target - this.tid.delay + 1, waitedMs: 174300 };
        this.emit({ type: 'naming.result', result });
        this.updateRound({ outcome: 'named', endedAt: now });
        this.tl('result', `取名脚本执行完毕：在 Adv ${fmtInt(result.actualAdv)} 触发（计划 ${fmtInt(result.triggerAdv)}）`);
        this.finishRun({
          runId, round: 2, phase: 'naming', code: 'completed', outcome: 'named', title: '取名脚本已执行完毕',
          detail: `目标 ${tid6(row.display)} 的取名脚本已按计划触发，请在游戏中确认训练家卡片上的 ID。`,
          evidence: [{ label: '触发帧', value: `${fmtInt(result.triggerAdv)}（实际 ${fmtInt(result.actualAdv)}）`, tone: 'good' }],
          candidateIds: [], suggestions: [],
        });
      }
      return;
    }
    // 定点 / 御三家
    const starter = scene === 'starter';
    if (starter) {
      this.hunt = { ...this.hunt, target: { species: 387, groups: [{ shiny: 'either' }] }, starterAuto: true, starterDelaysBySpecies: { 387: { strategy: 'median', base: 66, nextEstimate: 67, window: 10 } } };
    } else {
      this.hunt = { ...this.hunt, target: { species: 493, groups: [{ shiny: 'star', natures: ['胆小'] }, { shiny: 'square', natures: ['内敛'] }] }, starterAuto: false, shinyThresholdSec: 5, delay: { strategy: 'median', base: 78, nextEstimate: 80, window: 10 }, scripts: { ...this.hunt.scripts, shiny: '阿尔宙斯.txt' } };
    }
    const species = this.hunt.target.species;
    const kind: TaskKind = starter ? 'starter' : 'hunt';
    const runId = starter ? 'R5S8K' : 'R3M9A';
    const t0 = now - 31 * 60000;
    this.run = { runId, kind, round: 1, phase: 'idle', startPoint: 'script', summary: null as never };
    this.emit({ type: 'run.started', runId, kind, startPoint: 'script', loop: this.hunt.loop, startedAt: t0 });
    const histOutcomes: RoundSummary['outcome'][] = starter ? ['starterMissed', 'notShiny', 'notShiny'] : ['notShiny', 'noCandidate', 'notShiny'];
    const delays = starter ? [66, 66, 67] : [78, 79, 80];
    for (let i = 0; i < 3; i++) {
      const rd = i + 1;
      this.run.round = rd;
      const st = t0 + i * 9 * 60000;
      const seed: [string, string] = [`${(0x5a17c3 + rd * 977).toString(16).toUpperCase()}0C9B3D2E1`.slice(0, 16).padEnd(16, '7'), `${(0x8e21d4 + rd * 131).toString(16).toUpperCase()}4F6A7B8C9`.slice(0, 16).padEnd(16, '3')];
      this.beginRound({ ...this.newRound(rd, kind, species, delays[i], starter ? 0 : 36, st), seed0: seed[0], seed1: seed[1] });
      this.run.phase = 'search';
      const outcome = histOutcomes[i];
      const cands = outcome === 'noCandidate' ? [] : this.genCandidates(seed, species, 18 + i * 3, 1200, { idx: 3 });
      this.candidates.set(`${runId}:${rd}`, cands);
      this.tl('phase', `第 ${rd} 轮开始，冻结 delay ${delays[i]}`, { delay: delays[i] }, st);
      if (outcome === 'starterMissed') this.tl('warn', '错过选择时机：到达「要选哪一只？」时已超过目标帧，不选择精灵，重新测种', {}, st + 6 * 60000);
      else if (outcome === 'noCandidate') this.tl('warn', '搜索范围内没有符合条件的候选', {}, st + 60000);
      else this.tl('result', 'OCR 判闪：未出闪；反查得到实际 delay ' + (delays[i] + 1), { 实际delay: delays[i] + 1 }, st + 8 * 60000);
      this.updateRound({ outcome, endedAt: st + 8.5 * 60000, candidateCount: cands.length, lockedAdv: cands[3]?.adv, actualDelay: outcome === 'notShiny' ? delays[i] + 1 : undefined, warnings: outcome === 'starterMissed' ? ['错过选择时机'] : [] });
      this.log('hunt', `第 ${rd} 轮结束：${outcome === 'notShiny' ? '未出闪' : outcome === 'noCandidate' ? '无候选' : '错过选择时机'}`, outcome === 'notShiny' ? 'info' : 'warn', st + 8.5 * 60000);
    }
    // 当前第 4 轮
    const rd = 4;
    this.run.round = rd;
    const st = now - 4 * 60000;
    const delay = starter ? 67 : 80;
    const seed: [string, string] = ['E4C1A9077B2D53F0', '19A0BC77D3E2F481'];
    this.recordRecentSeed(seed, starter ? 'starter' : 'hunt');
    this.beginRound({ ...this.newRound(rd, kind, species, delay, starter ? 0 : 36, st), seed0: seed[0], seed1: seed[1] });
    const cands = this.genCandidates(seed, species, 27, 2000, { idx: 5 });
    this.candidates.set(`${runId}:${rd}`, cands);
    const locked = cands[5];
    this.updateRound({ candidateCount: cands.length, lockedAdv: locked.adv, researchCount: starter ? 0 : 1 });
    this.tl('phase', `第 ${rd} 轮开始，冻结 delay ${delay}（中位数，样本 9 轮）`, { delay }, st);
    this.tl('result', '捕获 Seed 成功', { Seed0: seed[0], Seed1: seed[1] }, st + 50000);
    if (!starter) {
      this.tl('warn', `校正后目标 Adv ${fmtInt(cands[2].adv)} 已不可达，同轮重新搜索`, {}, st + 110000);
      this.tl('result', `重新搜索：锁定 Adv ${fmtInt(locked.adv)}`, { Adv: locked.adv }, st + 112000);
    } else {
      this.tl('result', `锁定 Adv ${fmtInt(locked.adv)}；已预留退出放大模式、OCR 确认与对话时间`, { Adv: locked.adv }, st + 60000);
    }
    this.emit({ type: 'target.locked', runId, round: rd, candidate: locked, researched: !starter });
    this.emit({ type: 'delay.estimate', species, nextEstimate: delay + 1, reason: '第 3 轮反查新增样本' });
    if (scene === 'waiting') {
      this.setPhase('waitTrigger');
      this.tl('result', `校正成功：当前 Adv ${fmtInt(locked.adv - 3100)}`, {}, st + 150000);
      this.startProgress(0, locked.adv - 3100 + 410, locked.adv, delay, 36, 14, () => this.huntAfterTrigger(rd, species, kind));
    } else if (scene === 'starter') {
      this.setPhase('starterDialog', 2, 4, '御三家对话推进 · 「博士……」');
      this.startProgress(0, locked.adv - 900, locked.adv, delay, 0, 9, () => {
        this.setPhase('ocr');
        this.after(2400, () => {
          this.updateRound({ outcome: 'unknown', endedAt: Date.now() });
          this.finishRun({
            runId, round: rd, phase: 'ocr', code: 'starterUnknown', title: '判定未知：未识别到战斗按钮',
            detail: '「去吧/上吧」之后 8 秒内没有识别到战斗按钮，无法计算判闪间隔，程序已停机。', evidence: [{ label: '御三家战斗区域', value: '未识别' }],
            candidateIds: [], suggestions: [{ label: '检查 OCR 区域', action: { kind: 'openOcr', region: 'starterBattle' } }],
          });
        });
      });
    } else if (scene === 'guard') {
      this.run.phase = 'reverse';
      this.tl('result', `校正成功：当前 Adv ${fmtInt(locked.adv - 3100)}`, {}, st + 150000);
      this.tl('phase', `到达触发帧 ${fmtInt(locked.adv - delay - 36)}，运行 阿尔宙斯.txt`, {}, st + 200000);
      this.tl('result', 'OCR 判闪：未出闪（间隔 4.71 秒 < 阈值 5.00 秒）', { 间隔: '4.71s', 阈值: '5.00s' }, st + 215000);
      this.log('script', '运行 捕捉反查脚本.txt', 'info', st + 216000);
      this.log('ocr', '性格=固执 个性=喜欢胡闹 能力值=173/161/130/129/135/146', 'info', st + 228000);
      this.reverseGuardStop(rd, species);
    }
  }

  // ───────────── 定点数据（离线） ─────────────
  private staticGenerate(q: Commands['static.generate']['req']['query']) {
    const jobId = 'J' + Math.random().toString(36).slice(2, 7);
    const res = new CompactResults();
    const ctx = { species: q.species, lead: q.lead, syncNature: q.syncNature };
    const appliedProfile: AppliedStaticProfile = { version: q.profile?.version ?? 'BD', tid: q.profile?.tid ?? 12345,
      sid: q.profile?.sid ?? 54321, pid: q.pid?.toUpperCase() };
    this.staticJobs.set(jobId, { res, ctx, appliedProfile, done: false });
    const rng = new Xorshift128(q.seed0, q.seed1);
    rng.advance(q.initialAdv + q.offset);
    const total = q.extraAdv + 1;
    let i = 0;
    const chunk = () => {
      const job = this.staticJobs.get(jobId)!;
      if (job.cancelled) {
        job.done = true;
        this.emit({ type: 'static.progress', jobId, scanned: i, range: total, matched: res.n, done: true, cancelled: true });
        return;
      }
      const end = Math.min(total, i + 40000);
      for (; i < end; i++) {
        const sub = (rng.s[0] ^ rng.s[3]) >>> 0;
        const row = makeRow(sub, q.initialAdv + i, ctx);
        if ((!appliedProfile.pid || row.pid === appliedProfile.pid) && matchFilter(row, q.filter)) {
          if (res.n >= 5_000_000) {
            job.done = true;
            const guidance = '请缩小帧范围或收紧筛选。';
            this.emit({ type: 'static.progress', jobId, scanned: i + 1, range: total, matched: res.n, done: true,
              error: '匹配结果超出上限', errorDetails: { code: 'STATIC_RESULT_CAP_EXCEEDED', limit: 5_000_000, guidance } });
            return;
          }
          res.push(q.initialAdv + i, sub);
        }
        rng.next();
      }
      const done = i >= total;
      job.done = done;
      this.emit({ type: 'static.progress', jobId, scanned: i, range: total, matched: res.n, done, ...(done && { appliedProfile }) });
      if (!done) setTimeout(chunk, 16);
    };
    setTimeout(chunk, 0);
    return jobId;
  }
  private rowAt(job: { res: CompactResults; ctx: any }, i: number): StaticRow {
    const row = makeRow(job.res.sub[i], job.res.adv[i], job.ctx);
    return { ...row, stats: calcStats(row.species, speciesById.get(row.species)?.level ?? 50, row.ivs, row.nature) ?? undefined };
  }
  private staticPage(jobId: string, offset: number, limit: number, sort?: { key: string; dir: 1 | -1 }, findPrefix?: string) {
    const job = this.staticJobs.get(jobId);
    if (!job) return { jobId, total: 0, scanned: 0, rows: [], offset };
    const n = job.res.n;
    let order: Uint32Array | null = null;
    if (sort && sort.key !== 'adv') {
      const k = `${sort.key}:${sort.dir}:${n}`;
      if (job.sortKey !== k) {
        const keys = new Float64Array(n);
        const strs: string[] = [];
        for (let i = 0; i < n; i++) {
          const r = this.rowAt(job, i) as any;
          const v = sort.key === 'ivsum' ? r.ivs.reduce((a: number, b: number) => a + b, 0) : sort.key.startsWith('iv') ? r.ivs[+sort.key.slice(2)] : sort.key === 'shiny' ? { none: 0, star: 1, square: 2 }[r.shiny as string] : r[sort.key];
          if (typeof v === 'number') keys[i] = v;
          else strs[i] = String(v);
        }
        const idx = new Uint32Array(n).map((_, i) => i);
        const arr = Array.from(idx);
        arr.sort((a, b) => (strs.length ? (strs[a] ?? '').localeCompare(strs[b] ?? '', 'zh') : keys[a] - keys[b]) * sort.dir || job.res.adv[a] - job.res.adv[b]);
        job.sortIdx = Uint32Array.from(arr);
        job.sortKey = k;
      }
      order = job.sortIdx!;
    } else if (sort?.dir === -1) {
      order = new Uint32Array(n).map((_, i) => n - 1 - i);
    }
    const at = (i: number) => (order ? order[i] : i);
    let foundIndex: number | undefined;
    if (findPrefix) {
      for (let i = 0; i < n; i++) {
        const r = this.rowAt(job, at(i));
        if (String(r.adv).startsWith(findPrefix) || r.pid.startsWith(findPrefix.toUpperCase()) || r.ec.startsWith(findPrefix.toUpperCase())) {
          foundIndex = i;
          break;
        }
      }
    }
    const rows: StaticRow[] = [];
    for (let i = offset; i < Math.min(n, offset + limit); i++) rows.push(this.rowAt(job, at(i)));
    return { jobId, total: n, scanned: n, rows, offset, foundIndex, appliedProfile: job.appliedProfile };
  }
  private staticExport(jobId: string, format: 'csv' | 'txt') {
    const job = this.staticJobs.get(jobId)!;
    const sep = format === 'csv' ? ',' : '\t';
    const head = ['Adv', '异色', '性格', '个性', 'HP', '攻击', '防御', '特攻', '特防', '速度', '特性', '性别', 'EC', 'PID', '身高', '体重'];
    const lines = [head.join(sep)];
    for (let i = 0; i < job.res.n; i++) {
      const r = this.rowAt(job, i);
      lines.push([r.adv, r.shiny === 'none' ? '' : r.shiny === 'star' ? '星闪' : '方闪', r.nature, r.characteristic, ...r.ivs, r.ability, r.gender === 'male' ? '♂' : r.gender === 'female' ? '♀' : '-', r.ec, r.pid, r.height, r.weight].join(sep));
    }
    const text = lines.join('\r\n');
    const name = `定点候选_${spName(job.ctx.species)}_${job.res.n}条.${format}`;
    // 样例实现：浏览器下载；真实后端弹系统保存框
    const blob = new Blob(['\ufeff' + text], { type: 'text/plain;charset=utf-8' });
    const a = document.createElement('a');
    a.href = URL.createObjectURL(blob);
    a.download = name;
    a.click();
    setTimeout(() => URL.revokeObjectURL(a.href), 4000);
    (window as any).__lastExport = { name, rows: job.res.n, bytes: text.length, head: lines.slice(0, 3) };
    return { path: name, rows: job.res.n };
  }

  // ───────────── 手动测种 ─────────────
  private manualCapture(mode: CaptureMode, test: boolean, seedPair?: [string, string]) {
    if (this.manualRunning) throw new Error('测种已在进行中');
    if (!test) this.toggleManualLive(false);
    const total = mode === 'tid' ? 64 : mode === 'correction' ? 20 : 40;
    let done = 0;
    this.emit({ type: 'capture.progress', done, total, mode, test });
    const id = window.setInterval(() => {
      this.emit({ type: 'capture.progress', done: ++done, total, mode, test });
      if (done < total) return;
      clearInterval(id);
      this.manualRunning = null;
      const [seed0, seed1] = seedPair ?? ['52894F4C57C832DD', 'FB09215F46310E06'];
      const adv = mode === 'correction' ? 48213 : 0;
      const measuredAt = Date.now();
      if (test || mode !== 'correction') this.recordRecentSeed([seed0, seed1], test ? 'probe' : 'manual');
      this.emit({ type: 'capture.result', mode, test, ok: true, seed0, seed1, adv, measuredAt, message: mode === 'correction' ? `校正成功：当前 Adv ${fmtInt(adv)}` : '捕获成功' });
      if (test) return;
      this.accepted = { mode, seed0, seed1, adv, measuredAt };
      this.toggleManualLive(true);
    }, 80);
    this.manualRunning = { id, mode, test };
  }
  // SPEC-15: 样例与桌面一致，手动校正锚点和最近测种成功分别保留。
  private recordRecentSeed([seed0, seed1]: [string, string], source: LastSuccessfulSeed['source']) {
    this.lastSuccessfulSeed = { seed0, seed1, source };
    this.lastSeed = [seed0, seed1];
    this.emit({ type: 'capture.lastSuccessfulSeed', lastSuccessfulSeed: this.lastSuccessfulSeed });
  }
  private toggleManualLive(active: boolean) {
    clearInterval(this.liveTicker);
    this.manualLive = active;
    if (!this.accepted) { this.manualLive = false; return; }
    const started = this.accepted;
    const update = () => {
      const adv = started.adv + Math.floor((Date.now() - started.measuredAt) * 0.012);
      const rng = new Xorshift128(started.seed0, started.seed1);
      for (let i = 0; i < adv; i++) rng.next();
      const hex = (value: number) => value.toString(16).padStart(8, '0').toUpperCase();
      const [a, b, c, d] = Array.from(rng.s, hex);
      this.emit({ type: 'capture.live', ...started, adv, seed0: a + b, seed1: c + d, active });
    };
    update();
    if (active) this.liveTicker = window.setInterval(update, 200);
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
    this.scriptLines = text.split('\n');
    this.setKeyboard(false);
    this.devices.easycon.busyBy = 'editor';
    this.emit({ type: 'devices', devices: { ...this.devices } });
    this.log('script', `开始运行 ${path}`);
    let line = 0;
    let waitLeft = 0;
    let loopI = 1;
    this.setScript({ status: 'running', canPause: true, file: path, source: path, line: 1, action: undefined, waitLeftMs: undefined, loop: undefined, error: undefined });
    const id = window.setInterval(() => {
      if (this.script.status === 'paused' || this.script.status === 'pausing') return;
      if (this.script.status !== 'running') {
        clearInterval(id);
        return;
      }
      if (waitLeft > 0) {
        waitLeft = Math.max(0, waitLeft - 100);
        this.setScript({ waitLeftMs: waitLeft });
        return;
      }
      const lines = this.scriptLines;
      while (line < lines.length && (!lines[line].trim() || lines[line].trim().startsWith('#'))) line++;
      if (line >= lines.length) {
        clearInterval(id);
        this.setScript({ status: 'idle', action: '完成', waitLeftMs: undefined });
        this.devices.easycon.busyBy = null;
        this.emit({ type: 'devices', devices: { ...this.devices } });
        this.log('script', `${path} 运行完成`);
        return;
      }
      const src = lines[line].trim();
      const m = src.match(/^WAIT\s+(\d+)/i);
      if (m) waitLeft = +m[1];
      if (/^NEXT/i.test(src) && loopI < 3) {
        loopI++;
        const back = lines.slice(0, line).map((l) => l.trim().toUpperCase()).lastIndexOf(lines.slice(0, line).map((l) => l.trim().toUpperCase()).reverse().find((l) => l.startsWith('FOR')) ?? '');
        this.setScript({ line: line + 1, action: src, loop: { i: loopI, n: 3 } });
        line = back + 1;
        return;
      }
      if (/^PRINT/i.test(src)) this.log('script', src.replace(/^PRINT\s*/i, '').replace('{_次数}', '30'));
      this.setScript({ line: line + 1, action: src, waitLeftMs: waitLeft || undefined });
      line++;
    }, 100);
  }
  private recordTimer = 0;
  private record(action: 'start' | 'pause' | 'resume' | 'stop') {
    clearInterval(this.recordTimer);
    if (action === 'start' || action === 'resume') {
      this.setScript({ recording: 'on' });
      const keys = ['A', 'B', 'LS UP,200', 'X', 'A', 'DOWN', 'A'];
      let i = 0;
      this.recordTimer = window.setInterval(() => {
        this.emit({ type: 'script.recorded', lines: [`WAIT ${300 + Math.round(Math.random() * 700)}`, keys[i++ % keys.length]] });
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
  private async ivCalc(p: Commands['iv.calc']['req']): Promise<Commands['iv.calc']['res']> {
    const catalog = await this.sampleIvCatalog();
    const base = catalog[p.species - 1]?.slice(1) as number[] | undefined ?? BASE_STATS[p.species];
    if (!base) return [];
    const observations = p.observations?.length ? p.observations : [{ level: p.level ?? 50, stats: p.stats ?? [], evs: p.evs }];
    const natures = p.nature ? [p.nature] : NATURES;
    return natures.flatMap((nature) => {
      const mods = natureMods(nature);
      const stat = (index: number, iv: number, level: number, ev: number) => {
        const core = Math.floor(((2 * base[index] + iv + Math.floor(ev / 4)) * level) / 100);
        if (index === 0) return p.species === 292 ? 1 : core + level + 10;
        return Math.floor((core + 5) * mods[index]);
      };
      const values = base.map((_, index) => Array.from({ length: 32 }, (_, iv) => iv).filter((iv) => observations.every((o) => !o.stats[index] || stat(index, iv, o.level, o.evs?.[index] ?? 0) === o.stats[index])));
      if (values.some((candidates) => !candidates.length)) return [];
      const ranges = values.map((candidates): [number, number] => [candidates[0], candidates.at(-1)!]);
      const latest = observations.reduce((a, b) => a.level > b.level ? a : b);
      const nextLevels = ranges.map(([lo, hi], index) => {
        if (lo === hi) return null;
        for (let level = latest.level + 1; level <= 100; level++) if (stat(index, lo, level, latest.evs?.[index] ?? 0) !== stat(index, hi, level, latest.evs?.[index] ?? 0)) return level;
        return null;
      });
      return [{ nature, ranges, values, nextLevels }];
    });
  }
}
