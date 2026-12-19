import { errorText } from '../lib/frames';
import { useEffect, useRef, useState, type ReactNode } from 'react';
import type { NamingResult, PreflightItem, TidConfig, TidRow } from '../contract/types';
import { TidIdTable, TidRows, type TidTableSeed } from './TidIdTable';
import { api, clearFix, dismissTask, missingRequired, preflightItems, taskStopping, requestFix, toast, useStore, shallow, navigate, openLog } from '../store';
import { I, Spinner } from '../ui/icons';
import { NumInput, Seg } from '../ui/common';
import { ScriptPicker } from '../ui/ScriptPicker';
import { SeedConfigField } from '../ui/SeedConfigEditor';
import { fmtDateTime, fmtDuration, fmtInt, tid6 } from '../lib/format';
import { AdvAxis, ControllerNeutralInfo, Countdown, PhaseStrip, phaseProgress, RunBar, SeedLine, StopReportCard, TID_PHASES, Timeline, RecentRounds } from '../ui/run';

type TidView = 'run' | 'config' | 'id-table';
// SPEC-22: Adv 范围含上限，和自动流程预检一致；六位目标号码另有自己的上限。
const TID_MAX = 1_000_000_000;

// App unmounts each page on navigation. The renderer keeps unsaved edits until it closes.
let draft: TidConfig | null = null;
let saved: TidConfig | null = null;
let targetInput = '';
let savePending: Promise<void> | null = null;
let handledHandoff: number | undefined;

export function TidPage() {
  const task = useStore((s) => s.task);
  const nav = useStore((s) => s.nav);
  const [cfg, setCfg] = useState(draft);
  const [persisted, setPersisted] = useState(saved);
  const [saving, setSaving] = useState(!!savePending);
  const [loadError, setLoadError] = useState('');
  const [attempt, setAttempt] = useState(0);
  const connected = useStore((s) => s.connected);
  const hasTidRun = task?.kind === 'tid';
  const defaultView = () => hasTidRun ? 'run' : 'config';
  const [view, setView] = useState<TidView>(defaultView);
  const tidRunId = hasTidRun ? task.runId : undefined;
  useEffect(() => { if (tidRunId) setView('run'); }, [tidRunId]);
  const [handoff, setHandoff] = useState<TidTableSeed | undefined>();

  useEffect(() => {
    if (!connected || cfg) return;
    let active = true;
    api().request('tid.getConfig', {}).then((config) => {
      if (!active) return;
      saved = config;
      setPersisted(config);
      draft ??= config;
      setCfg(draft);
      setLoadError('');
    }).catch((error: unknown) => { if (active) setLoadError(errorText(error)); });
    return () => { active = false; };
  }, [connected, attempt, cfg]);

  useEffect(() => {
    const pending = savePending;
    if (!pending) return;
    let active = true;
    const refresh = () => {
      if (active) {
        setSaving(false);
        setPersisted(saved);
      }
    };
    void pending.then(refresh, refresh);
    return () => { active = false; };
  }, []);

  useEffect(() => {
    if (nav.params?.view !== 'id-table' || handledHandoff === nav.seq) return;
    handledHandoff = nav.seq;
    const { seed0, seed1, adv, measuredAt, capturedAt } = nav.params;
    if (typeof seed0 === 'string' && typeof seed1 === 'string') {
      setHandoff({ seed0, seed1, adv, measuredAt: measuredAt ?? capturedAt });
    }
    setView('id-table');
  }, [nav.seq, nav.params]);

  const updateDraft = (config: TidConfig) => {
    draft = config;
    setCfg(config);
  };
  // SPEC-22/9C：主动保存与启动各提交一次，只有网关确认后才更新已保存快照。
  // 切页再回来仍可等待同一次提交，期间新编辑的草稿继续保留未保存标记。
  const submit = async (command: 'tid.saveConfig' | 'tid.start', config: TidConfig) => {
    if (savePending) return savePending;
    setSaving(true);
    const pending = api().request(command, { config }).then(() => {
      saved = config;
      setPersisted(config);
    }).finally(() => {
      savePending = null;
      setSaving(false);
    });
    savePending = pending;
    return pending;
  };
  const tabs = <Seg<TidView> value={view === 'run' && !hasTidRun ? 'config' : view} onChange={setView} options={[
    { v: 'config', l: '自动 TID' },
    ...(hasTidRun ? [{ v: 'run', l: '运行状态' } as const] : []),
    { v: 'id-table', l: '独立 ID 表' },
  ]} />;

  // SPEC-28: 独立 ID 表从 Adv 0 生成，使用自动 TID 的目标池。
  if (view === 'id-table') return <TidIdTable tabs={tabs} targets={cfg?.targets ?? (loadError ? [] : undefined)} handoff={handoff} consumeHandoff={() => setHandoff(undefined)} />;
  if (view === 'run' && hasTidRun) return <TidRun tabs={tabs} onBack={() => { dismissTask(); setView('config'); }} />;
  if (!cfg) return <div className="page">
    <div className="page-h"><h1>TID 乱数</h1>{tabs}</div>
    {loadError ? <div className="callout warn" role="alert">{loadError}<button className="btn sm" onClick={() => { setLoadError(''); setAttempt((value) => value + 1); }}>重试</button></div> : <Spinner />}
  </div>;
  return <TidConfigView cfg={cfg} setCfg={updateDraft} tabs={tabs} submit={submit} saving={saving}
    dirty={cfg !== persisted} onStarted={() => setView('run')} />;
}

function TidConfigView({ cfg, setCfg, tabs, submit, saving, dirty, onStarted }: {
  cfg: TidConfig;
  setCfg: (config: TidConfig) => void;
  tabs: ReactNode;
  submit: (command: 'tid.saveConfig' | 'tid.start', config: TidConfig) => Promise<void>;
  saving: boolean;
  dirty: boolean;
  onStarted: () => void;
}) {
  const [preflight, setPreflight] = useState<PreflightItem[]>([]);
  const fix = useStore((s) => s.fixRequest);
  const otherTask = useStore((s) => s.activity.mode !== 'normal' || Boolean(s.task && s.task.status !== 'stopped'));
  const preflightRevision = useRef(0);
  const [preflightError, setPreflightError] = useState('');
  const [checkedConfig, setCheckedConfig] = useState<TidConfig | null>(null);
  const [preflightAttempt, setPreflightAttempt] = useState(0);
  const devices = useStore((s) => s.devices, shallow);
  const [input, setInput] = useState(targetInput);
  const updateInput = (value: string) => { targetInput = value; setInput(value); };
  const activeRun = useStore((s) => s.task?.kind === 'tid' && s.task.status !== 'stopped');
  const seedConfigs = useStore((s) => s.seedConfigs);
  const [focus, setFocus] = useState<{ slot: string; seq: number } | null>(null);
  const [starting, setStarting] = useState(false);
  const inputRef = useRef<HTMLInputElement>(null);
  useEffect(() => {
    let active = true;
    setCheckedConfig(null);
    setPreflightError('');
    const configRevision = ++preflightRevision.current;
    const requestId = crypto.randomUUID();
    const id = window.setTimeout(() => {
      api().request('tid.preflight', { config: cfg, configRevision, requestId })
        .then((result) => {
          const items = active && preflightItems(result, requestId, configRevision);
          if (items) { setPreflight(items); setCheckedConfig(cfg); }
        })
        .catch((error: unknown) => { if (active) setPreflightError(errorText(error)); });
    }, 120);
    return () => { active = false; clearTimeout(id); };
  }, [cfg, devices.video, devices.easycon, seedConfigs, preflightAttempt]);
  useEffect(() => {
    if (!fix) return;
    if (fix.action.kind === 'pickScript') setFocus({ slot: fix.action.slot, seq: fix.seq });
    if (fix.action.kind === 'addTarget') inputRef.current?.focus();
    clearFix();
  }, [fix]);
  const set = (p: Partial<TidConfig>) => setCfg({ ...cfg, ...p });
  const parsed = input.trim() === '' ? null : /^\d{1,6}$/.test(input.trim()) ? +input.trim() : NaN;
  const add = () => {
    if (parsed === null || Number.isNaN(parsed)) return;
    if (cfg.targets.includes(parsed)) return toast(`${tid6(parsed)} 已在目标池中`, 'warn');
    set({ targets: [...cfg.targets, parsed] });
    updateInput('');
  };
  const miss = missingRequired(preflight);
  const byId = (id: string) => preflight.find((p) => p.id === id);
  const start = async () => {
    if (savePending || saving || starting) return;
    setStarting(true);
    try {
      // SPEC-LOCK/22：预检通过后键盘接管仍可能失败，不能提前覆盖玩家的目标池和脚本。
      await submit('tid.start', cfg);
      onStarted();
    } catch (error) {
      toast(errorText(error), 'error');
      setPreflightAttempt((value) => value + 1);
    } finally {
      setStarting(false);
    }
  };
  return (
    <div className="page">
      <div className="page-h"><h1>TID 乱数</h1><span className="sp" />{tabs}</div>
      {activeRun && <div className="callout" style={{ marginBottom: 12 }}>当前运行使用启动时冻结的配置。保存的修改将在下次启动时生效。</div>}
      <div className="task-grid">
        <div className="steps">
          <section className={'step ' + (byId('targets')?.status === 'missing' ? 'missing' : '')}>
            <div className="step-h"><span className={'step-n ' + (cfg.targets.length ? 'ok' : 'miss')}>{cfg.targets.length ? <I.check s={13} /> : 1}</span><h3>目标 Display TID</h3><span className="summary">{cfg.targets.length} 个号码</span></div>
            <div className="step-b col">
              <div className="row">
                <input ref={inputRef} className={'inp mono ' + (Number.isNaN(parsed) ? 'bad' : '')} style={{ width: 160, fontSize: 15, letterSpacing: '0.08em' }} placeholder="000000" maxLength={6} value={input} onChange={(e) => updateInput(e.target.value.replace(/\D/g, '').slice(0, 6))} onKeyDown={(e) => e.key === 'Enter' && add()} data-testid="tid-input" />
                <button className="btn" onClick={add} disabled={parsed === null || Number.isNaN(parsed)}><I.plus s={14} />加入</button>
                {parsed !== null && !Number.isNaN(parsed) && <span className="dim">将加入 <b className="mono" style={{ color: 'var(--tx-1)' }}>{tid6(parsed)}</b></span>}
              </div>
              <div className="row wrap" style={{ gap: 6 }} data-testid="tid-pool">
                {cfg.targets.map((t) => (
                  <span key={t} className="target" style={{ padding: '4px 6px 4px 12px' }}>
                    <b className="mono" style={{ fontSize: 16, letterSpacing: '0.08em', fontWeight: 500 }}>{tid6(t)}</b>
                    <button className="btn ghost xs" onClick={() => set({ targets: cfg.targets.filter((x) => x !== t) })}><I.x s={12} /></button>
                  </span>
                ))}
                {!cfg.targets.length && <span className="dim">输入 0–999999 之间的号码，按回车加入</span>}
              </div>
            </div>
          </section>
          <section className="step">
            <div className="step-h"><span className="step-n ok"><I.check s={13} /></span><h3>起点与搜索</h3></div>
            <div className="step-b col">
              <div className="starts" style={{ gridTemplateColumns: 'repeat(2, minmax(0,1fr))' }}>
                <button className={'start ' + (cfg.start === 'script' ? 'on' : '')} onClick={() => set({ start: 'script' })}><b>从测种脚本开始</b><span>运行 id 测种脚本后捕获 TID/SID Seed</span></button>
                <button className={'start ' + (cfg.start === 'capture' ? 'on' : '')} onClick={() => set({ start: 'capture' })}><b>直接捕获 Seed</b><span>已停在小卡比兽眨眼的画面</span></button>
              </div>
              <div className="fields">
                <div className="field" style={{ width: 160 }}><label>搜索范围</label><NumInput value={cfg.range} min={0} max={TID_MAX} step={1000} aria-label="搜索范围" suffix="帧" onChange={(v) => set({ range: v })} /></div>
                <div className="field" style={{ width: 140 }}><label>delay</label><NumInput value={cfg.delay} min={0} max={TID_MAX} aria-label="delay" suffix="帧" onChange={(v) => set({ delay: v })} /><span className="hint">取名脚本提前触发的帧数</span></div>
              </div>
              <span className="hint">完成取名后，请查看游戏内的训练家卡片并人工核对 ID。</span>
              <SeedConfigField scope="tid.seed" label="TID Seed 配置（眼睛识别）" value={cfg.seedConfigId} kinds={['tid']} onChange={(id) => set({ seedConfigId: id })} testId="tid-config" />
              <label className="chk" title="自动测种前先按一次 L，等 1 秒画面变亮后再识别眼睛，避免暗屏被误判成闭眼。">
                <input type="checkbox" checked={cfg.wakeBeforeCapture !== false} onChange={(e) => set({ wakeBeforeCapture: e.target.checked })} data-testid="tid-wake-before-capture" />
                采集前唤醒画面
                <span className="hint">先按一次 L，等画面变亮再识别眼睛</span>
              </label>
            </div>
          </section>
          <section className={'step ' + (miss.some((m) => m.group === 'script') ? 'missing' : '')}>
            <div className="step-h"><span className={'step-n ' + (miss.some((m) => m.group === 'script') ? 'miss' : 'ok')}>{miss.some((m) => m.group === 'script') ? 3 : <I.check s={13} />}</span><h3>脚本</h3></div>
            <div className="step-b slots">
              {([['tidSeed', 'id 测种脚本', 'seed', 'seed'], ['tidNaming', '取名脚本', 'naming', 'naming']] as const).map(([id, l, cat, key]) => {
                const it = byId(id);
                const m = !!(it?.required && it.status === 'missing');
                return (
                  <div key={id} className={'slot ' + (m ? 'missing ' : '') + (focus?.slot === id ? 'focus' : '')}>
                    <div className="lbl"><b>{l}</b><span className={'tag ' + (m ? 'warn' : 'req')}>{it?.required ? (m ? '缺少 · 必需' : '必需') : '可选'}</span></div>
                    <ScriptPicker value={cfg.scripts[key]} onChange={(v) => set({ scripts: { ...cfg.scripts, [key]: v } })} category={cat} autoOpen={focus?.slot === id ? focus.seq : undefined} missing={m} />
                    {it?.why && <span className="why">{it.why}</span>}
                  </div>
                );
              })}
            </div>
          </section>
        </div>
        <aside className="launch">
          <div className="card launch-card">
            <b style={{ fontWeight: 500 }}>启动条件</b>
            {otherTask && !activeRun && <div className="callout warn">另一个自动任务正在运行。</div>}
            {preflightError && <div className="callout warn" role="alert">{preflightError}<button className="btn sm" onClick={() => setPreflightAttempt((value) => value + 1)}>重试检查</button></div>}
            <div>
              {preflight.map((p) => (
                <div className="check" key={p.id}>
                  <span className="ic">{p.status === 'ok' ? <I.check s={14} className="good-t" /> : <I.warn s={14} className="warn-t" />}</span>
                  {/* SPEC-15：模板与识别框的具体像素差只在 why 中，缺项须直接展示，同时保留脚本解析详情。 */}
                  <span className="t">{p.label}<small className={p.status === 'missing' ? 'issue' : undefined} title={p.detail ?? (p.status === 'missing' ? p.why : undefined)}>{p.detail ?? (p.status === 'missing' ? p.why : undefined)}</small></span>
                  {p.status !== 'ok' && p.fix && <button className="btn xs fix" onClick={() => requestFix(p.fix!)}>去补齐</button>}
                </div>
              ))}
            </div>
            {miss.length === 1 && <div className="blocker"><b>还差 1 项：{miss[0].label}</b>{miss[0].fix && <button className="btn fix sm" onClick={() => requestFix(miss[0].fix!)}>补齐 {miss[0].label}</button>}</div>}
            <div className="field"><label>运行次数</label><Seg value={cfg.loop.kind} onChange={(k) => set({ loop: k === 'count' ? { kind: 'count', count: 5 } : ({ kind: k } as any) })} options={[{ v: 'once', l: '单次' }, { v: 'count', l: '指定次数' }, { v: 'infinite', l: '无限循环' }]} /></div>
            {cfg.loop.kind === 'count' && <NumInput value={cfg.loop.count} min={1} max={9999} suffix="轮" onChange={(count) => set({ loop: { kind: 'count', count } })} />}
            <div className="row wrap">
              <button className="btn" data-testid="tid-save" disabled={saving || starting} onClick={() => {
                void submit('tid.saveConfig', cfg).then(() => toast('已保存 TID 配置', 'good')).catch((error: unknown) => toast(errorText(error), 'error'));
              }}>{saving && !starting ? <Spinner /> : <I.save s={14} />}保存配置</button>
              {dirty && <span className="tag">未保存</span>}
            </div>
            <button data-testid="tid-start" className="btn primary lg" disabled={miss.length > 0 || starting || saving || checkedConfig !== cfg || !!preflightError || otherTask} onClick={start}>{starting ? <Spinner /> : <I.play s={15} />}开始</button>
          </div>
        </aside>
      </div>
    </div>
  );
}

// SPEC-24: 取名成功只确认脚本已完成，实际 ID 由玩家在游戏中核对。
const namingCopy: Partial<Record<NamingResult['status'], { title: string; detail: string; good?: boolean }>> = {
  done: { title: '取名脚本已执行完毕', detail: '请在游戏中查看训练家卡片确认 ID。', good: true },
  skippedLate: { title: '错过触发帧', detail: '本轮已跳过取名动作。' },
  failed: { title: '取名脚本执行失败', detail: '请查看本轮日志。' },
};

function TidRun({ tabs, onBack }: { tabs: ReactNode; onBack: () => void }) {
  const task = useStore((s) => s.task)!;
  const p = task.progress;
  const stopped = task.status === 'stopped';
  const naming = task.naming && namingCopy[task.naming.status];
  const targetRow = useTargetRow(task.runId, task.round, stopped ? undefined : task.summary?.lockedAdv);
  // SPEC-14：预计到达由取名进度的采样时刻和剩余毫秒确定，归零后等待脚本完成时也不后移。
  const arrive = p ? fmtDateTime(p.at + p.etaMs) : undefined;
  return (
    <div className={'page run' + (stopped ? '' : ' has-bar')} data-testid="tid-run">
      <div className="run-head">
        <div className="run-head-t">
          <h1>TID 乱数</h1>
          <div className="run-meta">
            <span>第 {task.round} 轮</span>
            <span>{task.loop.kind === 'infinite' ? '无限循环' : task.loop.kind === 'once' ? '单次' : `共 ${task.loop.count} 轮`}</span>
          </div>
        </div>
        <span className="sp" />
        {tabs}
      </div>

      {task.naming && naming && (
        <section className={`report ${naming.good ? 'good' : 'warn'}`} data-testid="naming-result">
          <div className="report-h">
            <div className="report-ic">{naming.good ? <I.check s={18} /> : <I.warn s={18} />}</div>
            <div className="grow">
              <div className="dim" style={{ fontSize: 12 }}>已确认的执行结果 · 第 {task.naming.round} 轮</div>
              <h2>{naming.title}</h2>
              <p>目标 <b className="mono" style={{ fontSize: 18, letterSpacing: '0.08em', color: 'var(--tx-1)' }}>{tid6(task.naming.targetTid)}</b>。{naming.detail}</p>
            </div>
          </div>
          <dl className="evidence" style={{ margin: 0 }}>
            <div className="ev"><dt>计划触发帧</dt><dd className="num">{fmtInt(task.naming.triggerAdv)}</dd></div>
            <div className="ev"><dt>{task.naming.status === 'skippedLate' ? '实际观察 Adv' : '实际触发 Adv'}</dt><dd className="num">{fmtInt(task.naming.actualAdv)} <span className="dim">（{task.naming.actualAdv - task.naming.triggerAdv >= 0 ? '+' : ''}{task.naming.actualAdv - task.naming.triggerAdv} 帧）</span></dd></div>
            <div className="ev"><dt>目标 Adv</dt><dd className="num">{fmtInt(task.naming.targetAdv)}</dd></div>
            <div className="ev"><dt>实际等待</dt><dd className="num">{fmtDuration(task.naming.waitedMs, false)}</dd></div>
          </dl>
          <div className="report-f">
            <button className="btn" onClick={() => openLog({ runId: task.runId, round: task.naming!.round })}>本轮日志</button>
            <button className="btn" onClick={() => navigate('records', { runId: task.runId, round: task.naming!.round })}>轮次记录</button>
            <span className="sp" />
            {stopped && naming.good && <button className="btn primary" onClick={onBack}>返回配置</button>}
          </div>
        </section>
      )}
      {stopped && naming?.good && <ControllerNeutralInfo receipt={task.report?.controllerNeutral} />}
      {stopped && task.report && !naming?.good && <StopReportCard report={task.report} onBackToConfig={onBack} onFix={(action) => {
        if (action.kind === 'openRecord' || action.kind === 'openThreshold') return;
        if (action.kind === 'pickScript' || action.kind === 'addTarget' || action.kind === 'editSeedConfig') onBack();
        requestFix(action);
      }} />}

      {!stopped && (
        <section className="card run-hero" data-tour="run-hero">
          <div className={'now ' + (taskStopping(task) ? 'stopping' : '')}>
            <div className="col" style={{ gap: 6 }}>
              <div className="eyebrow">本轮目标</div>
              <div className="what">
                {targetRow ? <span className="mono" style={{ fontSize: 30, letterSpacing: '0.08em' }} data-testid="tid-target">{tid6(targetRow.display)}</span> : task.phaseLabel}
                {targetRow && <small>TID {String(targetRow.tid).padStart(5, '0')} · SID {String(targetRow.sid).padStart(5, '0')}</small>}
              </div>
            </div>
            {p ? <Countdown task={task} label="距取名启动 · 预计" /> : task.capture ? <div className="big mono"><small>眨眼</small>{task.capture.done}/{task.capture.total}</div> : null}
          </div>
          <div className="run-hero-b">
            <PhaseStrip phases={TID_PHASES} phase={task.phase} progress={phaseProgress(task)} />
            {p && <AdvAxis p={p} delay={task.summary?.frozen.delay ?? 0} waitFrames={0} triggerLabel="运行取名脚本" delayLabel="取名脚本提前触发的帧数" />}
          </div>
          <dl className="metrics">
            <div className="metric"><dt>当前 Adv <span className="dim" title="RNG 推进数">· 实时</span></dt><dd className="num sig">{fmtInt(p?.currentAdv)}</dd></div>
            <div className="metric"><dt>目标 Adv <span className="dim">· 号码所在帧</span></dt><dd className="num gold">{fmtInt(p?.targetAdv)}</dd></div>
            <div className="metric"><dt>触发帧 <span className="dim">· 目标 − delay {task.summary?.frozen.delay}</span></dt><dd className="num" style={{ color: 'var(--link)' }}>{fmtInt(p?.triggerAdv)}</dd></div>
            <div className="metric"><dt>预计到达</dt><dd className="num" style={{ fontSize: 15 }}>{arrive?.slice(11) ?? '—'}<small>{arrive?.slice(0, 10)}</small></dd></div>
          </dl>
        </section>
      )}

      <div className="run-grid">
        <div className="run-col">
          <section className="gsec" data-tour="run-timeline">
            <h2 className="gsec-t">第 {task.round} 轮经过</h2>
            <div className="grp"><Timeline items={task.timeline} nowText={taskStopping(task) ? '正在停止…' : !stopped ? (p ? `等待到触发帧 ${fmtInt(p.triggerAdv)}，届时运行本轮取名脚本` : task.phaseLabel) : undefined} /></div>
          </section>
          <RecentRounds task={task} />
        </div>
        <div className="run-col">
          <section className="gsec"><h2 className="gsec-t">本轮 Seed</h2><div className="grp grp-pad"><dl className="kv" style={{ margin: 0 }}>
            <dt>TID/SID Seed</dt><dd><SeedLine s0={task.summary?.seed0} s1={task.summary?.seed1} /></dd>
            {/* SPEC-22：大范围行表只保留首块和锁定行，命中还可能早于 Delay，不能把预览数当成全量可达数。 */}
            <dt>命中目标</dt><dd>{task.tidMatches ? `表内 ${fmtInt(task.tidMatches.length)} 处${task.summary?.lockedAdv === undefined ? '' : '，已选最早可达的一处'}` : '—'}</dd>
          </dl></div></section>
          {task.tidMatches && <TidRows key={`${task.runId}:${task.round}`} source={{ runId: task.runId, round: task.round }} matches={task.tidMatches} currentAdv={p?.currentAdv} target={task.summary?.lockedAdv} defaultOnly />}
        </div>
      </div>

      <RunBar task={task} status={task.phaseLabel} />
    </div>
  );
}

// SPEC-22：按任务、轮次和锁定 Adv（帧）读取目标。尚未锁定、行表缺失或查询失败时只显示当前阶段。
function useTargetRow(runId: string, round: number, adv?: number) {
  const [hit, setHit] = useState<{ runId: string; round: number; row: TidRow }>();
  useEffect(() => {
    setHit(undefined);
    if (adv === undefined) return;
    let current = true;
    const source = { runId, round, onlyTargets: false };
    const read = async (offset: number) => (await api().request('tid.rows', { ...source, offset, limit: 1 })).rows[0];
    const locate = async () => {
      // SPEC-22：密集表可直接读一行。超大范围只物化首块和锁定行，Adv 与偏移不符时按 Adv 定位。
      let row = await read(adv);
      if (current && row?.adv !== adv) {
        const { foundIndex } = await api().request('tid.rows', { ...source, targetAdv: adv, offset: 0, limit: 0 });
        if (!current || foundIndex === undefined) return;
        row = await read(foundIndex);
      }
      if (current && row?.adv === adv) setHit({ runId, round, row });
    };
    void locate().catch(() => { if (current) setHit(undefined); });
    return () => { current = false; };
  }, [runId, round, adv]);
  // SPEC-22：换轮或重开后的首帧早于旧 effect 清理，不能闪现上一轮相同 Adv 的号码。
  return hit && hit.runId === runId && hit.round === round && hit.row.adv === adv ? hit.row : undefined;
}
