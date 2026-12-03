import { useSyncExternalStore, useRef, useCallback } from 'react';
import type {
  Backend, BackendEvent, Candidate, Devices, FixAction, LogEntry, LoopMode, NamingResult, Phase, PreflightItem,
  PreviewFrame, Progress, Rect, RoundSummary, ScriptRunState, StartPoint, StopReport, TaskKind, TimelineItem, VideoOverlay,
} from './contract/types';

// ───────────────────────── 状态形状 ─────────────────────────
export type Page = 'hunt' | 'tid' | 'static' | 'capture' | 'iv' | 'script' | 'ocr' | 'records';
export interface Nav {
  page: Page;
  /** 页面参数（例如轮次记录要定位的运行/轮次/候选） */
  params?: Record<string, any>;
  /** 每次导航自增，页面据此响应“再次跳转到同一处” */
  seq: number;
}

export interface TaskView {
  runId: string;
  kind: TaskKind;
  startPoint: StartPoint;
  loop: LoopMode;
  startedAt: number;
  /** running：运行中；stopping：已请求停止，等待后端确认；stopped：已收到停止确认 */
  status: 'running' | 'stopping' | 'stopped';
  /** 用户点击停止后、后端回执前的本地标记 */
  stopRequestedAt?: number;
  round: number;
  phase: Phase;
  phaseLabel: string;
  attempt?: number;
  of?: number;
  phaseSince: number;
  progress?: Progress & { receivedAt: number; waitStartAdv: number };
  locked?: Candidate;
  researched?: boolean;
  summary?: RoundSummary;
  timeline: TimelineItem[];
  capture?: { done: number; total: number; mode: string };
  naming?: NamingResult;
  tidMatches?: number[];
  report?: StopReport;
  /** 已完成轮次的简要结果，用于显示最近几轮 */
  history: RoundSummary[];
}

export interface Framing {
  kind: 'seed';
  configId: string;
  roi: Rect;
  threshold: number;
  /** 打开框选前所在页面，关闭后返回 */
  from: Page;
  locked: boolean;
}

export interface Toast { id: number; tone: 'info' | 'warn' | 'error' | 'good'; text: string }

export interface AppState {
  connected: boolean;
  sample: boolean;
  version: string;
  devices: Devices;
  frame: PreviewFrame | null;
  overlay: VideoOverlay;
  logs: LogEntry[];
  unseenWarn: number;
  preflight: { hunt: PreflightItem[]; tid: PreflightItem[] };
  task: TaskView | null;
  delayEstimate: { species: number; nextEstimate: number; reason: string } | null;
  script: ScriptRunState;
  recordedSeq: number;
  recorded: string[];
  capture: { done: number; total: number; mode: string } | null;
  captureResult: { ok: boolean; message: string; seed0?: string; seed1?: string; seeds?: string[]; adv?: number; at: number } | null;
  staticProgress: Record<string, { scanned: number; range: number; matched: number; done: boolean; cancelled?: boolean }>;
  nav: Nav;
  framing: Framing | null;
  /** 需要“就地补齐”的配置项，页面据此打开对应控件并高亮 */
  fixRequest: { action: FixAction; seq: number } | null;
  ui: {
    videoOpen: boolean;
    popover: null | 'video' | 'easycon' | 'notify' | 'help' | 'sample' | 'beacon';
    modal: null | 'log' | 'update' | 'save' | 'scale' | 'guide' | 'keymap';
    logContext?: { runId?: string; round?: number; source?: string };
    pad: boolean;
    showBoxes: boolean;
  };
  toasts: Toast[];
  notify: { enabled: boolean; qq?: string };
  autoUpdate: boolean;
  uiScale: 'auto' | number;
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
  delayEstimate: null,
  script: { status: 'idle', recording: 'off' },
  recordedSeq: 0,
  recorded: [],
  capture: null,
  captureResult: null,
  staticProgress: {},
  nav: { page: 'hunt', seq: 0 },
  framing: null,
  fixRequest: null,
  ui: { videoOpen: false, popover: null, modal: null, pad: false, showBoxes: true },
  toasts: [],
  notify: { enabled: false },
  autoUpdate: true,
  uiScale: 'auto',
};

// ───────────────────────── Store ─────────────────────────
type Listener = () => void;
let state: AppState = initial;
const listeners = new Set<Listener>();
let backend: Backend | null = null;
let toastId = 1;
let navSeq = 1;
let fixSeq = 1;

export function getState() {
  return state;
}
export function setState(fn: (s: AppState) => Partial<AppState> | AppState) {
  state = { ...state, ...fn(state) };
  for (const l of listeners) l();
}
function subscribe(l: Listener) {
  listeners.add(l);
  return () => listeners.delete(l);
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

// ───────────────────────── 动作 ─────────────────────────
export function toast(text: string, tone: Toast['tone'] = 'info', ms = 3600) {
  const id = toastId++;
  setState((s) => ({ toasts: [...s.toasts, { id, tone, text }].slice(-4) }));
  setTimeout(() => setState((s) => ({ toasts: s.toasts.filter((t) => t.id !== id) })), ms);
}

export function navigate(page: Page, params?: Record<string, any>) {
  setState((s) => ({ nav: { page, params, seq: navSeq++ }, ui: { ...s.ui, popover: null }, framing: s.framing && page !== s.nav.page ? null : s.framing }));
}

export function setUi(patch: Partial<AppState['ui']>) {
  setState((s) => ({ ui: { ...s.ui, ...patch } }));
}

export function openLog(ctx?: AppState['ui']['logContext']) {
  setState((s) => ({ ui: { ...s.ui, modal: 'log', logContext: ctx, popover: null }, unseenWarn: 0 }));
}

/** 统一处理“去补齐”：设备类直接打开设备面板，其余交给页面就地处理 */
export function requestFix(action: FixAction) {
  if (action.kind === 'connectVideo') return setUi({ popover: 'video' });
  if (action.kind === 'connectEasyCon') return setUi({ popover: 'easycon' });
  if (action.kind === 'openOcr') return navigate('ocr', { region: action.region });
  if (action.kind === 'editSeedConfig') return openFraming(action.configId);
  setState(() => ({ fixRequest: { action, seq: fixSeq++ } }));
}
export function clearFix() {
  setState(() => ({ fixRequest: null }));
}

export async function openFraming(configId: string) {
  const list = await api().request('config.listSeed', {});
  const c = list.find((x) => x.id === configId);
  if (!c) return toast(`找不到配置 ${configId}`, 'error');
  setState((s) => ({ framing: { kind: 'seed', configId, roi: c.roi, threshold: c.threshold, from: s.nav.page, locked: !!c.locked?.length } }));
}
export function closeFraming() {
  setState(() => ({ framing: null }));
  api().request('config.previewRoi', { configId: '', roi: { x: 0, y: 0, w: 0, h: 0 }, threshold: 0 }).catch(() => {});
}

export async function stopTask() {
  const t = state.task;
  if (!t || t.status !== 'running') return;
  setState((s) => ({ task: s.task && { ...s.task, status: 'stopping', stopRequestedAt: Date.now() } }));
  try {
    await api().request('task.stop', { runId: t.runId });
  } catch (e) {
    setState((s) => ({ task: s.task && { ...s.task, status: 'running', stopRequestedAt: undefined } }));
    toast('停止请求失败：' + String(e), 'error');
  }
}

export function dismissTask() {
  setState(() => ({ task: null }));
}

// ───────────────────────── 事件归约 ─────────────────────────
function reduce(s: AppState, e: BackendEvent): Partial<AppState> {
  switch (e.type) {
    case 'hello':
      return { connected: true, sample: e.sample, version: e.version };
    case 'devices':
      return { devices: e.devices };
    case 'frame':
      return { frame: e.frame };
    case 'overlay':
      return { overlay: e.overlay };
    case 'log': {
      const logs = s.logs.length >= 4000 ? [...s.logs.slice(-3000), e.entry] : [...s.logs, e.entry];
      const warn = e.entry.level === 'warn' || e.entry.level === 'error';
      return { logs, unseenWarn: warn && s.ui.modal !== 'log' ? s.unseenWarn + 1 : s.unseenWarn };
    }
    case 'preflight':
      return { preflight: { ...s.preflight, [e.task === 'starter' ? 'hunt' : e.task]: e.items } };
    case 'run.started':
      return {
        task: {
          runId: e.runId, kind: e.kind, startPoint: e.startPoint, loop: e.loop, startedAt: e.startedAt, status: 'running',
          round: 1, phase: 'idle', phaseLabel: '准备中', phaseSince: Date.now(), timeline: [], history: [],
        },
      };
    case 'round.started': {
      const t = s.task;
      if (!t || t.runId !== e.summary.runId) return {};
      const history = t.summary && t.summary.round !== e.summary.round ? [...t.history.filter((h) => h.round !== t.summary!.round), t.summary] : t.history;
      return {
        task: { ...t, round: e.summary.round, summary: e.summary, timeline: [], locked: undefined, researched: false, progress: undefined, capture: undefined, naming: undefined, history },
      };
    }
    case 'round.updated': {
      const t = s.task;
      if (!t || t.runId !== e.summary.runId) return {};
      if (t.summary?.round === e.summary.round) return { task: { ...t, summary: e.summary } };
      return { task: { ...t, history: t.history.map((h) => (h.round === e.summary.round ? e.summary : h)) } };
    }
    case 'phase': {
      const t = s.task;
      if (!t || t.runId !== e.runId) return {};
      return { task: { ...t, phase: e.phase, phaseLabel: e.label, attempt: e.attempt, of: e.of, phaseSince: Date.now(), capture: e.phase === 'capture' ? t.capture : undefined } };
    }
    case 'progress': {
      const t = s.task;
      if (!t || t.runId !== e.progress.runId) return {};
      const prev = t.progress;
      const waitStartAdv = prev && prev.round === e.progress.round && prev.targetAdv === e.progress.targetAdv ? prev.waitStartAdv : e.progress.currentAdv;
      return { task: { ...t, progress: { ...e.progress, receivedAt: Date.now(), waitStartAdv } } };
    }
    case 'progress.clear': {
      const t = s.task;
      if (!t || (e.runId !== '*' && t.runId !== e.runId)) return {};
      return { task: { ...t, progress: undefined } };
    }
    case 'timeline': {
      const t = s.task;
      if (!t || t.runId !== e.item.runId || t.round !== e.item.round) return {};
      return { task: { ...t, timeline: [...t.timeline, e.item] } };
    }
    case 'target.locked': {
      const t = s.task;
      if (!t || t.runId !== e.runId) return {};
      return { task: { ...t, locked: e.candidate, researched: e.researched } };
    }
    case 'naming.result': {
      const t = s.task;
      if (!t || t.runId !== e.result.runId) return {};
      return { task: { ...t, naming: e.result } };
    }
    case 'tid.rows': {
      const t = s.task;
      if (!t || t.runId !== e.runId) return {};
      return { task: { ...t, tidMatches: e.matches } };
    }
    case 'run.stopping': {
      const t = s.task;
      if (!t || t.runId !== e.runId) return {};
      return { task: { ...t, status: 'stopping', stopRequestedAt: t.stopRequestedAt ?? Date.now() } };
    }
    case 'run.stopped': {
      const t = s.task;
      if (!t || t.runId !== e.report.runId) return {};
      return { task: { ...t, status: 'stopped', report: e.report, progress: undefined, phase: 'idle' } };
    }
    case 'capture.progress': {
      const t = s.task;
      return { capture: { done: e.done, total: e.total, mode: e.mode }, task: t && t.status === 'running' ? { ...t, capture: { done: e.done, total: e.total, mode: e.mode } } : t };
    }
    case 'capture.result':
      return { captureResult: { ...e, at: Date.now() }, capture: null };
    case 'script.state':
      return { script: e.state };
    case 'script.recorded':
      return { recorded: e.lines, recordedSeq: s.recordedSeq + 1 };
    case 'static.progress':
      return { staticProgress: { ...s.staticProgress, [e.jobId]: e } };
    case 'delay.estimate':
      return { delayEstimate: { species: e.species, nextEstimate: e.nextEstimate, reason: e.reason } };
    case 'notice':
      setTimeout(() => toast(e.text, e.tone));
      return {};
  }
  return {};
}

export function connectBackend(b: Backend) {
  backend = b;
  return b.subscribe((e) => setState((s) => reduce(s, e)));
}

// ───────────────────────── 派生 ─────────────────────────
/** 本地插值的剩余时间（ms）。只插值时间，不推算 Adv。 */
export function etaNow(p: TaskView['progress'], now = Date.now()) {
  if (!p) return NaN;
  return Math.max(0, p.etaMs - (now - p.receivedAt));
}

export function missingRequired(items: PreflightItem[]) {
  return items.filter((i) => i.required && i.status === 'missing');
}
