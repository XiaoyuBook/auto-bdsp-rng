import { useSyncExternalStore, useRef, useCallback, useEffect } from 'react';
import type { HintMode } from './lib/hints';
import { errorText } from './lib/frames';
import { appendLog, LOG_LIMIT } from './lib/logs';
import type {
  ActivitySnapshot, LogSettings, SearchSnapshot, PreflightResult, AcceptedCapture, LastSuccessfulSeed, CaptureLive, CaptureMode, CaptureResult, ControllerKeyboard, ControllerOutput, Preferences, UpdateStatus, Backend, BackendEvent, Candidate, Devices, FixAction, LogEntry, LoopMode, NamingResult, Phase, PreflightItem,
  HuntConfig, PreviewFrame, Progress, Rect, RoundSummary, ScriptRunState, SeedConfig, StartPoint, VideoState, StopReport, TaskKind, TemplateDraft, TimelineItem, TrainerSaves, VideoOverlay,
} from './contract/types';

// ───────────────────────── 状态形状 ─────────────────────────
export type Page = 'hunt' | 'tid' | 'static' | 'capture' | 'iv' | 'script' | 'ocr' | 'label' | 'records' | 'frlg';
export interface Nav {
  page: Page;
  /** 页面参数（例如轮次记录要定位的运行/轮次/候选） */
  params?: Record<string, any>;
  /** 每次导航自增，页面据此响应“再次跳转到同一处” */
  seq: number;
}

type DelayEstimate = { species: number; starter: boolean; nextEstimate: number; reason: string; delayRevision?: number };

export interface TaskView {
  runId: string;
  kind: TaskKind;
  startPoint: StartPoint;
  loop: LoopMode;
  startedAt: number;
  status: 'preparing' | 'running' | 'cancelling' | 'releasing' | 'stopped';
  /** 用户点击停止后、后端回执前的本地标记 */
  stopRequestedAt?: number;
  /** SPEC-LOCK：仅在本地等待停机确认时存在。请求身份不依赖可能复用的运行编号或点击毫秒。 */
  pendingStop?: { request: symbol; resume: 'preparing' | 'running' };
  round: number;
  phase: Phase;
  phaseLabel: string;
  attempt?: number;
  of?: number;
  phaseSince: number;
  /** 收件时的系统时间和页面单调时间，单位均为毫秒。两个时钟的原点不同。 */
  progress?: Progress & { receivedAt: number; receivedMonoMs?: number; waitStartAdv: number };
  locked?: Candidate;
  searchSnapshot?: SearchSnapshot;
  researched?: boolean;
  summary?: RoundSummary;
  /** SPEC-09：任务模式已知、首轮物种尚未知时，按物种暂存本模式的最新广播。 */
  pendingDelayEstimates?: Record<number, DelayEstimate>;
  timeline: TimelineItem[];
  capture?: { done: number; total: number; mode: string };
  naming?: NamingResult;
  tidMatches?: number[];
  report?: StopReport;
  /** 已完成轮次的简要结果，用于显示最近几轮 */
  history: RoundSummary[];
  historyClearedThrough?: number;
  /** SPEC-LOOP：已归档但还显示在当前页的单轮可能被精确删除，不能把它之前的轮次也算作已删。 */
  historyClearedRound?: number;
}

/**
 * Seed 配置编辑草稿（新增或编辑）。保存前只存在于前端；
 * 匹配反馈通过 config.previewRoi 让后端按草稿计算。
 */
export interface SeedEdit {
  mode: 'create' | 'edit';
  /** 打开编辑时选中的配置；新增以它为起点，取消新增回到它 */
  baseId: string;
  /** 草稿（新增时 id 为玩家输入的新名称） */
  cfg: SeedConfig;
  /** 本次截取、尚未保存的模板；null 表示沿用 baseId 的模板 */
  template: TemplateDraft | null;
  /** 发起编辑的页面与控件位置（同一页可有多个选择器） */
  page: Page;
  scope: string;
}

/** 眼睛选取画布：在大画布上编辑 Seed 草稿的 ROI 与模板。工作副本独立于草稿，应用后才写回。 */
export interface Framing {
  kind: 'eye';
  mode: 'roi' | 'template';
  /** 画布标题中的配置名（新增时为新名称） */
  configId: string;
  /** 匹配预览用的原配置 id（新增时为 baseId） */
  previewId: string;
  roi: Rect;
  threshold: number;
  /** 画布中的模板框（尚未截取时为建议位置） */
  tplRect: Rect | null;
  /** 本次在画布中截取的模板；null 表示沿用进入画布前的模板 */
  template: TemplateDraft | null;
  /** 进入画布前编辑器中的模板草稿，用于对比与取消恢复 */
  prevTemplate: TemplateDraft | null;
  /** 改动过哪些部分（用于「应用并返回」回显） */
  touched: { roi: boolean; template: boolean; threshold: boolean };
  /** 打开画布前所在页面 */
  from: Page;
  scope: string;
  locked: boolean;
  /** 每次从配置点击打开自增，用于触发即时静帧抓拍 */
  seq: number;
}

export interface Toast { id: number; tone: 'info' | 'warn' | 'error' | 'good'; text: string }

export interface AppState {
  connected: boolean;
  sample: boolean;
  version: string;
  runtimeError?: string;
  devices: Devices;
  frame: PreviewFrame | null;
  overlay: VideoOverlay;
  logs: LogEntry[];
  unseenWarn: number;
  preflight: { hunt: PreflightItem[]; tid: PreflightItem[] };
  task: TaskView | null;
  recordsRevision: number;
  delayEstimate: DelayEstimate | null;
  script: ScriptRunState;
  recordedSeq: number;
  recorded: string[];
  capture: { done: number; total: number; mode: CaptureMode; test?: boolean } | null;
  captureResult: (CaptureResult & { at: number }) | null;
  captureTestResult: (CaptureResult & { at: number }) | null;
  acceptedCapture: AcceptedCapture | null;
  lastSuccessfulSeed: LastSuccessfulSeed | null;
  captureWarning: Extract<BackendEvent, { type: 'capture.warning' }> | null;
  deviceFault: StopReport | null;
  captureLive: CaptureLive | null;
  preferences: Preferences | null;
  controllerKeyboard: ControllerKeyboard | null;
  controllerOutput: ControllerOutput | null;
  updateStatus: UpdateStatus;
  activity: ActivitySnapshot;
  /** 火红叶绿「生成并运行」的请求已发出、后端尚未登记准备期的那一小段（FR-34）。 */
  frlgStarting: boolean;
  logSettings?: LogSettings;
  staticProgress: Record<string, Extract<BackendEvent, { type: 'static.progress' }>>;
  nav: Nav;
  framing: Framing | null;
  /** SPEC-26/27/9C：切页时只在本窗口保留未保存的定点编辑与原始配置，返回后按最新配置复核。 */
  huntDraft: { saved: HuntConfig; cfg: HuntConfig } | null;
  /** 已保存的 Seed 配置（所有选择器共用同一份） */
  seedConfigs: SeedConfig[];
  /** BDSP 玩家存档；未读取时为 null，读取失败时记录原因 */
  saves: TrainerSaves | null;
  savesError: string;
  /** 存档整表提交进行中。全局只允许一次，关掉再打开编辑框也保持只读，避免两次整表提交互相覆盖。 */
  savesBusy: boolean;
  seedEdit: SeedEdit | null;
  /** 最近一次保存的配置，发起编辑的选择器据此选中新项 */
  seedSaved: { scope: string; baseId: string; id: string; seq: number } | null;
  /** 当前页面 Seed 配置选择器选中的配置，监看画面的眼睛按钮按它预览 ROI；没有选择器的页面为 null。 */
  eyeSeed: { scope: string; id: string } | null;
  /** 需要“就地补齐”的配置项，页面据此打开对应控件并高亮 */
  fixRequest: { action: FixAction; seq: number } | null;
  ui: {
    videoOpen: boolean;
    popover: null | 'video' | 'easycon' | 'notify' | 'help' | 'sample' | 'beacon' | 'game';
    modal: null | 'log' | 'update' | 'save' | 'saves' | 'scale' | 'guide' | 'keymap' | 'command';
    logContext?: { runId?: string; round?: number; source?: string };
    pad: boolean;
    /** 监看画面上的眼睛识别信息：ROI 外框、匹配框、分数与 Adv（本机偏好，默认隐藏）。 */
    eyeInfo: boolean;
    /** 制作视频：由地址参数 ?mode=record 打开，隐藏开发用的「样例数据」标记及规划中的游戏。 */
    record: boolean;
    /** 说明文字显示方式，默认简洁（只在标签旁放说明图标）。 */
    hints: HintMode;
    /** 当前游戏，侧栏和命令面板只显示它的导航。 */
    game: 'bdsp' | 'frlg' | 'swsh';
  };
  toasts: Toast[];
  notify: { enabled: boolean; qqEnabled?: boolean };
  keymap: Record<string, string> | null;
}

const GAME_KEY = 'auto-poke.game';
/** 上次选择的游戏。读不到或不可用时回到珍钻复刻。 */
function savedGame(): AppState['ui']['game'] {
  try {
    return globalThis.localStorage?.getItem(GAME_KEY) === 'frlg' ? 'frlg' : 'bdsp';
  } catch {
    return 'bdsp';
  }
}

/** 切换游戏并记住选择，跳到该游戏的第一个页面。 */
export function switchGame(game: AppState['ui']['game'], firstPage: Page) {
  try {
    globalThis.localStorage?.setItem(GAME_KEY, game);
  } catch {
    // 无法持久化时仍切换本次会话。
  }
  // 眼睛预览与存档弹窗只属于珍钻复刻：离开时撤下选中的 Seed 配置并关闭存档窗。
  setState((s) => ({
    eyeSeed: game === 'bdsp' ? s.eyeSeed : null,
    ui: { ...s.ui, game, popover: null, modal: game !== 'bdsp' && s.ui.modal === 'saves' ? null : s.ui.modal },
  }));
  navigate(firstPage);
}

const initial: AppState = {
  connected: false,
  sample: false,
  version: '',
  devices: { video: { status: 'disconnected' }, easycon: { status: 'disconnected' }, ports: [], cameras: [] },
  frame: null,
  overlay: {},
  logs: [],
  unseenWarn: 0,
  preflight: { hunt: [], tid: [] },
  task: null,
  recordsRevision: 0,
  delayEstimate: null,
  script: { status: 'idle', recording: 'off' },
  recordedSeq: 0,
  recorded: [],
  capture: null,
  captureResult: null,
  captureTestResult: null,
  acceptedCapture: null,
  lastSuccessfulSeed: null,
  captureWarning: null,
  deviceFault: null,
  captureLive: null,
  preferences: null,
  controllerKeyboard: null,
  controllerOutput: null,
  updateStatus: { phase: 'idle' },
  activity: { busy: false, mode: 'normal', blockers: [] },
  frlgStarting: false,
  staticProgress: {},
  nav: { page: 'hunt', seq: 0 },
  framing: null,
  huntDraft: null,
  seedConfigs: [],
  saves: null,
  savesError: '',
  savesBusy: false,
  seedEdit: null,
  seedSaved: null,
  eyeSeed: null,
  fixRequest: null,
  ui: { videoOpen: false, popover: null, modal: null, pad: false, eyeInfo: false, record: false, hints: 'concise', game: savedGame() },
  toasts: [],
  notify: { enabled: false },
  keymap: null,
};

// ───────────────────────── Store ─────────────────────────
type Listener = () => void;
let state: AppState = initial;
const listeners = new Set<Listener>();
const frameListeners = new Set<Listener>();
let backend: Backend | null = null;
let tauriPadBackend: Backend | null = null;
let toastId = 1;
let navSeq = 1;
let fixSeq = 1;
let framingSeq = 1;
// SPEC-15：配置草稿、画布和后端连接都能独立结束。单槽随本次框选、来源和分辨率失效。
let eyeSnapshot: {
  seq: number;
  backend: Backend;
  video: VideoState;
  frame?: PreviewFrame;
} | undefined;
let deviceRevision = 0;
let padClosedRevision = 0;
let seedConfigRequest: Promise<SeedConfig[]> | null = null;
let savesRequest: Promise<TrainerSaves> | null = null;
/** 当前存档提交的序号；换后端或新提交后，旧提交结束时不再改动只读状态。 */
let savesSaveSeq = 0;
// SPEC-15/18：试测由整个窗口共享，编辑卡可能在启动 IPC 返回前卸载。用对象身份区分连续两次试测。
let seedTest: { accepted: boolean; cancelled: boolean; stopping: boolean } | null = null;

export function getState() {
  return state;
}
export function setState(fn: (s: AppState) => Partial<AppState> | AppState) {
  const previous = state;
  const patch = fn(previous);
  state = { ...previous, ...patch };
  if (eyeSnapshot && (state.framing?.seq !== eyeSnapshot.seq || !sameVideo(eyeSnapshot.video, state.devices.video))) {
    releaseEyeSnapshot(eyeSnapshot.seq);
  }
  // 同步读和画布共用一次提交。只更新帧时跳过其他选择器，换源、清帧、会话重置仍按完整快照通知。
  if (!Object.hasOwn(patch, 'frame') || Object.keys(patch).length !== 1) {
    for (const l of listeners) l();
  }
  if (state.frame !== previous.frame) {
    for (const l of frameListeners) l();
  }
}
function subscribe(l: Listener) {
  listeners.add(l);
  return () => listeners.delete(l);
}

function subscribeFrame(listener: Listener) {
  frameListeners.add(listener);
  return () => frameListeners.delete(listener);
}
const readFrame = () => state.frame;
const skipFrame = () => null;
const skipSubscription = () => () => {};

/** 读取当前预览帧。停用的监看栏返回空帧，重新启用时直接读取最新快照。 */
export function usePreviewFrame(enabled = true) {
  const read = enabled ? readFrame : skipFrame;
  return useSyncExternalStore(enabled ? subscribeFrame : skipSubscription, read, read);
}

export function useStore<T>(sel: (s: AppState) => T, eq: (a: T, b: T) => boolean = Object.is): T {
  const last = useRef<{ v: T } | null>(null);
  const get = useCallback(() => {
    const v = sel(state);
    if (last.current && eq(last.current.v, v)) return last.current.v;
    last.current = { v };
    return v;
  }, [sel, eq]);
  return useSyncExternalStore(subscribe, get, get);
}
export const shallow = <T extends object>(a: T, b: T) => {
  if (a === b) return true;
  const ka = Object.keys(a) as Array<keyof T>;
  if (ka.length !== Object.keys(b).length) return false;
  return ka.every((k) => Object.is(a[k], b[k]));
};

export function api(): Backend {
  if (!backend) throw new Error('backend not connected');
  return backend;
}

export async function refreshDevices(captureApi?: VideoState['api']) {
  const revision = deviceRevision;
  const devices = await api().request('devices.list', { api: captureApi });
  if (deviceRevision === revision) setState((s) => updateDevices(s, devices));
  return devices;
}

export async function syncControllerKeyboard(enabled?: boolean | 'toggle') {
  const source = api();
  const previous = state.controllerKeyboard;
  const keyboard = enabled === undefined
    ? await source.request('controller.getKeyboard', {})
    : enabled === 'toggle'
      ? await source.request('controller.toggleKeyboard', {})
      : await source.request('controller.setKeyboard', { enabled });
  // A takeover broadcast can arrive before an earlier IPC reply.
  if (backend === source && state.controllerKeyboard === previous) {
    setState(() => ({ controllerKeyboard: keyboard }));
  }
}

export function takeRecordedLines() {
  const lines = state.recorded;
  if (lines.length) setState(() => ({ recorded: [] }));
  return lines;
}

// ───────────────────────── 动作 ─────────────────────────
export function toast(text: string, tone: Toast['tone'] = 'info', ms = 3600) {
  const id = toastId++;
  setState((s) => ({ toasts: [...s.toasts, { id, tone, text }].slice(-4) }));
  setTimeout(() => setState((s) => ({ toasts: s.toasts.filter((t) => t.id !== id) })), ms);
}

export function navigate(page: Page, params?: Record<string, any>) {
  const leaving = page !== state.nav.page;
  if (leaving && state.seedEdit) {
    stopSeedTest();
    void api().request('config.previewRoi', { clear: true }).catch(() => {});
  }
  setState((s) => ({ nav: { page, params, seq: navSeq++ }, ui: { ...s.ui, popover: null }, framing: leaving ? null : s.framing, seedEdit: leaving ? null : s.seedEdit }));
}

export function setUi(patch: Partial<AppState['ui']>) {
  setState((s) => ({ ui: { ...s.ui, ...patch } }));
}

export function controllerOccupied(s: AppState) {
  return (s.task !== null && s.task.status !== 'stopped')
    || ['running', 'paused', 'pausing', 'stopping'].includes(s.script.status)
    || !!s.devices.easycon.busyBy;
}

/** 火红叶绿正在生成工程或交接（后端准备期，或本窗口刚发出启动请求）。 */
export function frlgPreparing(s: AppState) {
  return s.frlgStarting || s.activity.blockers.some((item) => item.kind === 'script' && item.stage === 'preparing');
}

/** 控制器被占用或火红叶绿正在准备时不能切换游戏，否则会卸载唯一的停止入口（FR-34）。 */
export function gameSwitchLocked(s: AppState) {
  return controllerOccupied(s) || frlgPreparing(s);
}

export function closeVirtualPad() {
  if (!state.ui.pad) return;
  setUi({ pad: false });
  void api().request('controller.closeGamepad', {}).catch((err: unknown) => toast(errorText(err), 'error'));
}

async function showVirtualPad(enable: boolean) {
  const source = api();
  if (tauriPadBackend === source) {
    // Tauri 由原生钩子接管映射键，主窗直接提交开窗意图。
    const previous = state.controllerKeyboard;
    const closedRevision = padClosedRevision;
    const result = await source.request('controller.openGamepad', { enableKeyboard: enable });
    if (!result.open) throw new Error('未能打开手柄窗口。');
    // 用户可在浮窗刚显示时按 Esc；关闭事件优先于此前发出的开窗回执。
    if (tauriPadBackend === source && padClosedRevision === closedRevision) {
      setState(s => ({ ui: { ...s.ui, pad: true },
        // 开窗期间可能收到任务接管广播，以较新的状态为准。
        controllerKeyboard: s.controllerKeyboard === previous ? result.keyboard ?? previous : s.controllerKeyboard,
      }));
    }
    return;
  }
  // Electron 和网页样例的开窗回执不包含接管结果，沿用它们的两步协议。
  const wasOpen = state.ui.pad;
  if (state.devices.easycon.status !== 'connected') {
    if (enable) setUi({ pad: true });
    return;
  }
  let opened = false;
  try {
    const result = await source.request('controller.openGamepad', {});
    if (!result.open) throw new Error('未能打开手柄窗口。');
    opened = true;
    if (backend !== source) return;
    const keyboard = result.keyboard ?? state.controllerKeyboard;
    if (enable && state.devices.easycon.status === 'connected' && !controllerOccupied(state)
      && keyboard?.available !== false && !keyboard?.enabled) {
      await syncControllerKeyboard(true);
    }
    if (backend === source) setUi({ pad: true });
  } catch (error) {
    if (backend !== source) return;
    setUi({ pad: wasOpen });
    if (opened && !wasOpen) await source.request('controller.closeGamepad', {}).catch(() => {});
    throw error;
  }
}

export function openVirtualPad() {
  return showVirtualPad(true).catch((err: unknown) => toast(errorText(err), 'error'));
}

// 自动显示仅创建窗口，保留原有键盘接管状态。
export function showRecordingPad() {
  return showVirtualPad(false);
}

export function toggleVirtualPad() {
  if (state.ui.pad) closeVirtualPad();
  else openVirtualPad();
}

export function handleVirtualPadShortcut(event: KeyboardEvent) {
  const { ui, framing } = state;
  if (event.key !== 'Escape' || !ui.pad || event.altKey || event.metaKey || event.shiftKey || event.isComposing) return false;
  if (event.ctrlKey) {
    event.preventDefault();
    if (!event.repeat) closeVirtualPad();
    return true;
  }
  if (ui.modal || ui.popover || framing || event.defaultPrevented) return false;
  event.preventDefault();
  if (!event.repeat && state.devices.easycon.status === 'connected' && !controllerOccupied(state) && state.controllerKeyboard?.available) {
    void syncControllerKeyboard('toggle').catch((err: unknown) => toast(errorText(err), 'error'));
  }
  return true;
}

/** 保存界面偏好并同步到前端 store；保存成功返回 `true`，失败弹出提示并返回 `false`。 */
export async function savePreferences(patch: Partial<Preferences>): Promise<boolean> {
  try {
    const preferences = await api().request('prefs.save', patch);
    setState(() => ({ preferences }));
    return true;
  } catch (err) {
    toast(err instanceof Error ? err.message : String(err), 'error');
    return false;
  }
}

export function openLog(ctx?: AppState['ui']['logContext']) {
  setState((s) => ({ ui: { ...s.ui, modal: 'log', logContext: ctx, popover: null }, unseenWarn: 0 }));
}

/** 处理“去补齐”，itemId 为可选的预检项标识，决定打开哪个配置槽。 */
export function requestFix(action: FixAction, itemId?: string) {
  if (action.kind === 'connectVideo') return setUi({ popover: 'video' });
  if (action.kind === 'connectEasyCon') return setUi({ popover: 'easycon' });
  if (action.kind === 'openOcr') return navigate('ocr', { region: action.region });
  // SPEC-03: 过场预检项打开自己的编辑卡，避免保存回执写入普通测种槽。
  if (action.kind === 'editSeedConfig') return beginSeedEdit('edit', action.configId,
    itemId === 'transitionConfig' ? 'hunt.transition' : `${state.nav.page}.seed`);
  setState(() => ({ fixRequest: { action, seq: fixSeq++ } }));
}
export function clearFix() {
  setState(() => ({ fixRequest: null }));
}

// ───────────── 玩家存档：BDSP 页面共用 ─────────────
/** 读取存档列表。并发调用共用一次请求，失败时记录原因供页面提示重试。 */
export function refreshSaves() {
  if (savesRequest) return savesRequest;
  const from = api();
  const pending: Promise<TrainerSaves> = from.request('saves.get', {}).then((saves) => {
    if (backend === from) setState(() => ({ saves, savesError: '' }));
    return saves;
  }, (error: unknown) => {
    if (backend === from) setState(() => ({ savesError: errorText(error) }));
    throw error;
  }).finally(() => { if (savesRequest === pending) savesRequest = null; });
  savesRequest = pending;
  return pending;
}
/** 提交整份存档列表。后端校验通过才替换，失败时保留原列表并抛出原因。 */
export async function saveSaves(next: TrainerSaves) {
  if (state.savesBusy) throw new Error('上一次存档修改还在保存，请稍候再试。');
  const from = api();
  const seq = ++savesSaveSeq;
  setState(() => ({ savesBusy: true }));
  try {
    const saves = await from.request('saves.save', { saves: next });
    if (backend === from) setState(() => ({ saves, savesError: '' }));
    return saves;
  } finally {
    if (seq === savesSaveSeq) setState(() => ({ savesBusy: false }));
  }
}

// ───────────── Seed 配置：共享列表、编辑草稿、眼睛画布 ─────────────
export function refreshSeedConfigs() {
  seedConfigRequest ??= api().request('config.listSeed', {}).then((list) => {
    setState(() => ({ seedConfigs: list }));
    return list;
  }).finally(() => { seedConfigRequest = null; });
  return seedConfigRequest;
}

function copyName(id: string, list: SeedConfig[]) {
  const stem = id.replace(/\.json$/i, '').replace(/_copy\d*$/, '');
  for (let i = 1; ; i++) {
    const n = `${stem}_copy${i === 1 ? '' : i}.json`;
    if (!list.some((c) => c.id === n)) return n;
  }
}

/** 打开配置编辑。新增时以 baseId 的当前值为起点。 */
export async function beginSeedEdit(mode: 'create' | 'edit', baseId: string, scope?: string) {
  const list = state.seedConfigs.length ? state.seedConfigs : await refreshSeedConfigs();
  const base = list.find((c) => c.id === baseId);
  if (!base) return toast(`找不到配置 ${baseId}`, 'error');
  if (mode === 'create' && base.locked?.length) return toast('御三家专用配置不能作为新配置的起点', 'warn');
  const cfg: SeedConfig = structuredClone(base);
  if (mode === 'create') {
    cfg.id = copyName(base.id, list);
    cfg.usedBy = [];
  }
  setState((s) => ({ seedEdit: { mode, baseId, cfg, template: null, page: s.nav.page, scope: scope ?? `${s.nav.page}.seed` }, framing: null }));
}
export function updateSeedEdit(patch: Partial<SeedConfig>) {
  setState((s) => ({ seedEdit: s.seedEdit && { ...s.seedEdit, cfg: { ...s.seedEdit.cfg, ...patch } } }));
}

/** 用已保存的配置开始试测。过场校正使用最近成功的 Seed，启动失败释放本次标记并向编辑器抛出原因。 */
export async function startSeedTest(config: SeedConfig) {
  const recent = state.lastSuccessfulSeed;
  if (seedTest || state.capture || (config.kind === 'transition' && !recent)) return;
  const test = { accepted: false, cancelled: false, stopping: false };
  seedTest = test;
  try {
    if (config.kind === 'transition' && recent) {
      await api().request('capture.correct', { configId: config.id, seed0: recent.seed0, seed1: recent.seed1, test: true });
    } else {
      await api().request('capture.start', { configId: config.id, mode: config.kind === 'tid' ? 'tid' : 'seed', test: true });
    }
  } catch (error) {
    if (seedTest === test) seedTest = null;
    throw error;
  }
  // SPEC-18：进度与终态可能早于启动回执。已结束的试测不能补发停止，避免误停刚开始的手动测种。
  if (seedTest !== test) return;
  test.accepted = true;
  if (test.cancelled) stopSeedTest();
}

/** 取消准备中或正在采样的配置试测。停止失败显示宿主错误，保留再次停止入口。 */
export function stopSeedTest() {
  if (!backend || (state.capture && !state.capture.test) || (!seedTest && !state.capture?.test)) return;
  // SPEC-15/18：切子页、取消草稿和卸载可能连续触发。等首个试测进度或受理回执再停，避免向空槽发送停止。
  const test = seedTest ??= { accepted: true, cancelled: false, stopping: false };
  test.cancelled = true;
  if (test.stopping || (!test.accepted && !state.capture?.test)) return;
  test.stopping = true;
  void backend.request('capture.stop', { test: true }).catch((error: unknown) => {
    if (seedTest !== test) return;
    test.stopping = false;
    test.cancelled = false;
    toast(errorText(error), 'error');
  });
}

/** 仅隐藏原槽的编辑卡。停止其试测并撤下草稿预览，保留未保存的模板和参数，失败时提示宿主原因。 */
export function hideSeedEditor({ scope, baseId }: SeedEdit) {
  stopSeedTest();
  // SPEC-03/15：画布或另一张编辑卡正在预览时不覆盖它。放弃、跨页与保存各自负责清空草稿。
  if (state.framing || state.seedEdit?.scope !== scope || state.seedEdit.baseId !== baseId) return;
  void backend?.request('config.previewRoi', { clear: true, keepDrafts: true }).catch((error: unknown) => toast(errorText(error), 'error'));
}

export function cancelSeedEdit() {
  stopSeedTest();
  setState(() => ({ seedEdit: null, framing: null }));
  api().request('config.previewRoi', { clear: true }).catch(() => {});
}
/** 提交草稿；返回保存后的配置 id */
export async function saveSeedEdit(): Promise<string | null> {
  const e = state.seedEdit;
  if (!e) return null;
  const saved = await api().request('config.saveSeed', {
    config: e.cfg,
    mode: e.mode === 'create' ? 'create' : 'update',
    templateDraftId: e.template?.draftId,
    copyTemplateFrom: e.mode === 'create' ? e.baseId : undefined,
  });
  setState((s) => ({
    seedConfigs: s.seedConfigs.some((config) => config.id === saved.id)
      ? s.seedConfigs.map((config) => config.id === saved.id ? saved : config)
      : [...s.seedConfigs, saved],
    seedEdit: s.seedEdit === e ? null : s.seedEdit,
    framing: s.seedEdit === e ? null : s.framing,
    // SPEC-03/15：旧草稿的保存仍更新共享列表。再次打开相同选择器后不能替新草稿选中旧文件。
    seedSaved: s.seedEdit === e ? { scope: e.scope, baseId: e.baseId, id: saved.id, seq: Date.now() } : s.seedSaved,
  }));
  if (!state.seedEdit) api().request('config.previewRoi', { clear: true }).catch(() => {});
  return saved.id;
}

/** 从配置编辑进入右侧视频源框选模式，点击瞬间抓拍静帧 */
export function openEyeCanvas(mode: 'roi' | 'template') {
  const e = state.seedEdit;
  if (!e) return;
  const locked = !!e.cfg.locked?.includes('template');
  const roi = e.cfg.roi;
  const size = e.template?.rect ?? (e.cfg.templateSize ? { x: 0, y: 0, ...e.cfg.templateSize } : { x: 0, y: 0, w: 120, h: 50 });
  const at = state.overlay.matchAt;
  const tplRect: Rect = e.template?.rect ?? (at ? { ...at } : { x: Math.round(roi.x + (roi.w - size.w) / 2), y: Math.round(roi.y + (roi.h - size.h) / 2), w: size.w, h: size.h });
  setState((s) => ({
    framing: {
      kind: 'eye',
      mode: locked ? 'roi' : mode,
      configId: e.cfg.id,
      previewId: e.mode === 'create' ? e.baseId : e.cfg.id,
      roi: { ...roi },
      threshold: e.cfg.threshold,
      tplRect,
      template: null,
      prevTemplate: e.template,
      touched: { roi: false, template: false, threshold: false },
      from: s.nav.page,
      scope: e.scope,
      locked,
      seq: framingSeq++,
    },
  }));
}
export function patchFraming(p: Partial<Framing>) {
  setState((s) => ({ framing: s.framing && { ...s.framing, ...p } }));
}

function sameVideo(before: VideoState, video: VideoState) {
  // 同一 sourceId 内 WGC 允许变更原图尺寸，快照身份仍由来源代数和响应帧元数据确定。
  return video.status === 'connected' && before.sourceId === video.sourceId;
}

function releaseSnapshot(source: Backend, frame: PreviewFrame) {
  const { snapshotId, frameId, sourceId } = frame;
  if (!snapshotId && (!sourceId || frameId === undefined)) throw new Error('抓拍回执缺少快照身份');
  const payload = snapshotId
    ? { snapshotId, frameId, sourceId }
    : { frameId, sourceId };
  void source.request('devices.releaseSnapshot', payload)
    .catch(error => toast(`无法释放眼睛快照：${errorText(error)}`, 'error'));
}

/** 卸载与关窗可先后发生。仅当前画布的第一次清理会向原连接归还快照。 */
export function releaseEyeSnapshot(seq: number) {
  if (eyeSnapshot?.seq !== seq) return;
  const { backend, frame } = eyeSnapshot;
  eyeSnapshot = undefined;
  if (frame) releaseSnapshot(backend, frame);
}

export function ownsEyeSnapshot(frame: PreviewFrame) {
  return eyeSnapshot?.frame === frame;
}

/** SPEC-15：每次抓拍用独立对象区分回执。重拍成功由网关替换旧槽，失败保留有效旧图。 */
export async function captureEyeSnapshot(seq: number) {
  const video = state.devices.video;
  if (state.framing?.seq !== seq || video.status !== 'connected') return null;
  const owner = { seq, backend: api(), video, frame: eyeSnapshot?.frame };
  eyeSnapshot = owner;
  const frame = await owner.backend.request('devices.captureSnapshot', { sourceId: video.sourceId });
  if (eyeSnapshot !== owner) {
    // F1：每个回执携带自己的 snapshotId，换画布后也必须只归还该回执对应的单槽。
    releaseSnapshot(owner.backend, frame);
    return null;
  }
  owner.frame = frame;
  if (frame.sourceId !== video.sourceId) {
    releaseEyeSnapshot(seq);
    return null;
  }
  return frame;
}

/** 应用并返回：把框选结果写入配置草稿 */
export function applyEyeCanvas() {
  const f = state.framing;
  const e = state.seedEdit;
  if (!f || !e) return setState(() => ({ framing: null }));
  setState(() => ({
    framing: null,
    seedEdit: { ...e, cfg: { ...e.cfg, roi: f.roi, threshold: f.threshold, ...(f.template ? { templateSize: { w: f.template.rect.w, h: f.template.rect.h } } : {}) }, template: f.template ?? e.template },
  }));
  const parts = [f.touched.roi && `ROI ${f.roi.w}×${f.roi.h}`, f.template && `眼睛模板 ${f.template.rect.w}×${f.template.rect.h}`, f.touched.threshold && `阈值 ${f.threshold.toFixed(2)}`].filter(Boolean);
  toast(parts.length ? `已写入草稿：${parts.join('、')}。点「保存配置」后生效` : '未做修改', parts.length ? 'good' : 'info', 3000);
}
/** 取消或 Esc：回到监视状态，草稿保持进入框选前的样子 */
export function cancelEyeCanvas() {
  setState(() => ({ framing: null }));
}
/** 关闭画布（兼容旧调用） */
export function closeFraming() {
  cancelEyeCanvas();
}

export function preflightItems(result: PreflightResult, requestId: string, configRevision: number): PreflightItem[] | undefined {
  if (Array.isArray(result)) return result;
  if (result.requestId === requestId && result.configRevision === configRevision) return result.items;
}

export function taskStopping(task: TaskView) {
  return task.status === 'cancelling' || task.status === 'releasing';
}

// SPEC-LOCK：点击停止只锁住按钮。后端尚未确认时，仍须接收正在执行的那一轮的进度。
function acceptsRunProgress(t: TaskView) {
  return t.status === 'running' || t.pendingStop?.resume === 'running';
}

/** 请求停止当前任务并记录点击时刻（毫秒）。发送失败时按最新后端事件恢复，已确认停机或换代则忽略。 */
export async function stopTask() {
  const t = state.task;
  if (!t || (t.status !== 'running' && t.status !== 'preparing')) return;
  const pendingStop = { request: Symbol(), resume: t.status };
  setState(() => ({ task: { ...t, status: 'cancelling', pendingStop, stopRequestedAt: Date.now() } }));
  try {
    await api().request('task.stop', { runId: t.runId });
  } catch (e) {
    // SPEC-LOCK：新会话可能复用 runId，旧请求失败不能撤销新任务的停止或覆盖停机报告。
    const current = state.task;
    if (current?.pendingStop?.request !== pendingStop.request) return;
    const status = current.pendingStop.resume;
    setState(() => ({ task: { ...current, status, stopRequestedAt: undefined, pendingStop: undefined } }));
    toast('停止请求失败：' + errorText(e), 'error');
  }
}

export function dismissTask() {
  setState(() => ({ task: null }));
}

// ───────────────────────── 事件归约 ─────────────────────────
function updateDevices(s: AppState, devices: Devices): Partial<AppState> {
  const { video, easycon } = devices;
  const prior = s.devices.video;
  const newVideo = video.status !== 'connected' || video.device !== prior.device || video.api !== prior.api
    || (video.sourceId !== undefined && video.sourceId !== s.frame?.sourceId);
  return {
    devices,
    ...(easycon.status === 'connected' ? {} : { controllerOutput: null }),
    ...(newVideo ? { frame: null, overlay: {} } : {}),
    ...(easycon.status === 'connected' || !s.ui.pad ? {} : { ui: { ...s.ui, pad: false } }),
  };
}

// SPEC-LOOP：归档和广播分两步完成，迟到的时间轴、行表和换轮事件不能把已清理的记录带回来。
function roundCleared(task: TaskView, round: number) {
  return round === task.historyClearedRound || (task.historyClearedThrough !== undefined && round <= task.historyClearedThrough);
}

function reduce(s: AppState, e: BackendEvent): Partial<AppState> {
  switch (e.type) {
    case 'sync.reset':
      deviceRevision++;
      padClosedRevision++;
      return {
        ...initial, nav: s.nav, toasts: s.toasts, huntDraft: s.huntDraft,
        ui: { ...s.ui, pad: false }, recordsRevision: s.recordsRevision + 1,
        recordedSeq: s.recordedSeq + 1, logSettings: undefined,
      };
    case 'log.reset':
      return { logs: e.entries.slice(-LOG_LIMIT), unseenWarn: 0 };
    case 'hello':
      return { connected: true, sample: e.sample, version: e.version, runtimeError: e.runtimeError };
    case 'devices':
    case 'device.status':
      deviceRevision++;
      return updateDevices(s, e.devices);
    case 'prefs.changed':
      return { preferences: e.preferences };
    case 'controller.keyboard':
      return { controllerKeyboard: e.state };
    case 'controller.gamepadClosed':
      padClosedRevision++;
      return s.ui.pad ? { ui: { ...s.ui, pad: false } } : {};
    case 'controller.output':
      return { controllerOutput: { buttons: e.buttons, sticks: e.sticks } };
    case 'app.updateStatus':
      return { updateStatus: e.status };
    case 'app.activity':
      return { activity: e.activity };
    case 'logs.settings':
      return { logSettings: e.settings };
    case 'frame.clear':
      return { frame: null, overlay: {} };
    case 'frame':
      if (s.devices.video.sourceId && e.frame.sourceId !== s.devices.video.sourceId) return {};
      return { frame: e.frame };
    case 'overlay':
      return { overlay: e.overlay };
    case 'log': {
      const logs = appendLog(s.logs, e.entry);
      const warn = e.entry.level === 'warn' || e.entry.level === 'error';
      return { logs, unseenWarn: warn && s.ui.modal !== 'log' ? s.unseenWarn + 1 : s.unseenWarn };
    }
    case 'preflight':
      return { preflight: { ...s.preflight, [e.task === 'starter' ? 'hunt' : e.task]: e.items } };
    case 'run.preparing':
    case 'run.started':
      if (s.task?.runId === e.runId && (taskStopping(s.task) || s.task.status === 'stopped')) {
        // SPEC-LOCK、SPEC-LOOP：取消准备与真实开跑可能交错。只更新失败后应恢复的状态，保持停止中，保留已到的轮次和进度。
        const t = s.task;
        if (e.type !== 'run.started' || t.pendingStop?.resume !== 'preparing') return {};
        return { task: { ...t, pendingStop: { ...t.pendingStop, resume: 'running' }, startedAt: e.startedAt, round: Math.max(1, t.round) } };
      }
      return {
        // SPEC-09: 新任务按本次配置起步，不能带入上一次运行的旧估算。
        delayEstimate: s.task?.runId === e.runId ? s.delayEstimate : null,
        task: {
          // SPEC-09：同一次准备转为运行时保留早到的批量更新，新任务从空缓存开始。
          pendingDelayEstimates: s.task?.runId === e.runId ? s.task.pendingDelayEstimates : undefined,
          runId: e.runId, kind: e.kind, startPoint: e.startPoint, loop: e.loop, startedAt: e.startedAt, status: e.type === 'run.preparing' ? 'preparing' : 'running',
          round: e.type === 'run.preparing' ? 0 : 1, phase: 'idle', phaseLabel: '准备中', phaseSince: Date.now(), timeline: [], history: [],
        },
      };
    case 'round.started': {
      const t = s.task;
      if (!t || t.runId !== e.summary.runId) return {};
      const previous = t.summary;
      const archivePrevious = previous && previous.round !== e.summary.round && !roundCleared(t, previous.round);
      const history = archivePrevious ? [...t.history.filter((h) => h.round !== previous.round), previous] : t.history;
      // SPEC-09：新一轮只切掉冻结时已纳入的旧估算，保留冻结之后、摘要之前
      // 已送达的新值。同轮重复摘要不清除；旧版无修订号时维持原行为。
      const newRound = previous?.round !== e.summary.round;
      const { species, delayRevision } = e.summary.frozen;
      const estimate = t.pendingDelayEstimates?.[species] ?? s.delayEstimate;
      const newer = delayRevision !== undefined && estimate?.delayRevision !== undefined && estimate.delayRevision > delayRevision;
      return {
        ...(newRound && { delayEstimate: newer ? estimate : null }),
        task: { ...t, pendingDelayEstimates: undefined, round: e.summary.round, summary: e.summary, timeline: [], locked: undefined, searchSnapshot: undefined, researched: false, progress: undefined, capture: undefined, naming: undefined, tidMatches: undefined, history },
      };
    }
    case 'round.updated': {
      const t = s.task;
      if (!t || t.runId !== e.summary.runId) return {};
      if (t.summary?.round === e.summary.round) return { task: { ...t, summary: e.summary } };
      return { task: { ...t, history: t.history.map((h) => (h.round === e.summary.round ? e.summary : h)) } };
    }
    case 'records.cleared': {
      const recordsRevision = s.recordsRevision + 1;
      const task = s.task;
      if (!task || (e.runId && e.runId !== task.runId) || (e.throughRound === undefined && e.round === undefined)) return { recordsRevision };
      // SPEC-24/SPEC-LOOP：账本只会删除已结束的轮次。清理可能先于停机回执，按实际删除范围卸载行表，保留取名结果和报告。
      const deleted = (round: number) => round === e.round || (e.throughRound !== undefined && round <= e.throughRound);
      return { recordsRevision, task: { ...task,
        ...(e.throughRound !== undefined && { historyClearedThrough: Math.max(e.throughRound, task.historyClearedThrough ?? 0) }),
        ...(e.round === task.round && { historyClearedRound: task.round }),
        ...(task.kind === 'tid' && deleted(task.round) && { tidMatches: undefined }),
        history: task.history.filter((summary) => !deleted(summary.round)),
        timeline: task.timeline.filter((entry) => !deleted(entry.round)),
      } };
    }
    case 'phase': {
      const t = s.task;
      if (!t || t.runId !== e.runId) return {};
      // 仅同眨眼阶段重复刷新 phase 时保留进度；跨阶段切换立即清空，防止旧眨次串位到下一阶段。
      return { task: { ...t, phase: e.phase, phaseLabel: e.label, attempt: e.attempt, of: e.of, phaseSince: Date.now(), capture: e.phase === t.phase && isBlinkPhase(e.phase) ? t.capture : undefined } };
    }
    case 'progress': {
      const t = s.task;
      if (!t || t.runId !== e.progress.runId || t.round !== e.progress.round || !acceptsRunProgress(t)) return {};
      const prev = t.progress;
      const waitStartAdv = prev && prev.round === e.progress.round && prev.targetAdv === e.progress.targetAdv ? prev.waitStartAdv : e.progress.currentAdv;
      // SPEC-03/14：保留快照和增量的原始采样时刻与 Adv，收件后用本页单调时间插值。
      return { task: { ...t, progress: { ...e.progress, receivedAt: Date.now(), receivedMonoMs: performance.now(), waitStartAdv } } };
    }
    case 'progress.clear': {
      const t = s.task;
      if (!t || (e.runId !== '*' && t.runId !== e.runId)) return {};
      return { task: { ...t, progress: undefined } };
    }
    case 'timeline': {
      const t = s.task;
      if (!t || t.runId !== e.item.runId || t.round !== e.item.round || roundCleared(t, e.item.round)) return {};
      return { task: { ...t, timeline: [...t.timeline, e.item] } };
    }
    case 'search.snapshot': {
      const t = s.task;
      const snapshot = e.snapshot;
      if (!t || t.runId !== snapshot.runId || t.round !== snapshot.round) return {};
      const changedSnapshot = t.searchSnapshot?.snapshotId !== snapshot.snapshotId;
      return { task: { ...t, searchSnapshot: snapshot, ...(changedSnapshot && { locked: undefined, researched: false }) } };
    }
    case 'target.cleared': {
      const t = s.task;
      if (!t || t.runId !== e.runId || t.round !== e.round) return {};
      return { task: { ...t, locked: undefined, researched: false, progress: undefined,
        summary: t.summary && { ...t.summary, lockedAdv: undefined } } };
    }
    case 'target.locked': {
      const t = s.task;
      if (!t || t.runId !== e.runId) return {};
      if (t.round !== e.round || (e.snapshotId && e.snapshotId !== t.searchSnapshot?.snapshotId)) return {};
      return { task: { ...t, locked: e.candidate, researched: e.researched } };
    }
    case 'naming.result': {
      const t = s.task;
      if (!t || t.runId !== e.result.runId || t.round !== e.result.round || t.status === 'stopped') return {};
      return { task: { ...t, naming: e.result } };
    }
    case 'tid.rows': {
      const t = s.task;
      if (!t || t.runId !== e.runId || t.round !== e.round || t.status === 'stopped' || roundCleared(t, e.round)) return {};
      return { task: { ...t, tidMatches: e.matches } };
    }
    case 'run.releasing':
    case 'run.stopping': {
      const t = s.task;
      if (!t || t.runId !== e.runId || t.status === 'stopped') return {};
      // SPEC-LOCK：任一停机回执都会使本地请求失效，此后不再接收倒计时和眨眼进度。
      const releasing = e.type === 'run.releasing' || t.status === 'releasing' || acceptsRunProgress(t);
      return { task: { ...t, status: releasing ? 'releasing' : 'cancelling', pendingStop: undefined, stopRequestedAt: t.stopRequestedAt ?? Date.now() } };
    }
    case 'run.stopped': {
      const t = s.task;
      // SPEC-06: 准备阶段（第 0 轮）可能没有本地任务，设备故障也必须全局显示。
      const fault = e.report.code === 'deviceLost' ? { deviceFault: e.report } : {};
      if (!t || t.runId !== e.report.runId) return fault;
      return { ...fault, task: { ...t, status: 'stopped', pendingStop: undefined, report: e.report, progress: undefined, phase: 'idle' } };
    }
    case 'capture.progress': {
      const capture = { done: e.done, total: e.total, mode: e.mode, test: e.test };
      const t = s.task;
      if (e.runId !== undefined) {
        if (!t || !acceptsRunProgress(t) || e.runId !== t.runId || e.round !== t.round) return {};
        return { task: { ...t, capture } };
      }
      if (s.sample && t && acceptsRunProgress(t) && isBlinkPhase(t.phase)) return { task: { ...t, capture } };
      return { capture, ...(s.capture ? {} : { captureWarning: null }) };
    }
    case 'capture.warning':
      // SPEC-18: 保活失败只告警，继续采样，原文也由后端写入日志。
      return { captureWarning: e };
    case 'capture.lastSuccessfulSeed':
      // SPEC-15: 自动流程和试测回填共用结果，但不会改动手动走表锚点。
      return { lastSuccessfulSeed: e.lastSuccessfulSeed };
    case 'capture.result': {
      const result = { ...e, at: Date.now() };
      if (e.test) return { captureTestResult: result, capture: null };
      const accepted = e.ok && e.seed0 && e.seed1 && e.mode && e.measuredAt !== undefined
        ? { mode: e.mode, seed0: e.seed0, seed1: e.seed1, adv: e.adv ?? 0, measuredAt: e.measuredAt }
        : null;
      return { captureResult: result, capture: null, ...(accepted ? { acceptedCapture: accepted } : {}) };
    }
    case 'capture.live':
      return { captureLive: e };
    case 'script.state':
      return { script: e.state };
    case 'script.recorded':
      return { recorded: [...s.recorded, ...e.lines], recordedSeq: s.recordedSeq + 1 };
    case 'static.progress':
      return { staticProgress: { ...s.staticProgress, [e.jobId]: e } };
    case 'delay.estimate': {
      // SPEC-08/09: 另一窗口更新不同样本桶时，保留当前轮已经收到的下轮估算。旧事件沿用任务模式。
      const task = s.task;
      if (!task || task.kind === 'tid') return {};
      const starter = task.kind === 'starter';
      const species = task.summary?.frozen.species;
      if ((e.starter ?? starter) !== starter || (species != null && e.species !== species)) return {};
      // SPEC-09：同一提交修订内仍允许接收新的描述，旧修订不能在冻结或新估算后倒灌。
      const frozen = task.summary?.frozen.delayRevision;
      const previous = task.pendingDelayEstimates?.[e.species] ?? s.delayEstimate;
      const seen = previous?.species === e.species && previous.starter === starter ? previous.delayRevision : undefined;
      if (e.delayRevision !== undefined &&
          ((frozen !== undefined && e.delayRevision <= frozen) || (seen !== undefined && e.delayRevision < seen))) return {};
      const estimate = { species: e.species, starter, nextEstimate: e.nextEstimate, reason: e.reason, delayRevision: e.delayRevision };
      // SPEC-09：首轮摘要前无法判断当前物种，另一物种的广播不能挤掉它的更新。
      if (!task.summary) return { task: { ...task, pendingDelayEstimates: { ...task.pendingDelayEstimates, [e.species]: estimate } } };
      return { delayEstimate: estimate };
    }
    case 'notice':
      setTimeout(() => toast(e.text, e.tone));
      return {};
  }
  return {};
}

/** SPEC-15: 窗口挂载时补齐已保存的 Seed 与实时锚点；快照不能盖过请求期间的新事件。 */
export async function refreshCaptureState(active: () => boolean) {
  const before = getState();
  const { accepted, lastSuccessfulSeed } = await api().request('capture.state', {});
  if (!active()) return;
  setState((s) => ({
    ...(accepted && s.acceptedCapture === before.acceptedCapture ? { acceptedCapture: accepted } : {}),
    ...(lastSuccessfulSeed && s.lastSuccessfulSeed === before.lastSuccessfulSeed ? { lastSuccessfulSeed } : {}),
  }));
}

export function connectBackend(b: Backend, { mainTauriWindow = false } = {}) {
  // SPEC-9C：同一宿主重连可以重新核对草稿；切换样例或换宿主不能把旧窗口的编辑带入另一份配置。
  if (backend !== b && state.huntDraft) setState(() => ({ huntDraft: null }));
  // SPEC-32：存档属于后端。换宿主或样例后重新读取，旧后端迟到的结果不再写入。
  if (backend !== b) {
    savesRequest = null;
    savesSaveSeq++;
    if (state.saves || state.savesError || state.savesBusy) setState(() => ({ saves: null, savesError: '', savesBusy: false }));
  }
  backend = b;
  tauriPadBackend = mainTauriWindow ? b : null;
  const stopBackend = b.subscribe((e) => {
    // SPEC-15/18：终态或会话重建让旧启动回执失效。若进度先抵达，立即兑现编辑器卸载时的取消请求。
    if (e.type === 'sync.reset' || (e.type === 'capture.result' && e.test)) seedTest = null;
    setState((s) => reduce(s, e));
    if (e.type === 'capture.progress' && e.test && seedTest?.cancelled) stopSeedTest();
  });
  return () => {
    stopBackend();
    if (eyeSnapshot?.backend === b) releaseEyeSnapshot(eyeSnapshot.seq);
    // 断开后清除全局后端引用，避免异步页面回调继续写入已卸载窗口。
    if (backend === b) { backend = null; seedTest = null; }
    if (tauriPadBackend === b) {
      tauriPadBackend = null;
      padClosedRevision++;
    }
  };
}

// ───────────────────────── 派生 ─────────────────────────
/** 只插值剩余毫秒，不推算 Adv。可显式传入当前 epoch 毫秒；无进度时返回 NaN。 */
export function etaNow(p: TaskView['progress'], now?: number) {
  if (!p) return NaN;
  // SPEC-03/14、对接契约 §3：先扣除采样到收件的耗时。调钟导致采样在未来时不能加长等待。
  const age = Math.max(0, p.receivedAt - p.at);
  // 收件后调系统时间不影响本次倒数。显式时间和旧视图沿用 epoch 毫秒。
  const elapsed = now === undefined && p.receivedMonoMs !== undefined
    ? performance.now() - p.receivedMonoMs : (now ?? Date.now()) - p.receivedAt;
  return Math.max(0, p.etaMs - age - Math.max(0, elapsed));
}

/** 距目标 Adv 的剩余毫秒，按 etaNow 的同一套收件时刻插值；后端未给出时返回 NaN。 */
export function targetEtaNow(p: TaskView['progress'], now?: number) {
  if (p?.targetEtaMs === undefined) return NaN;
  return etaNow({ ...p, etaMs: p.targetEtaMs }, now);
}

/**
 * 过了触发帧后撞闪脚本独占流程，后端不再采样。按最后一份进度在采样帧与目标 Adv 之间
 * 随剩余时间线性推算当前 Adv，结果落在 [采样帧, 目标] 内且随时间不减；缺 targetEtaMs 时原样返回采样帧。
 */
export function projectedAdv(p: NonNullable<TaskView['progress']>, now?: number) {
  const span = p.targetAdv - p.currentAdv;
  if (p.targetEtaMs === undefined || span <= 0) return p.currentAdv;
  if (!(p.targetEtaMs > 0)) return p.targetAdv;
  const left = Math.min(1, targetEtaNow(p, now) / p.targetEtaMs);
  return p.targetAdv - Math.ceil(span * left);
}

/** 定点已过触发帧、撞闪脚本或判闪在跑，且后端给出了距目标的预计时间。 */
export function pastTrigger(task: Pick<TaskView, 'phase' | 'progress'>) {
  return (task.phase === 'shiny' || task.phase === 'ocr') && task.progress?.targetEtaMs !== undefined;
}

/** 属于眨眼观测的自动流程阶段：捕获 Seed、校正推进和补救重测均会推送 capture.progress。 */
export function isBlinkPhase(phase?: Phase): boolean {
  return phase === 'capture' || phase === 'correction' || phase === 'reseed';
}

export function missingRequired(items: PreflightItem[]) {
  return items.filter((i) => i.required && i.status === 'missing');
}

// ───────────────────────── 眼睛按钮的 ROI 预览 ─────────────────────────

/** 选择器挂载或改选时登记当前页面的 Seed 配置。 */
export function setEyeSeed(scope: string, id: string) {
  if (state.eyeSeed?.scope === scope && state.eyeSeed.id === id) return;
  setState(() => ({ eyeSeed: { scope, id } }));
}

/** 选择器卸载时撤销登记；已被其他选择器接管时保持不变。 */
export function clearEyeSeed(scope: string) {
  if (state.eyeSeed?.scope === scope) setState(() => ({ eyeSeed: null }));
}

/**
 * 眼睛按钮在空闲时要预览的配置。返回 null 表示不由眼睛按钮发起预览：
 * 编辑卡（含临时隐藏）和框选画布自己管理预览，且切换配置会清掉它们的模板草稿；
 * 自动任务运行时由采集阶段推送实时匹配，其他阶段不额外占用识别计算。
 * 预览只用已保存的 ROI、阈值和模板，与正式采集一致（SPEC-15）。
 */
export function eyePreviewTarget(s: Pick<AppState, 'ui' | 'connected' | 'devices' | 'seedEdit' | 'framing' | 'task' | 'eyeSeed' | 'seedConfigs'>): { configId: string; roi: Rect; threshold: number } | null {
  if (s.ui.game !== 'bdsp') return null;
  if (!s.ui.eyeInfo || !s.connected || s.devices.video.status !== 'connected') return null;
  if (s.seedEdit || s.framing || s.task?.status === 'running' || !s.eyeSeed) return null;
  const cfg = s.seedConfigs.find((c) => c.id === s.eyeSeed!.id);
  return cfg ? { configId: cfg.id, roi: cfg.roi, threshold: cfg.threshold } : null;
}

/**
 * 在监看画面可见时按 eyePreviewTarget 请求或撤下 ROI 预览。目标变化先撤旧再发新；
 * 撤下时若编辑卡或画布已接管预览则不发清除，避免抹掉它们刚发出的草稿预览。
 */
export function useEyePreview(enabled: boolean) {
  const key = useStore((s) => {
    const target = enabled ? eyePreviewTarget(s) : null;
    return target ? JSON.stringify(target) : '';
  });
  useEffect(() => {
    if (!key) return;
    const from = backend;
    from?.request('config.previewRoi', JSON.parse(key)).catch((error: unknown) => toast(`眼睛识别预览失败：${errorText(error)}`, 'error'));
    return () => {
      if (backend !== from || state.seedEdit || state.framing) return;
      from?.request('config.previewRoi', { clear: true, keepDrafts: true }).catch(() => {});
    };
  }, [key]);
}
