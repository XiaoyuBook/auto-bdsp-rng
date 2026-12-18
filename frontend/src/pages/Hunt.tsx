import { errorText } from '../lib/frames';
import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import type { HuntConfig, HuntDelayUpdate, HuntScriptSlot, HuntSyncMode, PreflightItem, ScriptFile, SeedConfig, StartPoint, TargetFilter, TrainerProfile } from '../contract/types';
import { applyHuntDelayUpdates, DEFAULT_HUNT_PROFILE, huntDelay, huntDelayUpdates, huntShinyThreshold, huntTransitionHint, HUNT_PROFILE_ERROR, HUNT_VERSION_LABELS, MAX_HUNT_REVERSE_WINDOW, MAX_HUNT_SEARCH_RANGE, MAX_HUNT_TRAINER_ID, normalizeHuntConfig, shinyThresholdText, STRATEGY, validHuntProfile } from '../lib/hunt';
import { HuntDelayModal } from './HuntDelayModal';
import { api, beginSeedEdit, clearFix, dismissTask, isBlinkPhase, missingRequired, preflightItems, taskStopping, requestFix, setState, shallow, stopTask, toast, useStore, getState } from '../store';
import { I, Spinner } from '../ui/icons';
import { Modal, NumInput, Seg, Sprite } from '../ui/common';
import { ScriptPicker } from '../ui/ScriptPicker';
import { STATS, isStarter, spName, speciesById } from '../data/game';
import { DESKTOP_CHARACTERISTICS } from '../desktop/characteristics';
import { SearchMulti, SearchSelect, natureOptions, speciesOptions } from '../ui/SearchSelect';
import { SeedConfigField, SeedEditCard, useScopedSeedEditor, useSeedConfigs } from '../ui/SeedConfigEditor';
import { ABILITY_TEXT, GENDER_TEXT, IV_RANGE, RULE_TEXT, SHINY_TEXT, SIZE_RANGE, STAT_RANGE, characteristicName, characteristicOptions, emptyGroup, filterCharacteristicIds, groupParts, isShinyFilter, normalizeSizeRange, normalizeTargetFilter, targetSummary } from '../lib/target';
import { fmtInt, normSeed } from '../lib/format';
import {
  AdvAxis, CandidateCard, Countdown, FrozenCard, HUNT_PHASES, PhaseStrip, RecentRounds, STARTER_PHASES, SeedLine, StopReportCard, StoppingNote, Timeline, phaseName,
} from '../ui/run';

/** 过场校正配置槽按已保存的 ID 选择。每次补齐序号变化时定位到该槽，缺失的 ID 留给玩家选择。 */
export function TransitionConfigSlot({ id, configs, onSelect, focusSeq }: { id?: string; configs: SeedConfig[]; onSelect: (id: string) => void; focusSeq?: number }) {
  const transitions = configs.filter((c) => c.kind === 'transition');
  const selected = transitions.find((c) => c.id === id);
  const scope = 'hunt.transition';
  const editingHere = useScopedSeedEditor(scope, id, onSelect);
  const select = useRef<HTMLSelectElement>(null);
  useEffect(() => {
    // SPEC-03：配置与脚本的补齐入口相邻。模板存在时定位到编辑处，配置缺失时让玩家直接选择。
    if (!focusSeq) return;
    select.current?.scrollIntoView({ block: 'center', behavior: 'smooth' });
    select.current?.focus({ preventScroll: true });
  }, [focusSeq]);
  return (
    <div className="slot">
      <div className="lbl"><b>过场校正配置</b></div>
      {/* SPEC-03: 即使只有一份预设也要由玩家显式选择，显示值须与启动时冻结的 ID 一致。 */}
      <select ref={select} className="sel sm" aria-label="过场校正配置" value={id ?? ''} disabled={editingHere} onChange={(e) => onSelect(e.target.value)}>
        <option value="">请选择过场配置</option>
        {id && !selected && <option value={id} disabled>{id}（未找到）</option>}
        {transitions.map((c) => <option key={c.id} value={c.id}>{c.id}</option>)}
      </select>
      {!transitions.length && <span className="why">暂无可用的过场配置</span>}
      <span className="why">过场后最多校正 2 次，失败直接进入下一轮</span>
      <button className="btn ghost xs" style={{ alignSelf: 'flex-start' }} disabled={!selected || editingHere}
        onClick={() => selected && beginSeedEdit('edit', selected.id, scope)}>编辑此配置</button>
      {/* SPEC-03: 有游走推进干扰的过场适用 20 眨；玩家可按实际场景直接使用 7 眨配置。 */}
      {selected?.onePkNpc === false && <span className="why">当前配置将采集 7 眨。若过场后有宝可梦干扰，请勾选『1 PK NPC 校正』以采集 20 眨。</span>}
      {editingHere && <SeedEditCard testId="transition-config" />}
    </div>
  );
}

/** SPEC-26/27/9C：用最近保存的配置承接未提交的编辑。相同字段已被校准或另行保存时采用新值。 */
function restoreDraft(base: HuntConfig, draft: HuntConfig, saved: HuntConfig) {
  if (draft === base) return null;
  const merge = <T extends object,>(before: T, edited: T, latest: T, skip: (keyof T)[] = []) => {
    const next = { ...latest };
    for (const key of Object.keys(edited) as (keyof T)[]) {
      if (skip.includes(key) || Object.is(edited[key], before[key])) continue;
      if (JSON.stringify(latest[key]) === JSON.stringify(before[key])) next[key] = edited[key];
    }
    return next;
  };
  // 每个脚本槽、档案 ID 和校正项可以独立修改。目标物种与筛选组、两段 Seed 等必须整体保持一致。
  const next = merge(base, draft, saved, ['scripts', 'profile', 'correction', 'delay', 'delaySpecies', 'delaysBySpecies', 'starterDelaysBySpecies']);
  // SPEC-08/9C：物种决定托管脚本，不能把旧草稿的开关套到另一物种，也不能从校正进入博士对话。
  // 组合冲突时采用最新保存的配方，保留同物种的筛选编辑和仍可用的脚本或测种起点。
  const usesRecipe = (source: HuntConfig) => next.target.species === source.target.species && next.starterAuto === source.starterAuto;
  if ((!usesRecipe(draft) && !usesRecipe(saved)) || (next.starterAuto && next.start === 'correction')) {
    if (next.target.species !== saved.target.species) next.target = saved.target;
    next.starterAuto = saved.starterAuto;
    if (next.starterAuto && next.start === 'correction') next.start = saved.start;
  }
  next.scripts = merge(base.scripts, draft.scripts, saved.scripts);
  next.profile = merge(base.profile ?? DEFAULT_HUNT_PROFILE, draft.profile ?? DEFAULT_HUNT_PROFILE, saved.profile ?? DEFAULT_HUNT_PROFILE);
  next.correction = merge(base.correction, draft.correction, saved.correction);
  // SPEC-08/09：只恢复玩家显式改过且没有被新保存替换或清除的策略。估算变化不属于策略修改。
  const changed = [...huntDelayUpdates(saved, base), ...huntDelayUpdates(base, saved)];
  const updates = huntDelayUpdates(draft, base).filter(({ species, starter }) =>
    !changed.some((item) => item.species === species && item.starter === starter));
  const cfg = applyHuntDelayUpdates(next, updates);
  return JSON.stringify(cfg) === JSON.stringify(saved) ? null : { saved, cfg };
}

export function HuntPage() {
  const task = useStore((s) => s.task);
  const showRun = task && task.kind !== 'tid';
  const draft = useStore((s) => s.huntDraft);
  const [savedConfig, setSavedConfig] = useState<HuntConfig | null>(null);
  const connected = useStore((s) => s.connected);
  const [loadError, setLoadError] = useState('');
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    if (!connected) { setSavedConfig(null); return; }
    let active = true;
    api().request('hunt.getConfig', {}).then((raw) => {
      if (!active) return;
      const config = normalizeHuntConfig(raw);
      // SPEC-26/27：只保存 OCR 区域不会更改任务配置。返回时仍须重读校准结果并按合并后的完整草稿重做预检。
      setState(({ huntDraft }) => ({ huntDraft: huntDraft && restoreDraft(huntDraft.saved, huntDraft.cfg, config) }));
      setLoadError('');
      setSavedConfig(config);
    }).catch((error: unknown) => {
      if (active) {
        const message = errorText(error);
        // SPEC-9C: 配置文件无法安全读取时，提醒备份原文件并重新配置，避免玩家误以为已自动修复。
        setLoadError(message.includes('备份') && message.includes('重新配置')
          ? message
          : `定点配置读取失败，请先备份原配置文件后重新配置：${message}`);
      }
    });
    return () => { active = false; };
  }, [connected, attempt]);
  if (loadError) return <div className="page"><div className="callout warn" role="alert">{loadError}<button className="btn sm" onClick={() => { setLoadError(''); setAttempt((value) => value + 1); }}>重试</button></div></div>;
  if (!savedConfig) return <div className="page"><Spinner /></div>;

  // SPEC-9C：只有显式放弃时交回当前保存对象。保存回执到达前手动改回旧值仍是一次新编辑。
  const setCfg = (cfg: HuntConfig) => setState(() => ({ huntDraft: cfg === savedConfig ? null : { saved: savedConfig, cfg } }));
  const applySaved = (submitted: HuntConfig, raw: HuntConfig) => {
    const saved = normalizeHuntConfig(raw);
    setSavedConfig(saved);
    // SPEC-9C：保存期间继续编辑的字段仍是草稿。若已经切页并载入新配置，旧页面的迟到回执不再接管草稿。
    setState(({ huntDraft }) => huntDraft?.saved === savedConfig
      ? { huntDraft: restoreDraft(submitted, huntDraft.cfg, saved) } : {});
    return saved;
  };
  const saveDelay = async (delayUpdate: HuntDelayUpdate) => {
    const saved = await api().request('hunt.saveConfig', { delayUpdate });
    return applySaved(savedConfig, saved);
  };
  if (showRun) return <HuntRun key={task.runId} cfg={savedConfig} saveDelay={saveDelay} />;
  const cfg = draft?.cfg ?? savedConfig;
  return <HuntConfigView cfg={cfg} savedConfig={savedConfig} setCfg={setCfg} dirty={JSON.stringify(cfg) !== JSON.stringify(savedConfig)} applySaved={applySaved} />;
}

// ════════════════════════════ 配置 ════════════════════════════
/** 编辑定点草稿。保存或启动成功后将提交版本与网关确认的配置交给 applySaved，失败保留草稿。 */
export function HuntConfigView({ cfg, savedConfig, setCfg, dirty, applySaved }: { cfg: HuntConfig; savedConfig: HuntConfig; setCfg: (c: HuntConfig) => void; dirty: boolean; applySaved: (submitted: HuntConfig, saved: HuntConfig) => void }) {
  const [preflight, setPreflight] = useState<PreflightItem[]>([]);
  const fix = useStore((s) => s.fixRequest);
  const otherTask = useStore((s) => s.activity.mode !== 'normal' || Boolean(s.task && s.task.status !== 'stopped'));
  const preflightRevision = useRef(0);
  const [preflightError, setPreflightError] = useState('');
  const [checkedConfig, setCheckedConfig] = useState<HuntConfig | null>(null);
  const [preflightAttempt, setPreflightAttempt] = useState(0);
  const devices = useStore((s) => s.devices, shallow);
  const [starting, setStarting] = useState(false);
  const [saving, setSaving] = useState(false);
  const [focusSlot, setFocusSlot] = useState<{ slot: string; seq: number } | null>(null);
  const seedCfgs = useSeedConfigs();
  const [delayOpen, setDelayOpen] = useState(false);
  const [corrOpen, setCorrOpen] = useState(false);
  const [adv, setAdv] = useState(false);
  const targetsRef = useRef<HTMLDivElement>(null);
  const seedRef = useRef<HTMLDivElement>(null);
  const framing = useStore((s) => s.framing);

  const canStarter = isStarter(cfg.target.species);
  const starter = cfg.starterAuto && canStarter;
  const delayUpdates = useMemo(() => huntDelayUpdates(cfg, savedConfig), [cfg, savedConfig]);
  const previewDelay = delayUpdates.find((update) => update.species === cfg.target.species && update.starter === starter)?.delay
    ?? (starter && !cfg.starterDelaysBySpecies?.[cfg.target.species]
      ? delayUpdates.find((update) => update.species === cfg.target.species && !update.starter)?.delay : undefined);
  const delay = huntDelay(cfg, starter, checkedConfig === cfg ? preflight.find((item) => item.id === 'delay')?.delay : undefined);
  const threshold = huntShinyThreshold(cfg, starter);
  const profile = cfg.profile ?? DEFAULT_HUNT_PROFILE;
  const profileValid = validHuntProfile(profile);
  const syncMode = cfg.syncMode ?? 'off';
  // SPEC-09: 两种初始队首状态共用原版脚本槽，旧同步路径保存在配置中以兼容历史数据。
  const syncEnabled = !starter && (syncMode === 'sync' || syncMode === 'noSync');
  const hasLegacySyncSlots = Boolean(cfg.scripts.sync_switch || cfg.scripts.sync_shiny);
  const scriptSlots: [HuntScriptSlot, string, ScriptFile['category']][] = [
    ['seed', '测种脚本', 'seed'],
    ['advance', '过帧脚本', 'advance'],
    ['shiny', '撞闪脚本', 'shiny'],
    ['reverse', '捕捉反查脚本', 'reverse'],
  ];

  // 配置或设备变化 → 请求后端重算启动检查
  useEffect(() => {
    let active = true;
    setCheckedConfig(null);
    setPreflightError('');
    // SPEC-32: 文本输入未形成有效档案前阻止提交，避免无效 ID 进入宿主预检。
    if (!profileValid) return;
    const configRevision = ++preflightRevision.current;
    const requestId = crypto.randomUUID();
    const id = window.setTimeout(() => {
      api().request('hunt.preflight', { config: cfg, delayUpdates, configRevision, requestId })
        .then((result) => {
          const items = active && preflightItems(result, requestId, configRevision);
          if (items) { setPreflight(items); setCheckedConfig(cfg); }
        })
        .catch((error: unknown) => { if (active) setPreflightError(errorText(error)); });
    }, 120);
    return () => { active = false; clearTimeout(id); };
  }, [cfg, delayUpdates, devices.video, devices.easycon, framing, seedCfgs, preflightAttempt, profileValid]);

  // 处理“去补齐”
  useEffect(() => {
    if (!fix) return;
    const a = fix.action;
    if (a.kind === 'pickScript') {
      // SPEC-03/19：预检行、唯一阻塞项和停机建议共用这条路径。折叠时选择器尚未挂载，须一起展开并传递本次序号。
      if (a.slot === 'transition' || a.slot === 'escape') setAdv(true);
      setFocusSlot({ slot: a.slot, seq: fix.seq });
    }
    if (a.kind === 'addTarget') targetsRef.current?.scrollIntoView({ block: 'center', behavior: 'smooth' });
    if (a.kind === 'enterSeed') seedRef.current?.scrollIntoView({ block: 'center', behavior: 'smooth' });
    if (a.kind === 'addTarget') setTimeout(() => document.querySelector<HTMLButtonElement>('[data-testid=add-group]')?.focus(), 300);
    clearFix();
  }, [fix]);

  const set = (p: Partial<HuntConfig>) => {
    // SPEC-03/19：选择后或切换到托管模式后，重新挂载槽位不能重放上一次补齐。
    setFocusSlot(null);
    setCfg({ ...cfg, ...p });
  };
  const setProfile = (patch: Partial<TrainerProfile>) => set({ profile: { ...profile, ...patch } });
  const setScript = (slot: HuntScriptSlot, v: string | null) => set({ scripts: { ...cfg.scripts, [slot]: v } });
  const miss = missingRequired(preflight);
  const byId = (id: string) => preflight.find((p) => p.id === id);
  const fixItem = (item: PreflightItem) => {
    // SPEC-03: 过场槽平时折叠，补齐时先展示；没有有效文件时留给玩家显式选取。
    if (item.id === 'transitionConfig') {
      setAdv(true);
      setFocusSlot((previous) => ({ slot: item.id, seq: (previous?.seq ?? 0) + 1 }));
      if (item.fix?.kind === 'editSeedConfig') {
        const configId = item.fix.configId;
        if (!seedCfgs.some((config) => config.kind === 'transition' && config.id === configId)) return;
      }
    }
    if (item.fix) void requestFix(item.fix, item.id);
  };

  const start = async () => {
    if (!profileValid) return;
    setStarting(true);
    try {
      // SPEC-9C: 设备或脚本可能在预检后失效。只让启动事务提交配置，拒绝时草稿与磁盘均保持原状。
      const started = await api().request('hunt.start', { config: cfg, delayUpdates });
      applySaved(cfg, started.config);
    } catch (error) {
      toast(errorText(error), 'error');
      setPreflightAttempt((value) => value + 1);
    } finally {
      setStarting(false);
    }
  };
  const save = async () => {
    if (!profileValid) return;
    setSaving(true);
    try {
      const saved = await api().request('hunt.saveConfig', { config: cfg, delayUpdates });
      applySaved(cfg, saved);
      toast('已保存任务配置', 'good');
    } catch (error) {
      toast(errorText(error), 'error');
    } finally {
      setSaving(false);
    }
  };

  const stepState = (ids: string[]) => {
    const items = ids.map(byId).filter(Boolean) as PreflightItem[];
    if (items.some((i) => i.required && i.status === 'missing')) return 'miss';
    if (items.length && items.every((i) => i.status === 'ok' || !i.required)) return 'ok';
    return '';
  };

  const slotMissing = (id: string) => byId(id)?.required && byId(id)?.status === 'missing';
  const scriptStep = stepState([...scriptSlots.map(([slot]) => slot), 'starterScripts', 'transition', 'escape']);

  const startState = stepState(['existingSeed']);
  const eyeState = stepState(['seedConfig']);
  const shownChecks = preflight.filter((p) => p.required || p.status !== 'ok');
  const readyCount = preflight.filter((p) => p.required && p.status === 'ok').length;
  const idleStatus = otherTask ? '另一个自动任务正在运行'
    : preflightError ? '启动检查失败'
      : !profileValid ? '玩家档案有误'
        : checkedConfig !== cfg ? '正在检查启动条件…' : '启动条件已就绪';

  return (
    <div className="page hunt-cfg">
      <div className="page-hero">
        <div className="page-hero-t">
          <h1>定点乱数</h1>
          <span className="sub">选好目标、起点和脚本，然后开始。</span>
        </div>
        <span className="sp" />
        {dirty && <span className="tag link">有未保存的修改</span>}
        {/* SPEC-9C：放弃只还原最新已保存的任务配置，独立保存的 OCR 区域和样本不受影响。 */}
        {dirty && <button className="btn ghost sm" onClick={() => setCfg(savedConfig)} disabled={saving || starting}>放弃修改</button>}
        <button className="btn sm" onClick={save} disabled={!dirty || saving || starting || !profileValid}><I.save s={13} />保存配置</button>
      </div>
      <div className="cfg-cols">
        <div className="cfg-col">
          {/* 目标 */}
          <section className="gsec" ref={targetsRef} data-tour="hunt-group-target">
            <h2 className="gsec-t">目标</h2>
            <TargetEditor cfg={cfg} set={set} missing={stepState(['target']) === 'miss'} />
            {canStarter && (
              <div className="grp gsec-more">
                <label className="lrow" data-testid="starter-toggle">
                  <span className="lrow-k">
                    <b>御三家全自动</b>
                    <small>程序接管固定对话、光标和精灵选择，自动绑定内置测种与反查脚本；你只需调整眼睛 ROI、匹配阈值、delay 和判闪阈值。</small>
                  </span>
                  <input className="switch" type="checkbox" checked={cfg.starterAuto} onChange={(e) => set({ starterAuto: e.target.checked, ...(e.target.checked && cfg.start === 'correction' ? { start: 'capture' } : {}) })} />
                </label>
              </div>
            )}
          </section>

          {/* 起点 */}
          <section className="gsec" ref={seedRef} data-tour="hunt-group-start">
            <h2 className="gsec-t">起点</h2>
            <div className={'grp' + (startState === 'miss' ? ' missing' : '')}>
              <div className="starts" role="radiogroup" aria-label="起点">
                {([
                  ['script', '从测种脚本开始', '游戏停在任意可运行测种脚本的位置。程序先运行测种脚本再捕获。'],
                  ['capture', '直接捕获 Seed', starter ? '停在「怎么回事？刚才那两人……」的放大对话，眼睛可见。' : '角色已站在测种位置，眼睛清晰可见。'],
                  ['correction', '已有 Seed，从校正开始', '你已知道 Seed 并推进过一段。程序先校正当前位置再搜索。'],
                ] as Array<[StartPoint, string, string]>)
                  .filter(([k]) => !(starter && k === 'correction'))
                  .map(([k, t, d]) => (
                    <button key={k} className={'start ' + (cfg.start === k ? 'on' : '')} role="radio" aria-checked={cfg.start === k} onClick={() => set({ start: k })} data-start={k}>
                      <span className="lrow-k"><b>{t}</b><small>{d}</small></span>
                      {cfg.start === k && <I.check s={16} className="sig" />}
                    </button>
                  ))}
              </div>
              {cfg.start === 'correction' && (
                <div className="grp-pad fields">
                  <div className="field grow"><label>Seed0</label><input className={'inp mono ' + (slotMissing('existingSeed') ? 'bad' : '')} placeholder="16 位十六进制" value={cfg.existingSeed?.seed0 ?? ''} onChange={(e) => set({ existingSeed: { seed0: e.target.value.toUpperCase(), seed1: cfg.existingSeed?.seed1 ?? '', adv: cfg.existingSeed?.adv ?? 0 } })} /></div>
                  <div className="field grow"><label>Seed1</label><input className="inp mono" placeholder="16 位十六进制" value={cfg.existingSeed?.seed1 ?? ''} onChange={(e) => set({ existingSeed: { seed0: cfg.existingSeed?.seed0 ?? '', seed1: e.target.value.toUpperCase(), adv: cfg.existingSeed?.adv ?? 0 } })} /></div>
                  <div className="field" style={{ width: 130 }}><label>大约已推进 Adv</label><NumInput value={cfg.existingSeed?.adv ?? 0} min={0} onChange={(v) => set({ existingSeed: { seed0: cfg.existingSeed?.seed0 ?? '', seed1: cfg.existingSeed?.seed1 ?? '', adv: v } })} /></div>
                </div>
              )}
            </div>
          </section>

          {/* 时序与判闪 */}
          <section className="gsec" data-tour="hunt-group-timing">
            <h2 className="gsec-t">时序与判闪</h2>
            <div className="grp">
              <div className="lrow">
                <span className="lrow-k"><span>delay 策略</span><small>按物种独立保存，每轮开始时冻结</small></span>
                <button className="sel soft" onClick={() => setDelayOpen(true)} data-testid="delay-btn">{STRATEGY[delay.strategy]} · 下轮 <b className="num">{delay.nextEstimate}</b></button>
              </div>
              <div className="lrow">
                <span className="lrow-k">
                  <label htmlFor="hunt-shiny-threshold">{starter ? '御三家判闪阈值' : '普通定点判闪阈值'}</label>
                  {/* SPEC-12: 关键词取决于目标物种，阈值来源及能否关闭取决于托管模式。 */}
                  <small>{threshold === 0 ? '自动 OCR 判闪已关闭。撞闪脚本和已配置的反查仍会执行。' : <>
                    {canStarter ? '「去吧/上吧」到战斗按钮' : '「出现了！」到「去吧/上吧」'}的间隔达到阈值时提示疑似闪光。{!starter && '设为 0 可关闭自动判闪。'}
                  </>}</small>
                </span>
                <NumInput key={starter ? 'starter' : 'ordinary'} id="hunt-shiny-threshold" className="soft" width={160} value={threshold} min={starter ? 0.05 : 0} max={300} step={0.05} suffix="秒" onChange={(v) => set(starter ? { starterShinyThresholdSec: v } : { shinyThresholdSec: v })} />
              </div>
              {/* SPEC-20: 普通定点和御三家共用开关，出闪时由后端长按截图键 5 秒。 */}
              <div className="lrow">
                <span className="lrow-k"><label htmlFor="hunt-auto-record-on-shiny">出闪自动录像</label><small>出闪后长按截图键 5 秒，保存过去 30 秒的录像。</small></span>
                <input id="hunt-auto-record-on-shiny" className="switch" type="checkbox" checked={cfg.autoRecordOnShiny} onChange={(e) => set({ autoRecordOnShiny: e.target.checked })} />
              </div>
              {!starter && (
                <>
                  {/* SPEC-21: 校正只更新当前帧，候选仍从相同 Seed 的原表选取。 */}
                  <div className="lrow">
                    <span className="lrow-k"><label htmlFor="hunt-search-range">搜索上限（从 Seed 第 0 帧起算）</label><small>包含第 0 帧和上限帧。校正后继续使用这张候选表。</small></span>
                    <NumInput id="hunt-search-range" className="soft" width={160} value={cfg.range} min={0} max={MAX_HUNT_SEARCH_RANGE} step={10000} suffix="帧" onChange={(v) => set({ range: Math.trunc(v) })} />
                  </div>
                  <div className="lrow">
                    <span className="lrow-k"><label htmlFor="hunt-reverse-window">反查窗口</label><small>已配置捕捉反查脚本时使用</small></span>
                    <NumInput id="hunt-reverse-window" className="soft" width={160} value={cfg.reverseWindow ?? 500} min={0} max={MAX_HUNT_REVERSE_WINDOW} suffix="帧" onChange={(v) => set({ reverseWindow: Math.trunc(v) })} />
                  </div>
                  {/* SPEC-05：触发帧落在等待上限时就能等待，覆盖整个搜索区间才可留空。 */}
                  <div className="lrow">
                    <span className="lrow-k"><span>最大等待</span><small>不选过帧脚本时，最大等待须大于或等于搜索上限。过场前需过帧或换队首时请选脚本</small></span>
                    <NumInput className="soft" width={160} value={cfg.maxWait} min={0} suffix="帧" onChange={(v) => set({ maxWait: v })} />
                  </div>
                  <div className="lrow">
                    <span className="lrow-k"><span>校正与补救</span><small>失败后{cfg.correction.onFail === 'reseed' ? `重测 Seed（${cfg.correction.reseedAttempts} 次）` : '进入下一轮'}</small></span>
                    <button className="sel soft" onClick={() => setCorrOpen(true)}>上限 {fmtInt(cfg.correction.maxAdv)} · {cfg.correction.attempts} 次</button>
                  </div>
                </>
              )}
            </div>
          </section>
        </div>

        <div className="cfg-col">
          {/* 玩家档案 SPEC-32: 启动时冻结任务档案，版本用于预检，两类 ID 用于结果的展示 PID。 */}
          <section className="gsec" role="group" aria-labelledby="hunt-profile-title" data-tour="hunt-group-profile">
            <h2 className="gsec-t" id="hunt-profile-title">玩家档案</h2>
            <div className={'grp' + (profileValid ? '' : ' missing')}>
              <div className="lrow">
                <label className="lrow-k" htmlFor="hunt-profile-version">游戏版本</label>
                <select id="hunt-profile-version" className="sel soft" value={profile.version}
                  onChange={(e) => setProfile({ version: e.currentTarget.value as TrainerProfile['version'] })}>
                  {Object.entries(HUNT_VERSION_LABELS).map(([version, label]) => <option key={version} value={version}>{label}</option>)}
                </select>
              </div>
              {(['tid', 'sid'] as const).map((key) => (
                <div className="lrow" key={key}>
                  <label className="lrow-k" htmlFor={`hunt-profile-${key}`}>{key === 'tid' ? '表 ID（TID）' : '里 ID（SID）'}</label>
                  <input id={`hunt-profile-${key}`} className="inp num soft" type="number" min={0} max={MAX_HUNT_TRAINER_ID} step={1}
                    value={Number.isFinite(profile[key]) ? profile[key] : ''} aria-describedby="hunt-profile-hint"
                    onChange={(e) => setProfile({ [key]: e.currentTarget.valueAsNumber })} />
                </div>
              ))}
              {!starter && (
                <div className="lrow">
                  <span className="lrow-k">
                    <label htmlFor="hunt-sync-mode">队首同步</label>
                    {syncEnabled && <small>选择存档中的队首状态，重开后以此为准。</small>}
                  </span>
                  <select className="sel soft" id="hunt-sync-mode" value={syncMode} onChange={(e) => set({ syncMode: e.target.value as HuntSyncMode })}>
                    <option value="off">关闭</option>
                    <option value="noSync">首位普通精灵（双表）</option>
                    <option value="sync">首位同步精灵（双表）</option>
                  </select>
                </div>
              )}
              {syncEnabled && (
                <div className="lrow">
                  <span className="lrow-k">
                    <label htmlFor="hunt-sync-nature">同步性格</label>
                    <small>同步表按队首同步精灵的性格筛选，非同步表继续使用目标筛选中的性格。</small>
                  </span>
                  <select className="sel soft" id="hunt-sync-nature" value={cfg.syncNature ?? ''} onChange={(e) => set({ syncNature: e.target.value })}>
                    <option value="">选择同步性格</option>
                    {natureOptions().map((option) => <option key={option.value} value={option.value}>{option.label}</option>)}
                  </select>
                </div>
              )}
            </div>
            <p id="hunt-profile-hint" className={'gnote' + (profileValid ? '' : ' warn-t')}>
              {profileValid ? '版本会拦截跨版本独占定点。TID/SID 仅影响展示 PID，不改变定点个体与闪光判定。' : HUNT_PROFILE_ERROR}
            </p>
          </section>

          {/* 眼睛识别 */}
          <section className="gsec" data-tour="hunt-group-eye">
            <h2 className="gsec-t">眼睛识别</h2>
            <div className={'grp grp-pad' + (eyeState === 'miss' ? ' missing' : '')}>
              <SeedConfigField
                scope="hunt.seed"
                label="Seed 配置"
                value={cfg.seedConfigId}
                fixedId={starter ? 'config_starter.json' : undefined}
                kinds={['normal']}
                onChange={(id) => set({ seedConfigId: id })}
              />
            </div>
          </section>

          {/* 脚本 */}
          <section className="gsec" data-tour="hunt-group-scripts">
            <h2 className="gsec-t">脚本</h2>
            <div className={'grp' + (scriptStep === 'miss' ? ' missing' : '')}>
              {starter ? (
                <div className="grp-pad"><div className="callout"><I.lock s={15} /><span>已绑定内置御三家测种与反查脚本（与脚本库 bdsp-starter-reverse 0.0.5 一致），无需过帧或撞闪脚本。在目标前固定 200 帧启用 Timeline，在目标前 delay 帧按 A → 上 → A 选择。</span></div></div>
              ) : (
                <div className="slots">
                  {scriptSlots.map(([slot, label, cat]) => {
                    const it = byId(slot);
                    const required = it?.required;
                    const missing = required && it?.status === 'missing';
                    return (
                      <div key={slot} className={'slot ' + (missing ? 'missing ' : '') + (focusSlot?.slot === slot ? 'focus' : '')} key-seq={focusSlot?.seq} data-slot={slot}>
                        <div className="lbl">
                          <b>{label}</b>
                          {required ? <span className={'tag ' + (missing ? 'warn' : 'req')}>{missing ? '缺少 · 必需' : '必需'}</span> : <span className="tag req">可选</span>}
                        </div>
                        <ScriptPicker value={cfg.scripts[slot]} onChange={(v) => setScript(slot, v)} category={cat} autoOpen={focusSlot?.slot === slot ? focusSlot.seq : undefined} testId={'pick-' + slot} missing={missing} />
                        {it?.why && <span className="why">{it.why}</span>}
                        {slot === 'reverse' && !cfg.scripts.reverse && <span className="why warn-t">不选则不出闪时不反查，也不会产生 delay 样本</span>}
                      </div>
                    );
                  })}
                </div>
              )}
              {!starter && <button className="lrow lrow-btn" onClick={() => { setFocusSlot(null); setAdv(!adv); }} aria-expanded={adv}>
                <span className="lrow-k">过场与逃跑续搜</span><I.chevron s={14} className="lrow-chev" style={{ transform: adv ? 'rotate(90deg)' : undefined }} />
              </button>}
              {adv && !starter && (
                <div className="slots">
                  <div data-slot="transition" className={'slot ' + (slotMissing('transition') ? 'missing ' : '') + (focusSlot?.slot === 'transition' ? 'focus' : '')}>
                    <div className="lbl"><b>过场脚本</b><span className={'tag ' + (slotMissing('transition') ? 'warn' : 'req')}>{byId('transition')?.required ? '必需' : '可选'}</span></div>
                    <ScriptPicker value={cfg.scripts.transition} onChange={(v) => setScript('transition', v)} category="transition" autoOpen={focusSlot?.slot === 'transition' ? focusSlot.seq : undefined} missing={slotMissing('transition')} />
                    <span className="why">{huntTransitionHint(cfg.transitionReserve)}</span>
                  </div>
                  <div data-slot="escape" className={'slot ' + (slotMissing('escape') ? 'missing ' : '') + (focusSlot?.slot === 'escape' ? 'focus' : '')}>
                    {/* SPEC-19: 未选脚本不触发逃跑，选中后才由正式预检校验脚本。 */}
                    <div className="lbl"><label className="chk"><input type="checkbox" checked={cfg.escapeContinue} onChange={(e) => set({ escapeContinue: e.target.checked })} /><b>逃跑续搜</b></label>{cfg.escapeContinue && <span className={'tag ' + (slotMissing('escape') ? 'warn' : 'req')}>{byId('escape')?.required ? '必需' : '可选'}</span>}</div>
                    {cfg.escapeContinue && <ScriptPicker value={cfg.scripts.escape} onChange={(v) => setScript('escape', v)} category="escape" autoOpen={focusSlot?.slot === 'escape' ? focusSlot.seq : undefined} missing={slotMissing('escape')} />}
                    <span className="why">{threshold === 0 ? '开启逃跑续搜需要将判闪阈值设为大于 0。' : cfg.escapeContinue && !cfg.scripts.escape ? '未选择逃跑脚本时按反查配置收尾。' : '明确未出闪且还有后续候选时，逃跑并在本轮继续搜索'}</span>
                  </div>
                  <TransitionConfigSlot id={cfg.transitionConfigId} configs={seedCfgs} focusSeq={focusSlot?.slot === 'transitionConfig' ? focusSlot.seq : undefined} onSelect={(id) => set({ transitionConfigId: id || undefined })} />
                </div>
              )}
            </div>
            {/* SPEC-09: 同步切换与特殊遭遇沿用原版槽位和调用参数。 */}
            {syncEnabled && <p className="gnote">切换队首时复用过帧脚本并注入 <code>$精灵切换开关 = 1</code>。红圣菇／美梦神共用撞闪脚本，自动注入 <code>_瞬移精灵槽位</code>。</p>}
            {!starter && hasLegacySyncSlots && <p className="gnote">旧同步槽已保留在配置文件中，运行时使用过帧和撞闪槽。</p>}
          </section>

          {/* 启动检查：完整列表常显，底部操作栏只给摘要 */}
          <section className="gsec" data-tour="hunt-group-checks">
            <h2 className="gsec-t">启动检查<span className="gsec-aside">{({ script: '从测种脚本开始', capture: '直接捕获 Seed', correction: '从校正开始' } as const)[cfg.start]}</span></h2>
            {otherTask && <div className="callout warn gsec-callout">另一个自动任务正在运行。</div>}
            {preflightError && <div className="callout warn gsec-callout" role="alert">{preflightError}<button className="btn sm" onClick={() => setPreflightAttempt((value) => value + 1)}>重试检查</button></div>}
            <div className="grp checks" data-testid="preflight">
              {shownChecks.map((p) => (
                <div className="check" key={p.id}>
                  <span className="ic">{p.status === 'ok' ? <I.check s={14} className="good-t" /> : p.status === 'warn' || !p.required ? <I.info s={14} className="dim" /> : <I.warn s={14} className="warn-t" />}</span>
                  <span className="t">
                    <span className="ck-l">{p.label}{!p.required && <span className="dim">（可选）</span>}</span>
                    {/* SPEC-15：网关把模板与识别框的像素差写在 why，多项缺失也要逐行给出原因。 */}
                    <small className={p.status === 'missing' ? 'issue' : undefined} title={p.detail ?? (p.status === 'missing' ? p.why : undefined)}>{p.detail ?? (p.status === 'missing' ? p.why : undefined)}</small>
                  </span>
                  {p.status !== 'ok' && (p.fix || p.id === 'transitionConfig') && <button className={'btn xs ' + (p.required ? 'fix' : 'ghost')} onClick={() => fixItem(p)} data-fix={p.id}>{p.required ? '去补齐' : '设置'}</button>}
                </div>
              ))}
            </div>
          </section>
        </div>
      </div>

      {/* 底部操作栏：缺项摘要、运行次数、开始 */}
      <div className="actionbar" data-tour="hunt-actionbar">
        {miss.length > 0 ? (
          <div className="blocker" data-testid="blocker">
            <span className="ab-ic"><I.warn s={14} /></span>
            <span className="ab-t">
              <b>{miss.length === 1 ? `还差 1 项：${miss[0].label}` : `还差 ${miss.length} 项`}</b>
              <small>{miss.length === 1 && miss[0].detail && miss[0].why && miss[0].why !== miss[0].detail ? miss[0].why : readyCount > 0 ? `其余 ${readyCount} 项已就绪` : '补齐后即可开始'}</small>
            </span>
            {miss.length === 1 && (miss[0].fix || miss[0].id === 'transitionConfig') && <button className="btn link" onClick={() => fixItem(miss[0])} data-testid="blocker-fix">去补齐</button>}
          </div>
        ) : (
          <div className="ab-status">
            <span className={'dot ' + (idleStatus === '启动条件已就绪' ? 'ok' : otherTask || preflightError || !profileValid ? 'warn' : 'busy')} />
            <span className="ab-t"><b>{idleStatus}</b><small>启动成功后自动保存当前配置</small></span>
          </div>
        )}
        <span className="sp" />
        <div className="ab-loop" role="group" aria-label="运行次数">
          <Seg value={cfg.loop.kind} onChange={(k) => set({ loop: k === 'count' ? { kind: 'count', count: (cfg.loop as any).count ?? 10 } : { kind: k } as any })} options={[{ v: 'once', l: '单次' }, { v: 'count', l: '指定次数' }, { v: 'infinite', l: '无限循环' }]} />
          {cfg.loop.kind === 'count' && <NumInput width={88} value={cfg.loop.count} min={1} max={9999} suffix="轮" onChange={(v) => set({ loop: { kind: 'count', count: v } })} />}
        </div>
        <button className="btn primary lg" disabled={miss.length > 0 || starting || saving || checkedConfig !== cfg || !!preflightError || otherTask || !profileValid} onClick={start} data-testid="start" data-tour="hunt-start" title={miss.length ? `还差：${miss.map((m) => m.label).join('、')}` : undefined}>
          {starting ? <Spinner /> : <I.play s={15} />}
          开始{starter ? '御三家全自动' : ''}
        </button>
      </div>
      {delayOpen && <HuntDelayModal delay={delay} species={cfg.target.species} starter={starter} previewDelay={previewDelay}
        onClose={() => setDelayOpen(false)}
        onSamplesChanged={() => setPreflightAttempt((value) => value + 1)}
        onChange={(next) => setCfg(applyHuntDelayUpdates(cfg, [{ species: cfg.target.species, starter, delay: next }]))} />}
      {corrOpen && <CorrectionModal cfg={cfg} onClose={() => setCorrOpen(false)} onChange={(c) => set({ correction: c.correction, transitionReserve: c.transitionReserve })} />}
    </div>
  );
}

function TargetEditor({ cfg, set, missing }: { cfg: HuntConfig; set: (p: Partial<HuntConfig>) => void; missing?: boolean }) {
  const [picking, setPicking] = useState(false);
  const [editing, setEditing] = useState<{ index: number | null; value: TargetFilter } | null>(null);
  const t = cfg.target;
  const sp = speciesById.get(t.species);
  const opts = useMemo(() => speciesOptions(), []);
  const setGroups = (groups: TargetFilter[]) => set({ target: { ...t, groups } });
  return (
    <>
      <div className={'grp tgt' + (missing ? ' missing' : '')} data-testid="target-editor">
        <div className="lrow tgt-sp">
          <span className="tgt-tile"><Sprite id={t.species} /></span>
          <div className="lrow-k">
            {picking ? (
              <SearchSelect
                value={t.species}
                options={opts}
                autoOpen
                width={220}
                ariaLabel="更换目标精灵"
                placeholder="名称片段或图鉴号"
                testId="species-search"
                onChange={(v) => set({ target: { species: v, groups: t.groups }, starterAuto: isStarter(v) ? cfg.starterAuto : false })}
                onClose={() => setPicking(false)}
              />
            ) : (
              <b className="tgt-name" data-testid="target-name">{targetSummary(t)}</b>
            )}
            <small className="num">#{String(t.species).padStart(3, '0')}{sp ? ` · Lv.${sp.level} · ${sp.flawless ? `保底 ${sp.flawless}V` : '无保底 V'}` : ''}</small>
          </div>
          <button className="btn ghost sm" onClick={() => setPicking(true)} disabled={picking} data-testid="change-species">更换<I.chevron s={13} /></button>
        </div>
        <ol className="tgt-groups" data-testid="target-groups">
          {t.groups.map((g, i) => (
            <li key={i} className="lrow tgt-g" data-testid="target-group">
              <span className="tgt-n">条件组 {i + 1}</span>
              <span className="tgt-parts">
                {groupParts(g).map((p) => (
                  <span key={p.k} className={'tgt-p ' + (p.k === 'shiny' && isShinyFilter(g.shiny) ? 'gold' : '')}>
                    {p.k !== 'shiny' && p.k !== 'natures' && <em>{p.label}</em>}
                    {p.text}
                  </span>
                ))}
              </span>
              <button className="btn ghost xs" onClick={() => setEditing({ index: i, value: g })} data-testid="edit-group"><I.sliders s={12} />编辑</button>
              <button
                className="btn ghost xs"
                disabled={t.groups.length <= 1}
                title={t.groups.length <= 1 ? '至少保留 1 组条件' : '删除这组条件'}
                onClick={() => setGroups(t.groups.filter((_, j) => j !== i))}
                data-testid="del-group"
              >
                <I.x s={12} />删除
              </button>
            </li>
          ))}
        </ol>
        <div className="lrow">
          <button className="btn link" onClick={() => setEditing({ index: null, value: emptyGroup() })} data-testid="add-group"><I.plus s={14} />添加条件组</button>
        </div>
      </div>
      <p className="gnote">{RULE_TEXT}。一次任务只刷一种宝可梦；换精灵时保留已有条件组。</p>
      {editing && (
        <FilterModal
          species={t.species}
          index={editing.index ?? t.groups.length}
          isNew={editing.index === null}
          value={editing.value}
          onClose={() => setEditing(null)}
          onChange={(f) => setGroups(editing.index === null ? [...t.groups, f] : t.groups.map((g, j) => (j === editing.index ? f : g)))}
        />
      )}
    </>
  );
}

function RangePair({ lo, hi, min, max, onChange, nullable, label }: { lo: number | null; hi: number | null; min: number; max: number; nullable?: boolean; label: string; onChange: (lo: number | null, hi: number | null) => void }) {
  const cell = (v: number | null, which: 'lo' | 'hi') => {
    const ph = which === 'lo' ? String(min) : String(max);
    return (
      <input
        className="inp sm num"
        inputMode="numeric"
        aria-label={`${label}${which === 'lo' ? '最小' : '最大'}`}
        placeholder={nullable ? '不限' : ph}
        value={v ?? ''}
        onChange={(e) => {
          const raw = e.target.value.replace(/[０-９]/g, (c) => String.fromCharCode(c.charCodeAt(0) - 0xfee0)).replace(/[^\d]/g, '');
          const n = raw === '' ? null : Math.max(min, Math.min(max, Number(raw)));
          const val = n === null && !nullable ? (which === 'lo' ? min : max) : n;
          which === 'lo' ? onChange(val, hi) : onChange(lo, val);
        }}
      />
    );
  };
  return (
    <span className="rp">
      {cell(lo, 'lo')}
      <span className="dim">–</span>
      {cell(hi, 'hi')}
    </span>
  );
}

export function FilterModal({ species, index, isNew, value, onChange, onClose, characteristics = DESKTOP_CHARACTERISTICS }: {
  species: number;
  index: number;
  isNew: boolean;
  value: TargetFilter;
  onChange: (f: TargetFilter) => void;
  onClose: () => void;
  characteristics?: string[][];
}) {
  const [f, setF] = useState<TargetFilter>(value);
  const sp = speciesById.get(species);
  const ivMin = f.ivMin ?? [0, 0, 0, 0, 0, 0];
  const ivMax = f.ivMax ?? [31, 31, 31, 31, 31, 31];
  const stMin = f.statMin ?? [null, null, null, null, null, null];
  const stMax = f.statMax ?? [null, null, null, null, null, null];
  const height = f.height ?? [SIZE_RANGE.min, SIZE_RANGE.max];
  const weight = f.weight ?? [SIZE_RANGE.min, SIZE_RANGE.max];
  const natOpts = useMemo(() => natureOptions().map((o) => ({ value: o.value, label: o.label })), []);
  const chOpts = useMemo(() => characteristicOptions(characteristics).map(({ id, label, stat }) => ({
    value: String(id), label, group: `最高项：${STATS[stat]}`,
  })), [characteristics]);
  const setAt = <T,>(arr: T[], i: number, v: T) => arr.map((x, j) => (j === i ? v : x));
  const preview = groupParts(f);
  return (
    <Modal
      title={`${isNew ? '添加' : '编辑'}第 ${index + 1} 组条件 · ${spName(species)}`}
      onClose={onClose}
      width={640}
      footer={
        <>
          <span className="dim ellipsis" style={{ marginRight: 'auto', fontSize: 12, minWidth: 0 }} title={preview.map((p) => p.text).join(' · ')}>同组全部满足：{preview.map((p) => p.text).join(' · ')}</span>
          <button className="btn ghost" onClick={onClose}>取消</button>
          {/* SPEC-09: 确认提交时清除 0–255 全范围身高/体重，避免旧草稿残留无效体型字段。 */}
          <button className="btn primary" onClick={() => { onChange(normalizeTargetFilter(f)); onClose(); }} data-testid="group-ok">{isNew ? '添加' : '确定'}</button>
        </>
      }
    >
      <div className="col fm" style={{ gap: 16 }} data-testid="filter-modal">
        <div className="field">
          <label>异色</label>
          <Seg value={f.shiny ?? 'any'} onChange={(v) => setF({ ...f, shiny: v })}
            options={(['either', 'star', 'square', 'none', 'any'] as const).map((v) => ({ v, l: v === 'any' ? '不限' : SHINY_TEXT[v] }))} />
        </div>
        <div className="fields">
          <div className="field">
            <label htmlFor="hunt-filter-ability">特性</label>
            <select id="hunt-filter-ability" className="sel" value={f.ability ?? 'any'}
              onChange={(event) => setF({ ...f, ability: event.target.value === 'any' ? 'any' : Number(event.target.value) as 0 | 1 | 2 })}>
              {(['any', 0, 1, 2] as const).map((value) => <option key={value} value={value}>{ABILITY_TEXT[value]}</option>)}
            </select>
          </div>
          <div className="field">
            <label htmlFor="hunt-filter-gender">性别</label>
            <select id="hunt-filter-gender" className="sel" value={f.gender ?? 'any'}
              onChange={(event) => setF({ ...f, gender: event.target.value as TargetFilter['gender'] })}>
              {(['any', 'male', 'female', 'genderless'] as const).map((value) => <option key={value} value={value}>{GENDER_TEXT[value]}</option>)}
            </select>
          </div>
        </div>
        <div className="field">
          <label>性格 <span className="dim">选中任一即可；不选表示不限</span></label>
          {/* SPEC-21：与自动搜索按相同的性格名勾选，未改动该项时保留旧档原文。 */}
          <SearchMulti value={f.natures?.map((name) => name.trim()) ?? []} options={natOpts} onChange={(v) => setF({ ...f, natures: v })} placeholder="输入性格片段，例如「胆」" testId="nature-multi" />
        </div>
        <div className="field">
          <label>个性 <span className="dim">由最高个体值决定；选中任一即可</span></label>
          <SearchMulti value={filterCharacteristicIds(f).map(String)} options={chOpts} onChange={(values) => {
            const ids = values.map(Number);
            setF({ ...f, characteristicIds: ids, characteristics: ids.flatMap((id) => characteristicName(id) ?? []) });
          }} placeholder="输入个性片段，例如「喜欢」" testId="char-multi" />
        </div>
        <div className="field">
          <label>个体值 IV <span className="dim">每项 {IV_RANGE.min}–{IV_RANGE.max}</span><span className="sp" /><button className="btn ghost xs" onClick={() => setF({ ...f, ivMin: undefined, ivMax: undefined })}>重置</button></label>
          <div className="statgrid">
            {STATS.map((n, i) => (
              <label key={n}>
                <span>{n}</span>
                <RangePair label={`${n} IV`} lo={ivMin[i]} hi={ivMax[i]} min={IV_RANGE.min} max={IV_RANGE.max} onChange={(lo, hi) => setF({ ...f, ivMin: setAt(ivMin, i, lo ?? 0), ivMax: setAt(ivMax, i, hi ?? 31) })} />
              </label>
            ))}
          </div>
        </div>
        <div className="field">
          <label>能力值 <span className="dim">实际数值 {STAT_RANGE.min}–{STAT_RANGE.max}，按 Lv.{sp?.level ?? '?'}、努力值 0 和性格修正计算；留空表示不限</span><span className="sp" /><button className="btn ghost xs" onClick={() => setF({ ...f, statMin: undefined, statMax: undefined })}>重置</button></label>
          <div className="statgrid">
            {STATS.map((n, i) => (
              <label key={n}>
                <span>{n}</span>
                <RangePair label={`${n} 能力值`} nullable lo={stMin[i]} hi={stMax[i]} min={STAT_RANGE.min} max={STAT_RANGE.max} onChange={(lo, hi) => setF({ ...f, statMin: setAt(stMin, i, lo), statMax: setAt(stMax, i, hi) })} />
              </label>
            ))}
          </div>
        </div>
        <div className="fields">
          <div className="field">
            <label>身高 <span className="dim">{SIZE_RANGE.min}–{SIZE_RANGE.max}</span></label>
            {/* SPEC-09: 回到 0–255 全范围时移除字段，避免误触发同步体型双表筛选。 */}
            <RangePair label="身高" lo={height[0]} hi={height[1]} min={SIZE_RANGE.min} max={SIZE_RANGE.max} onChange={(lo, hi) => setF(normalizeTargetFilter({ ...f, height: normalizeSizeRange(lo, hi) }))} />
          </div>
          <div className="field">
            <label>体重 <span className="dim">{SIZE_RANGE.min}–{SIZE_RANGE.max}</span></label>
            <RangePair label="体重" lo={weight[0]} hi={weight[1]} min={SIZE_RANGE.min} max={SIZE_RANGE.max} onChange={(lo, hi) => setF(normalizeTargetFilter({ ...f, weight: normalizeSizeRange(lo, hi) }))} />
          </div>
        </div>
      </div>
    </Modal>
  );
}

/** 运行中的目标条件卡：标出本轮锁定候选满足的组 */
function TargetRunCard({ target, matched }: { target: HuntConfig['target']; matched?: number[] }) {
  return (
    <div className="card" data-testid="target-run">
      <div className="card-h"><h3>目标 · {targetSummary(target)}</h3><span className="sp" /><span className="dim" style={{ fontSize: 11.5 }}>{RULE_TEXT}</span></div>
      <div className="card-b col" style={{ gap: 6 }}>
        {target.groups.map((g, i) => {
          const hit = matched?.includes(i);
          return (
            <div key={i} className={'tgt-g sm ' + (hit ? 'hit' : '')}>
              <span className="tgt-n">第 {i + 1} 组</span>
              <span className="tgt-parts">{groupParts(g).map((p) => <span key={p.k} className={'tgt-p ' + (p.k === 'shiny' && isShinyFilter(g.shiny) ? 'gold' : '')}>{p.k !== 'shiny' && p.k !== 'natures' && <em>{p.label}</em>}{p.text}</span>)}</span>
              {hit && <span className="tag good" style={{ marginLeft: 'auto' }}><I.check s={10} />锁定候选满足</span>}
            </div>
          );
        })}
        <span className="dim" style={{ fontSize: 11.5 }}>本轮开始时冻结；修改条件从下一轮生效。</span>
      </div>
    </div>
  );
}

function CorrectionModal({ cfg, onChange, onClose }: { cfg: HuntConfig; onChange: (c: Pick<HuntConfig, 'correction' | 'transitionReserve'>) => void; onClose: () => void }) {
  const [c, setC] = useState(cfg.correction);
  const [res, setRes] = useState(cfg.transitionReserve);
  // SPEC-03/10：沿用原版整数输入范围。旧档可能保留更大的校正上限或 0 次，失焦不能改写这些值。
  const attemptsRange = (saved: number) => ({ min: Math.min(1, saved), max: Math.max(2_147_483_647, saved) });
  return (
    <Modal title="校正与补救" onClose={onClose} width={480} footer={<><button className="btn ghost" onClick={onClose}>取消</button><button className="btn primary" onClick={() => { onChange({ correction: c, transitionReserve: res }); onClose(); }}>确定</button></>}>
      <div className="col" style={{ gap: 12 }}>
        <div className="field"><label htmlFor="hunt-correction-limit">校正帧数上限</label><NumInput id="hunt-correction-limit" value={c.maxAdv} min={0} max={Math.max(1_000_000, cfg.correction.maxAdv)} step={10000} suffix="帧" onChange={(v) => setC({ ...c, maxAdv: Math.trunc(v) })} /><span className="hint">普通过帧量超过上限时重测 Seed。过场后需补过帧且超限时直接进入下一轮。</span></div>
        <div className="field"><label htmlFor="hunt-correction-attempts">普通校正最多尝试</label><NumInput id="hunt-correction-attempts" value={c.attempts} {...attemptsRange(cfg.correction.attempts)} suffix="次" onChange={(v) => setC({ ...c, attempts: Math.trunc(v) })} /></div>
        <div className="field"><label>连续失败后</label><Seg value={c.onFail} onChange={(v) => setC({ ...c, onFail: v })} options={[{ v: 'reseed', l: '重测 Seed，留在本轮' }, { v: 'nextRound', l: '直接进入下一轮' }]} /></div>
        {c.onFail === 'reseed' && <div className="field"><label htmlFor="hunt-reseed-attempts">重测 Seed 最多</label><NumInput id="hunt-reseed-attempts" value={c.reseedAttempts} {...attemptsRange(cfg.correction.reseedAttempts)} suffix="次" onChange={(v) => setC({ ...c, reseedAttempts: Math.trunc(v) })} /><span className="hint">本轮只补救一次。连续 5 次测种失败仍会停机。</span></div>}
        <div className="field"><label>过场预留帧数</label><NumInput value={res} min={0} step={10000} suffix="帧" onChange={setRes} /><span className="hint">{huntTransitionHint(res)}</span></div>
      </div>
    </Modal>
  );
}

// ════════════════════════════ 运行 ════════════════════════════
export function HuntRun({ cfg, saveDelay }: { cfg: HuntConfig; saveDelay: (update: HuntDelayUpdate) => Promise<HuntConfig> }) {
  const task = useStore((s) => s.task)!;
  const [delayOpen, setDelayOpen] = useState(false);
  const starter = task.kind === 'starter';
  const s = task.summary;
  const threshold = s?.frozen.shinyThresholdSec ?? huntShinyThreshold(cfg, starter);
  const phases = starter ? STARTER_PHASES : threshold > 0 ? HUNT_PHASES : HUNT_PHASES.filter((item) => !item.k.includes('ocr'));
  const target = s?.frozen.target ?? cfg.target;
  const species = s?.frozen.species ?? target.species;
  // SPEC-08/09: 首轮冻结前可能已收到其他窗口的事件，只观察当前物种与任务模式，避免覆盖样本编辑结果。
  const est = useStore(({ delayEstimate: estimate }) => estimate?.species === species && estimate.starter === starter ? estimate : null);
  const profile = huntDelay(cfg, starter, undefined, species);
  // SPEC-09：普通和托管可共用策略，但未必共用估算。首轮采用实际冻结的样本桶读数，
  // 保存回执只覆盖请求之前的旧事件，新事件（包括另一窗口改固定值）一到就取代回执。
  const [receipt, setReceipt] = useState<{ observed: typeof est; round: number; value: number; reason: string }>();
  const current = receipt?.round === task.round && receipt.observed === est ? receipt : undefined;
  const nextEstimate = current?.value ?? est?.nextEstimate ?? s?.frozen.delay ?? profile.nextEstimate;
  const nextReason = current?.reason ?? (est ? '已按最新设置和样本估算，下轮生效' : undefined);
  const delay = { ...profile, nextEstimate };
  const p = task.progress;
  const loopText = task.loop.kind === 'infinite' ? '无限循环' : task.loop.kind === 'count' ? `共 ${task.loop.count} 轮` : '单次';
  const stopped = task.status === 'stopped';

  const nowText = useMemo(() => {
    if (stopped) return undefined;
    if (taskStopping(task)) return '正在停止…';
    switch (task.phase) {
      case 'capture': return task.capture ? `正在捕获 Seed：眨眼 ${task.capture.done}/${task.capture.total}` : '正在捕获 Seed';
      case 'correction': return task.capture ? `正在校正：眨眼 ${task.capture.done}/${task.capture.total}` : task.phaseLabel;
      case 'reseed': return task.capture ? `正在补救重测 Seed：眨眼 ${task.capture.done}/${task.capture.total}` : task.phaseLabel;
      case 'waitTrigger': return p ? `等待 RNG 推进到触发帧 ${fmtInt(p.triggerAdv)}，届时运行撞闪脚本` : '等待触发帧';
      case 'starterDialog': return `${task.phaseLabel}${task.attempt ? `（OCR 确认点 ${task.attempt}/${task.of}）` : ''}`;
      default: return task.phaseLabel;
    }
  }, [task, p, stopped]);

  const headline = (() => {
    if (taskStopping(task)) return { what: '正在停止', sub: '等待任务确认' };
    if (task.phase === 'waitTrigger' || task.phase === 'starterDialog') return { what: starter ? '等待选择时机' : '等待触发帧', sub: starter ? '到点自动按 A → 上 → A' : `到点运行 ${cfg.scripts.shiny ?? '撞闪脚本'}` };
    if (task.phase === 'capture') return { what: '捕获 Seed', sub: task.capture ? `眨眼 ${task.capture.done}/${task.capture.total}` : '' };
    if (task.phase === 'correction') return { what: '校正推进', sub: task.capture ? `眨眼 ${task.capture.done}/${task.capture.total}` : task.phaseLabel };
    if (task.phase === 'reseed') return { what: '补救重测 Seed', sub: task.capture ? `眨眼 ${task.capture.done}/${task.capture.total}` : '' };
    return { what: task.phaseLabel, sub: '' };
  })();

  const onFix = useCallback((a: any) => {
    if (a.kind === 'openThreshold') {
      dismissTask();
      setTimeout(() => toast('判闪阈值位于「时序与判闪」', 'info'), 100);
      return;
    }
    if (a.kind === 'pickScript' || a.kind === 'addTarget' || a.kind === 'enterSeed') dismissTask();
    requestFix(a);
  }, []);

  return (
    <div className="page run" data-testid="hunt-run">
      <div className="page-h" style={{ marginBottom: 0 }}>
        <Sprite id={species} />
        <h1>{starter ? '御三家全自动' : '定点乱数'} · {spName(species)}</h1>
        <span className="tag gold" title={target.groups.map((g, i) => `第 ${i + 1} 组：${groupParts(g).map((x) => x.text).join(' · ')}`).join('\n')} data-testid="run-target">{target.groups.length} 组条件</span>
        <span className="tag">{loopText}</span>
        <span className="tag">第 {task.round} 轮</span>
        <span className="sp" />
        {stopped ? null : (
          <button className="btn danger" onClick={stopTask} disabled={taskStopping(task)} data-testid="stop">
            {taskStopping(task) ? <Spinner /> : <I.stop s={13} />}
            {taskStopping(task) ? '正在停止…' : task.status === 'preparing' ? '取消准备' : '停止'}
          </button>
        )}
      </div>

      {stopped && task.report && <StopReportCard report={task.report} onBackToConfig={dismissTask} onFix={onFix} />}
      <StoppingNote task={task} />

      {!stopped && (
        <section className={'card'} style={{ overflow: 'hidden' }}>
          <div className={'now ' + (taskStopping(task) ? 'stopping' : '')}>
            <div className="col" style={{ gap: 6 }}>
              <div className="eyebrow">
                <span>本轮正在</span>
                {task.researched && <span className="tag link">同轮重新搜索 ×{s?.researchCount ?? 1}</span>}
              </div>
              <div className="what" data-testid="headline">{headline.what}<small>{headline.sub}</small></div>
            </div>
            {p ? <Countdown task={task} label={starter ? '距选择精灵 · 预计' : '距撞闪脚本启动 · 预计'} /> : task.capture && isBlinkPhase(task.phase) ? <div className="big mono"><small>眨眼</small>{task.capture.done}/{task.capture.total}</div> : null}
          </div>
          <div style={{ padding: '0 18px 12px' }}>
            <PhaseStrip phases={phases} phase={task.phase} startSkip={task.startPoint === 'capture' ? 1 : task.startPoint === 'correction' ? 4 : undefined} />
          </div>
          {p && s && (
            <div style={{ padding: '0 18px 10px' }}>
              <AdvAxis p={p} delay={s.frozen.delay} waitFrames={s.frozen.scriptWaitFrames} triggerLabel={starter ? '按 A 选择' : '启动撞闪脚本'} />
            </div>
          )}
          <dl className="metrics" style={{ margin: 0 }}>
            <div className="metric"><dt>当前 Adv</dt><dd className="num sig">{fmtInt(p?.currentAdv)}</dd></div>
            <div className="metric"><dt>触发帧 <span title="目标 Adv − 本轮 delay − _闪帧" className="dim"><I.info s={11} /></span></dt><dd className="num" style={{ color: 'var(--link)' }}>{fmtInt(p?.triggerAdv)}</dd></div>
            <div className="metric"><dt>目标 Adv</dt><dd className="num gold">{fmtInt(p?.targetAdv ?? task.locked?.adv)}</dd></div>
            <div className="metric"><dt>距触发</dt><dd className="num">{p ? fmtInt(Math.max(0, p.triggerAdv - p.currentAdv)) : '—'}<small>帧</small></dd></div>
          </dl>
        </section>
      )}

      <div className="run-grid">
        <div className="col" style={{ gap: 12 }}>
          <div className="card">
            <div className="card-h">
              <h3>第 {task.round} 轮经过</h3>
              <span className="sp" />
              <button className="btn link sm" onClick={() => setState((st) => ({ ui: { ...st.ui, modal: 'log', logContext: { runId: task.runId, round: task.round } } }))}>本轮完整日志</button>
            </div>
            <Timeline items={task.timeline} nowText={nowText} />
          </div>
          <RecentRounds task={task} />
        </div>
        <div className="col" style={{ gap: 12 }}>
          {task.locked && <CandidateCard c={task.locked} title="本轮锁定的目标" note={task.researched ? '重新搜索后' : undefined} />}
          <TargetRunCard target={target} matched={task.locked?.matchedGroups} />
          <FrozenCard task={task} nextEstimate={nextEstimate} nextReason={nextReason} onOpenDelay={() => setDelayOpen(true)} />
          <div className="card">
            <div className="card-h"><h3>本轮 Seed</h3></div>
            <div className="card-b"><dl className="kv" style={{ margin: 0 }}>
              <dt>Seed</dt><dd><SeedLine s0={s?.seed0} s1={s?.seed1} /></dd>
              <dt>候选</dt><dd className="num">{task.searchSnapshot ? `${task.searchSnapshot.rawCount} 个匹配 · ${task.searchSnapshot.reachableCount} 个可触发` : `${s?.candidateCount ?? '—'} 个符合条件`}</dd>
              <dt>判闪阈值</dt><dd className="num">{shinyThresholdText(threshold)}</dd>
              {starter && <><dt>可调整</dt><dd className="dim" style={{ fontSize: 12 }}>运行中可保存 delay 策略。眼睛 ROI、匹配阈值与判闪阈值可在停止后修改。</dd></>}
            </dl></div>
          </div>
        </div>
      </div>
      {delayOpen && <HuntDelayModal delay={delay} species={species} starter={starter} frozenDelay={s?.frozen.delay}
        sampleRevision={s?.endedAt ?? task.round} saveImmediately onClose={() => setDelayOpen(false)}
        onSamplesChanged={(next) => {
          if (next) setReceipt({ observed: est, round: task.round, value: next.nextEstimate, reason: '按更新后的样本估算，下轮生效' });
        }}
        onChange={async (next) => {
          const saved = await saveDelay({ species, starter, delay: next });
          const confirmed = huntDelay(saved, starter, undefined, species);
          setReceipt({ observed: est, round: task.round, value: confirmed.nextEstimate, reason: '已保存策略，下轮生效' });
          toast('已保存 delay 设置', 'good');
        }} />}
    </div>
  );
}

export { phaseName, normSeed, getState };
