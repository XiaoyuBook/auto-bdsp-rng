/**
 * 前端 ⇄ 后端 对接契约（类型即规格）。
 *
 * 约定：
 * - 前端只通过 Backend.request 发出操作，只通过 Backend.subscribe 接收事件。
 * - 所有“业务结果”（已停止、已取名、候选、Seed）以后端事件为准，前端不自行推断。
 * - 坐标：所有 ROI / OCR 区域均为「源画面像素坐标」，原点左上，整数，
 *   x ∈ [0, sourceWidth)，x + w ≤ sourceWidth（y 同理）。预览图可以被缩放或压缩，
 *   但每帧必须带上 sourceWidth / sourceHeight。
 * - 大数字（Adv、Seed）以字符串或 number 传输：Adv ≤ 2^53 用 number，64 位 Seed 用 16 位十六进制字符串。
 */

// ───────────────────────── 通用 ─────────────────────────
export type Rect = { x: number; y: number; w: number; h: number };
export type Level = 'debug' | 'info' | 'warn' | 'error';
export type LogSource = 'app' | 'hunt' | 'tid' | 'capture' | 'ocr' | 'easycon' | 'script';

export interface LogEntry {
  id: number; // 会话内单调递增
  ts: number; // epoch ms
  level: Level;
  source: LogSource;
  text: string;
  /** 若属于某个任务运行，带上运行与轮次，用于「本轮日志」精确过滤 */
  runId?: string;
  round?: number;
}

// ───────────────────────── 设备 ─────────────────────────
export type LinkStatus = 'disconnected' | 'connecting' | 'connected' | 'error';
export interface VideoState {
  status: LinkStatus;
  device?: string;
  api?: 'mf' | 'dshow' | 'auto' | 'obs';
  sourceWidth?: number;
  sourceHeight?: number;
  fps?: number;
  error?: string;
}
export interface EasyConState {
  status: LinkStatus;
  port?: string;
  error?: string;
  /** 正在运行的脚本（任意来源） */
  busyBy?: 'editor' | 'hunt' | 'tid' | 'ocr' | null;
}
export interface Devices {
  video: VideoState;
  easycon: EasyConState;
  ports: string[];
  cameras: string[];
}

/** 预览帧。url 可以是 blob:/http:/data: 任一可被 <img> 加载的地址 */
export interface PreviewFrame {
  frameId: number;
  ts: number;
  url: string;
  sourceWidth: number;
  sourceHeight: number;
}

/** 叠加在视频上的实时数据（不写入画面） */
export interface VideoOverlay {
  adv?: number;
  seed0?: string;
  seed1?: string;
  /** 当前眼睛模板在 ROI 内的匹配分数（0~1），无有效匹配时缺省 */
  matchScore?: number;
  threshold?: number;
  /** 后端认定的最佳匹配位置（源像素坐标），用于画出“实际匹配到哪里” */
  matchAt?: Rect;
  blink?: { done: number; total: number };
}

// ───────────────────────── 配置 ─────────────────────────
export type SeedConfigKind = 'normal' | 'tid' | 'transition' | 'starter';
export interface SeedConfig {
  id: string; // 文件名，如 config_cave.json
  kind: SeedConfigKind;
  roi: Rect;
  threshold: number;
  hasTemplate: boolean;
  /** 模板缩略图地址（可选） */
  templateUrl?: string;
  npc: number;
  advanced: { timeDelay: number; advanceDelay: number; advanceDelay2: number; timelineNpc: number; pokemonNpc: number };
  /** 被锁定、不可编辑的字段（御三家只允许 roi/threshold） */
  locked?: Array<'template' | 'npc' | 'advanced'>;
  usedBy: string[]; // 哪些任务使用此文件，保存时提示影响面
}

export interface ScriptFile {
  path: string; // 相对 script 目录
  name: string;
  category: 'seed' | 'advance' | 'transition' | 'shiny' | 'reverse' | 'escape' | 'record' | 'naming' | 'misc';
  /** 脚本头部声明的参数，如 _闪帧 */
  params: Record<string, string | number>;
  builtin?: boolean;
}

export type StartPoint = 'script' | 'capture' | 'correction';
export type LoopMode = { kind: 'once' } | { kind: 'count'; count: number } | { kind: 'infinite' };
export type DelayStrategy = 'fixed' | 'last' | 'mode' | 'median' | 'rolling' | 'ema' | 'trimmed' | 'dense';

export interface TargetFilter {
  shiny?: 'any' | 'star' | 'square' | 'either';
  natures?: string[];
  ivMin?: number[];
  ivMax?: number[];
  ability?: 0 | 1 | 'any';
  gender?: 'any' | 'male' | 'female';
}
export interface HuntTarget { species: number; filter: TargetFilter }

export type HuntScriptSlot = 'seed' | 'advance' | 'shiny' | 'reverse' | 'escape' | 'transition' | 'record';
export interface HuntConfig {
  targets: HuntTarget[];
  seedConfigId: string;
  transitionConfigId?: string;
  range: number;
  maxWait: number;
  start: StartPoint;
  loop: LoopMode;
  /** 从校正开始时使用的已有 Seed */
  existingSeed?: { seed0: string; seed1: string; adv: number };
  delay: { strategy: DelayStrategy; base: number; nextEstimate: number; window: number };
  scripts: Partial<Record<HuntScriptSlot, string | null>>;
  starterAuto: boolean;
  shinyThresholdSec: number;
  escapeContinue: boolean;
  correction: { maxAdv: number; attempts: number; onFail: 'nextRound' | 'reseed'; reseedAttempts: number };
  transitionReserve: number;
}

export interface TidConfig {
  targets: number[]; // Display TID 0~999999
  seedConfigId: string;
  range: number;
  delay: number;
  start: Exclude<StartPoint, 'correction'>;
  loop: LoopMode;
  scripts: { seed?: string | null; naming?: string | null };
}

/** 启动前检查项，由后端根据起点和配置给出；前端负责呈现与“就地补齐”入口 */
export type FixAction =
  | { kind: 'pickScript'; slot: HuntScriptSlot | 'tidSeed' | 'tidNaming' }
  | { kind: 'connectVideo' }
  | { kind: 'connectEasyCon' }
  | { kind: 'editSeedConfig'; configId: string }
  | { kind: 'openOcr'; region?: string }
  | { kind: 'enterSeed' }
  | { kind: 'addTarget' };
export interface PreflightItem {
  id: string;
  group: 'device' | 'seed' | 'script' | 'ocr' | 'target';
  label: string;
  status: 'ok' | 'missing' | 'warn';
  /** 当前起点下是否必需 */
  required: boolean;
  detail?: string;
  /** 为什么需要（与起点相关，例如“从测种开始需要测种脚本”） */
  why?: string;
  fix?: FixAction;
}

// ───────────────────────── 运行 ─────────────────────────
export type TaskKind = 'hunt' | 'starter' | 'tid';
export type Phase =
  | 'idle'
  | 'seedScript' // 运行测种脚本
  | 'capture' // 眨眼捕获 Seed
  | 'search' // 搜索目标
  | 'advance' // 过帧脚本
  | 'transition' // 过场脚本
  | 'correction' // 校正
  | 'reseed' // 补救重测
  | 'waitTrigger' // 等待触发帧
  | 'shiny' // 撞闪脚本
  | 'ocr' // OCR 判闪
  | 'reverse' // 自动反查
  | 'escape' // 逃跑续搜
  | 'starterDialog' // 御三家固定对话
  | 'naming' // 取名脚本
  | 'stopping';

export interface Candidate {
  id: string; // 运行内唯一：`${round}:${adv}`
  adv: number;
  species: number;
  shiny: 'none' | 'star' | 'square';
  nature: string;
  characteristic?: string;
  ivs: number[];
  ability: 0 | 1;
  gender: 'male' | 'female' | 'genderless';
  ec: string;
  pid: string;
  height: number;
  weight: number;
  /** 本轮锁定 / 反查匹配 / 同步来源等标记 */
  tags?: Array<'locked' | 'matched' | 'synced'>;
}

export interface RoundFrozen {
  delay: number;
  strategy: DelayStrategy;
  species: number;
  /** 撞闪脚本声明的 _闪帧，脚本内部等待 */
  scriptWaitFrames: number;
}

/** 进度采样。前端在两次采样之间按 etaMs 本地插值倒计时，不推算 Adv。 */
export interface Progress {
  runId: string;
  round: number;
  at: number; // 采样时刻 epoch ms
  currentAdv: number;
  /** 本轮起点 Adv（捕获 Seed 时为 0 或校正得到的位置） */
  baseAdv: number;
  targetAdv: number;
  /** 触发帧 = targetAdv - delay - scriptWaitFrames（TID 为 targetAdv - delay） */
  triggerAdv: number;
  /** 距触发帧的预计剩余时间（后端按活帧模型计算） */
  etaMs: number;
  /** 后端认为的当前帧速率（帧/秒），仅用于展示 */
  advPerSec?: number;
}

export type StopCode =
  | 'user' // 用户主动停止
  | 'completed' // 循环次数完成
  | 'shinyFound' // 判定出闪
  | 'reverseGuard' // OCR 未出闪，但反查唯一候选为闪
  | 'sameSeedNoCandidate' // 连续三次相同 Seed 零候选
  | 'starterUnknown' // 御三家判定未知 / 关键对话失败
  | 'starterShiny' // 御三家疑似出闪
  | 'deviceLost' // 视频或伊机控中断
  | 'scriptError'
  | 'missedTrigger';

export interface EvidenceItem {
  label: string;
  value: string;
  /** 与阈值对比时提供，用于画出对比条 */
  compare?: { measured: number; threshold: number; unit: string; higherMeans: string };
  tone?: 'neutral' | 'warn' | 'danger' | 'good';
}
export interface StopReport {
  runId: string;
  round: number;
  phase: Phase;
  code: StopCode;
  title: string;
  detail: string;
  evidence: EvidenceItem[];
  /** 与停机相关的候选（例如反查唯一匹配个体） */
  candidateIds: string[];
  /** 建议玩家做的事 */
  suggestions: Array<{ label: string; action: FixAction | { kind: 'openRecord' } | { kind: 'openThreshold' } }>;
  /** 是否保留了当前画面供人工确认 */
  framePreserved?: boolean;
}

export type RoundOutcome =
  | 'running'
  | 'notShiny'
  | 'shiny'
  | 'noCandidate'
  | 'missed'
  | 'unknown'
  | 'stopped'
  | 'reverseGuard'
  | 'named'
  | 'starterMissed';

export interface TimelineItem {
  id: number;
  ts: number;
  runId: string;
  round: number;
  phase: Phase;
  kind: 'phase' | 'result' | 'warn' | 'error' | 'info';
  text: string;
  /** 关键数值，用于表格化展示 */
  data?: Record<string, string | number>;
}

export interface RoundSummary {
  runId: string;
  round: number;
  startedAt: number;
  endedAt?: number;
  kind: TaskKind;
  outcome: RoundOutcome;
  seed0?: string;
  seed1?: string;
  lockedAdv?: number;
  frozen: RoundFrozen;
  candidateCount: number;
  warnings: string[];
  actualDelay?: number;
  researchCount: number; // 同轮重新搜索次数
}

export interface NamingResult {
  runId: string;
  round: number;
  /** 后端确认的取名脚本执行结果 */
  status: 'done' | 'skippedLate' | 'failed';
  targetTid: number;
  targetAdv: number;
  triggerAdv: number;
  actualAdv: number;
  waitedMs: number;
}

export interface TidRow { adv: number; tid: number; sid: number; tsv: number; display: number; elapsedMs: number }

// ───────────────────────── 事件（后端 → 前端） ─────────────────────────
export type BackendEvent =
  | { type: 'hello'; sample: boolean; version: string }
  | { type: 'devices'; devices: Devices }
  | { type: 'frame'; frame: PreviewFrame }
  | { type: 'overlay'; overlay: VideoOverlay }
  | { type: 'log'; entry: LogEntry }
  | { type: 'preflight'; task: TaskKind | 'tid'; items: PreflightItem[] }
  | { type: 'run.started'; runId: string; kind: TaskKind; startPoint: StartPoint; loop: LoopMode; startedAt: number }
  | { type: 'round.started'; summary: RoundSummary }
  | { type: 'round.updated'; summary: RoundSummary }
  | { type: 'phase'; runId: string; round: number; phase: Phase; label: string; attempt?: number; of?: number }
  | { type: 'progress'; progress: Progress }
  | { type: 'progress.clear'; runId: string }
  | { type: 'timeline'; item: TimelineItem }
  | { type: 'target.locked'; runId: string; round: number; candidate: Candidate; researched: boolean }
  | { type: 'naming.result'; result: NamingResult }
  | { type: 'tid.rows'; runId: string; round: number; total: number; matches: number[] }
  | { type: 'run.stopping'; runId: string; by: 'user' | 'system' }
  | { type: 'run.stopped'; report: StopReport }
  | { type: 'capture.progress'; done: number; total: number; mode: 'seed' | 'tid' | 'correction' }
  | { type: 'capture.result'; seed0?: string; seed1?: string; seeds?: string[]; adv?: number; ok: boolean; message: string }
  | { type: 'script.state'; state: ScriptRunState }
  /** 录制中每产生一条命令（含前置 WAIT）推送一次，前端追加到草稿末尾 */
  | { type: 'script.recorded'; lines: string[] }
  | { type: 'static.progress'; jobId: string; scanned: number; range: number; matched: number; done: boolean; cancelled?: boolean }
  /** 下轮 delay 预计值变化（新样本、改策略、划除样本） */
  | { type: 'delay.estimate'; species: number; nextEstimate: number; reason: string }
  | { type: 'notice'; tone: 'info' | 'warn' | 'error' | 'good'; text: string };

export interface ScriptRunState {
  status: 'idle' | 'running' | 'pausing' | 'paused' | 'stopping' | 'error';
  line?: number;
  file?: string;
  action?: string;
  waitLeftMs?: number;
  loop?: { i: number; n: number };
  error?: { line: number; file: string; message: string };
  recording?: 'off' | 'on' | 'paused';
}

// ───────────────────────── 操作（前端 → 后端） ─────────────────────────
export interface StaticQuery {
  seed0: string;
  seed1: string;
  initialAdv: number;
  extraAdv: number;
  offset: number;
  species: number;
  lead: 'none' | 'synchronize' | 'cuteCharm';
  syncNature?: string;
  filter: TargetFilter;
}
export interface StaticRow extends Omit<Candidate, 'id' | 'tags'> {}
export interface StaticPage {
  jobId: string;
  total: number;
  scanned: number;
  rows: StaticRow[];
  offset: number;
}

export interface Commands {
  'devices.connectVideo': { req: { device: string; api: VideoState['api'] }; res: void };
  'devices.disconnectVideo': { req: {}; res: void };
  'devices.connectEasyCon': { req: { port: string }; res: void };
  'devices.disconnectEasyCon': { req: {}; res: void };

  'config.listSeed': { req: {}; res: SeedConfig[] };
  'config.saveSeed': { req: { config: SeedConfig }; res: SeedConfig };
  'config.captureTemplate': { req: { configId: string; roi: Rect; frameId: number }; res: { templateUrl: string } };
  /** 编辑期临时应用 ROI / 阈值以获得匹配反馈（不落盘） */
  'config.previewRoi': { req: { configId: string; roi: Rect; threshold: number }; res: void };

  'scripts.list': { req: {}; res: ScriptFile[] };
  'scripts.read': { req: { path: string }; res: { text: string } };
  'scripts.save': { req: { path: string; text: string }; res: void };
  'scripts.run': { req: { path: string; text: string }; res: void };
  'scripts.pause': { req: {}; res: void };
  'scripts.resume': { req: { text: string }; res: { ok: boolean; reason?: string } };
  'scripts.stop': { req: {}; res: void };
  'scripts.record': { req: { action: 'start' | 'pause' | 'resume' | 'stop' }; res: void };

  'hunt.getConfig': { req: {}; res: HuntConfig };
  'hunt.saveConfig': { req: { config: HuntConfig }; res: void };
  /** 配置变更后请求重算检查项，结果以 preflight 事件回传 */
  'hunt.preflight': { req: { config: HuntConfig }; res: PreflightItem[] };
  'hunt.start': { req: { config: HuntConfig }; res: { runId: string } };
  'tid.getConfig': { req: {}; res: TidConfig };
  'tid.saveConfig': { req: { config: TidConfig }; res: void };
  'tid.preflight': { req: { config: TidConfig }; res: PreflightItem[] };
  'tid.start': { req: { config: TidConfig }; res: { runId: string } };
  'tid.rows': { req: { runId: string; round: number; offset: number; limit: number; onlyTargets: boolean }; res: { total: number; rows: TidRow[] } };
  'task.stop': { req: { runId: string }; res: void };

  'records.rounds': { req: { runId?: string }; res: RoundSummary[] };
  'records.candidates': { req: { runId: string; round: number; offset: number; limit: number }; res: { total: number; rows: Candidate[] } };
  'records.timeline': { req: { runId: string; round: number }; res: TimelineItem[] };
  'logs.query': { req: { runId?: string; round?: number; sources?: LogSource[]; minLevel?: Level; q?: string; limit: number }; res: LogEntry[] };

  'static.generate': { req: { query: StaticQuery }; res: { jobId: string } };
  'static.cancel': { req: { jobId: string }; res: void };
  'static.page': { req: { jobId: string; offset: number; limit: number; sort?: { key: keyof StaticRow; dir: 1 | -1 }; findPrefix?: string }; res: StaticPage & { foundIndex?: number } };
  /** 导出完整结果；真实后端弹出系统保存框并返回文件路径。样例实现直接下载 */
  'static.export': { req: { jobId: string; format: 'csv' | 'txt' }; res: { path: string; rows: number } };

  'capture.start': { req: { configId: string; mode: 'seed' | 'tid' }; res: void };
  'capture.correct': { req: { configId: string; seed0: string; seed1: string; maxAdv: number; npcMode: 'normal' | 'onePkNpc' }; res: void };
  'capture.stop': { req: {}; res: void };

  'ocr.regions': { req: {}; res: OcrRegion[] };
  'ocr.setRegion': { req: { id: string; rect: Rect }; res: void };
  'ocr.test': { req: { id: string }; res: { text: string; ok: boolean } };

  'iv.calc': { req: { species: number; level: number; nature: string | null; stats: number[]; evs: number[] }; res: Array<{ nature: string; ranges: Array<[number, number]> }> };

  'app.checkUpdate': { req: {}; res: { latest: string; current: string; hasUpdate: boolean; notes: string } };
  'notify.test': { req: {}; res: { ok: boolean } };
}

export interface OcrRegion { id: string; label: string; group: 'pokemon' | 'shiny' | 'tid'; rect: Rect; isDefault: boolean; lastResult?: string }

export interface Backend {
  request<K extends keyof Commands>(cmd: K, payload: Commands[K]['req']): Promise<Commands[K]['res']>;
  subscribe(listener: (e: BackendEvent) => void): () => void;
}
