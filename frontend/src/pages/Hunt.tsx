import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import type { DelayStrategy, HuntConfig, HuntScriptSlot, PreflightItem, SeedConfig, StartPoint } from '../contract/types';
import { api, clearFix, dismissTask, missingRequired, openFraming, requestFix, setState, shallow, stopTask, toast, useStore, getState } from '../store';
import { I, Spinner } from '../ui/icons';
import { Modal, NumInput, Popover, Seg, Sprite } from '../ui/common';
import { ScriptPicker } from '../ui/ScriptPicker';
import { SPECIES, isStarter, spName, NATURES } from '../data/game';
import { fmtInt, normSeed } from '../lib/format';
import {
  AdvAxis, CandidateCard, Countdown, FrozenCard, HUNT_PHASES, PhaseStrip, RecentRounds, STARTER_PHASES, SeedLine, StopReportCard, StoppingNote, Timeline, phaseName,
} from '../ui/run';

const STRATEGY: Record<DelayStrategy, string> = { fixed: '固定 delay', last: '上次实际', mode: '众数', median: '中位数', rolling: '滚动平均', ema: '指数平滑', trimmed: '截尾平均', dense: '密集区间' };

export function HuntPage() {
  const task = useStore((s) => s.task);
  const showRun = task && task.kind !== 'tid';
  const [cfg, setCfg] = useState<HuntConfig | null>(null);
  const [savedJson, setSavedJson] = useState('');
  const connected = useStore((s) => s.connected);
  useEffect(() => {
    if (!connected) return;
    api().request('hunt.getConfig', {}).then((c) => {
      setCfg(c);
      setSavedJson(JSON.stringify(c));
    });
  }, [connected, task?.runId]);
  if (!cfg) return <div className="page"><Spinner /></div>;
  if (showRun) return <HuntRun cfg={cfg} />;
  return <HuntConfigView cfg={cfg} setCfg={setCfg} dirty={JSON.stringify(cfg) !== savedJson} onSaved={() => setSavedJson(JSON.stringify(cfg))} />;
}

// ════════════════════════════ 配置 ════════════════════════════
function HuntConfigView({ cfg, setCfg, dirty, onSaved }: { cfg: HuntConfig; setCfg: (c: HuntConfig) => void; dirty: boolean; onSaved: () => void }) {
  const preflight = useStore((s) => s.preflight.hunt);
  const fix = useStore((s) => s.fixRequest);
  const devices = useStore((s) => s.devices, shallow);
  const [starting, setStarting] = useState(false);
  const [focusSlot, setFocusSlot] = useState<{ slot: string; seq: number } | null>(null);
  const [seedCfgs, setSeedCfgs] = useState<SeedConfig[]>([]);
  const [delayOpen, setDelayOpen] = useState(false);
  const [corrOpen, setCorrOpen] = useState(false);
  const [adv, setAdv] = useState(false);
  const targetsRef = useRef<HTMLDivElement>(null);
  const seedRef = useRef<HTMLDivElement>(null);
  const framing = useStore((s) => s.framing);

  const starter = cfg.starterAuto && cfg.targets.length > 0 && cfg.targets.every((t) => isStarter(t.species));
  const canStarter = cfg.targets.length > 0 && cfg.targets.every((t) => isStarter(t.species)) && new Set(cfg.targets.map((t) => t.species)).size === 1;

  // 配置或设备变化 → 请求后端重算启动检查
  useEffect(() => {
    const id = setTimeout(() => api().request('hunt.preflight', { config: cfg }), 120);
    return () => clearTimeout(id);
  }, [cfg, devices.video.status, devices.easycon.status, framing]);
  useEffect(() => {
    api().request('config.listSeed', {}).then(setSeedCfgs);
  }, [framing]);

  // 处理“去补齐”
  useEffect(() => {
    if (!fix) return;
    const a = fix.action;
    if (a.kind === 'pickScript') setFocusSlot({ slot: a.slot, seq: fix.seq });
    if (a.kind === 'addTarget') targetsRef.current?.scrollIntoView({ block: 'center', behavior: 'smooth' });
    if (a.kind === 'enterSeed') seedRef.current?.scrollIntoView({ block: 'center', behavior: 'smooth' });
    clearFix();
  }, [fix]);

  const set = (p: Partial<HuntConfig>) => setCfg({ ...cfg, ...p });
  const setScript = (slot: HuntScriptSlot, v: string | null) => set({ scripts: { ...cfg.scripts, [slot]: v } });
  const miss = missingRequired(preflight);
  const byId = (id: string) => preflight.find((p) => p.id === id);

  const start = async () => {
    setStarting(true);
    try {
      await api().request('hunt.saveConfig', { config: cfg });
      onSaved();
      await api().request('hunt.start', { config: cfg });
    } catch (e) {
      toast(String((e as Error).message ?? e), 'error');
    } finally {
      setStarting(false);
    }
  };
  const save = async () => {
    await api().request('hunt.saveConfig', { config: cfg });
    onSaved();
    toast('已保存任务配置', 'good');
  };

  const stepState = (ids: string[]) => {
    const items = ids.map(byId).filter(Boolean) as PreflightItem[];
    if (items.some((i) => i.required && i.status === 'missing')) return 'miss';
    if (items.length && items.every((i) => i.status === 'ok' || !i.required)) return 'ok';
    return '';
  };

  const seedCfg = seedCfgs.find((c) => c.id === (starter ? 'config_starter.json' : cfg.seedConfigId));
  const slotMissing = (id: string) => byId(id)?.required && byId(id)?.status === 'missing';

  return (
    <div className="page">
      <div className="page-h">
        <h1>定点乱数</h1>
        <span className="sub">选择目标，确认起点和脚本，然后启动</span>
        <span className="sp" />
        {dirty && <span className="tag link">有未保存的修改</span>}
        <button className="btn sm" onClick={save} disabled={!dirty}><I.save s={13} />保存配置</button>
      </div>
      <div className="task-grid">
        <div className="steps">
          {/* 1 目标 */}
          <section className={'step ' + (stepState(['target']) === 'miss' ? 'missing' : '')} ref={targetsRef}>
            <div className="step-h">
              <span className={'step-n ' + stepState(['target'])}>{stepState(['target']) === 'ok' ? <I.check s={13} /> : 1}</span>
              <h3>目标精灵</h3>
              <span className="summary">{cfg.targets.length ? `${cfg.targets.length} 个目标，任一命中即锁定最早可达的候选` : '至少选择一个'}</span>
            </div>
            <div className="step-b col">
              <TargetEditor cfg={cfg} set={set} />
              {canStarter && (
                <label className={'chk ' + (starter ? 'sig' : '')} style={{ padding: '8px 10px', borderRadius: 8, background: starter ? 'var(--sig-bg)' : 'var(--bg-0)', border: '1px solid ' + (starter ? 'rgba(79,216,196,0.4)' : 'var(--line)'), whiteSpace: 'normal', alignItems: 'flex-start' }} data-testid="starter-toggle">
                  <input type="checkbox" checked={cfg.starterAuto} onChange={(e) => set({ starterAuto: e.target.checked })} style={{ marginTop: 2 }} />
                  <span>
                    <b style={{ fontWeight: 500, color: 'var(--tx-1)' }}>御三家全自动</b>
                    <span className="dim" style={{ display: 'block', fontSize: 12 }}>程序接管固定对话、光标和精灵选择，自动绑定内置测种与反查脚本；你只需调整眼睛 ROI、匹配阈值、delay 和判闪阈值。</span>
                  </span>
                </label>
              )}
            </div>
          </section>

          {/* 2 起点 */}
          <section className={'step ' + (stepState(['existingSeed', 'seedConfig']) === 'miss' ? 'missing' : '')} ref={seedRef}>
            <div className="step-h">
              <span className={'step-n ' + stepState(['seedConfig', 'existingSeed'])}>{stepState(['seedConfig', 'existingSeed']) === 'ok' ? <I.check s={13} /> : 2}</span>
              <h3>从哪里开始</h3>
              <span className="summary">每种起点需要的条件不同，右侧会同步更新</span>
            </div>
            <div className="step-b col" style={{ gap: 12 }}>
              <div className="starts" role="radiogroup">
                {([
                  ['script', '从测种脚本开始', '游戏停在任意可运行测种脚本的位置。程序先运行测种脚本再捕获。'],
                  ['capture', '直接捕获 Seed', starter ? '停在「怎么回事？刚才那两人……」的放大对话，眼睛可见。' : '角色已站在测种位置，眼睛清晰可见。'],
                  ['correction', '已有 Seed，从校正开始', '你已知道 Seed 并推进过一段。程序先校正当前位置再搜索。'],
                ] as Array<[StartPoint, string, string]>)
                  .filter(([k]) => !(starter && k === 'correction'))
                  .map(([k, t, d]) => (
                    <button key={k} className={'start ' + (cfg.start === k ? 'on' : '')} role="radio" aria-checked={cfg.start === k} onClick={() => set({ start: k })} data-start={k}>
                      <b>{t}</b>
                      <span>{d}</span>
                    </button>
                  ))}
              </div>
              {cfg.start === 'correction' && (
                <div className="row wrap" style={{ alignItems: 'flex-end' }}>
                  <div className="field grow"><label>Seed0</label><input className={'inp mono ' + (slotMissing('existingSeed') ? 'bad' : '')} placeholder="16 位十六进制" value={cfg.existingSeed?.seed0 ?? ''} onChange={(e) => set({ existingSeed: { seed0: e.target.value.toUpperCase(), seed1: cfg.existingSeed?.seed1 ?? '', adv: cfg.existingSeed?.adv ?? 0 } })} /></div>
                  <div className="field grow"><label>Seed1</label><input className="inp mono" placeholder="16 位十六进制" value={cfg.existingSeed?.seed1 ?? ''} onChange={(e) => set({ existingSeed: { seed0: cfg.existingSeed?.seed0 ?? '', seed1: e.target.value.toUpperCase(), adv: cfg.existingSeed?.adv ?? 0 } })} /></div>
                  <div className="field" style={{ width: 130 }}><label>大约已推进 Adv</label><NumInput value={cfg.existingSeed?.adv ?? 0} min={0} onChange={(v) => set({ existingSeed: { seed0: cfg.existingSeed?.seed0 ?? '', seed1: cfg.existingSeed?.seed1 ?? '', adv: v } })} /></div>
                </div>
              )}
              <div className="row wrap">
                <div className="field grow" style={{ minWidth: 220 }}>
                  <label>Seed 配置（眼睛识别）{starter && <span className="tag warn"><I.lock s={10} />御三家固定</span>}</label>
                  <div className="row">
                    {starter ? (
                      <div className="inp grow row" style={{ background: 'var(--bg-1)' }}>config_starter.json</div>
                    ) : (
                      <select className="sel grow" value={cfg.seedConfigId} onChange={(e) => set({ seedConfigId: e.target.value })}>
                        {seedCfgs.filter((c) => c.kind === 'normal').map((c) => <option key={c.id}>{c.id}</option>)}
                      </select>
                    )}
                    <button className="btn" onClick={() => openFraming(starter ? 'config_starter.json' : cfg.seedConfigId)} data-testid="open-framing"><I.crop s={14} />{starter ? '调整 ROI 与阈值' : '框选与测试'}</button>
                  </div>
                  {seedCfg && <span className="hint">ROI {seedCfg.roi.w}×{seedCfg.roi.h} · 阈值 {seedCfg.threshold.toFixed(2)}{starter && ' · 时序固定：Time Delay 0、Advance Delay 41 / 48、NPC 1'}</span>}
                </div>
              </div>
            </div>
          </section>

          {/* 3 脚本 */}
          <section className={'step ' + (stepState(['seed', 'advance', 'shiny', 'escape']) === 'miss' ? 'missing' : '')}>
            <div className="step-h">
              <span className={'step-n ' + stepState(['seed', 'advance', 'shiny', 'starterScripts', 'escape'])}>{stepState(['seed', 'advance', 'shiny', 'starterScripts', 'escape']) === 'ok' ? <I.check s={13} /> : 3}</span>
              <h3>脚本</h3>
              <span className="summary">{starter ? '御三家全自动已绑定内置脚本' : '标「必需」的脚本取决于起点和循环方式'}</span>
            </div>
            <div className="step-b col">
              {starter ? (
                <div className="callout"><I.lock s={15} /><span>已绑定内置御三家测种与反查脚本（与脚本库 bdsp-starter-reverse 0.0.5 一致），无需过帧或撞闪脚本。在目标前固定 200 帧启用 Timeline，在目标前 delay 帧按 A → 上 → A 选择。</span></div>
              ) : (
                <div className="slots">
                  {([
                    ['seed', '测种脚本', 'seed'],
                    ['advance', '过帧脚本', 'advance'],
                    ['shiny', '撞闪脚本', 'shiny'],
                    ['reverse', '捕捉反查脚本', 'reverse'],
                  ] as Array<[HuntScriptSlot, string, any]>).map(([slot, label, cat]) => {
                    const it = byId(slot);
                    const missing = !!(it && it.required && it.status === 'missing');
                    return (
                      <div key={slot} className={'slot ' + (missing ? 'missing ' : '') + (focusSlot?.slot === slot ? 'focus' : '')} key-seq={focusSlot?.seq} data-slot={slot}>
                        <div className="lbl">
                          <b>{label}</b>
                          {it?.required ? <span className={'tag ' + (missing ? 'warn' : 'req')}>{missing ? '缺少 · 必需' : '必需'}</span> : <span className="tag req">可选</span>}
                        </div>
                        <ScriptPicker value={cfg.scripts[slot]} onChange={(v) => setScript(slot, v)} category={cat} autoOpen={focusSlot?.slot === slot ? focusSlot.seq : undefined} testId={'pick-' + slot} missing={missing} />
                        {it?.why && <span className="why">{it.why}</span>}
                        {slot === 'reverse' && !cfg.scripts.reverse && <span className="why warn-t">不选则不出闪时不反查，也不会产生 delay 样本</span>}
                      </div>
                    );
                  })}
                </div>
              )}
              <button className="btn ghost sm" style={{ alignSelf: 'flex-start' }} onClick={() => setAdv(!adv)}>
                <I.chevron s={13} style={{ transform: adv ? 'rotate(90deg)' : undefined }} />过场、逃跑续搜与录像
              </button>
              {adv && !starter && (
                <div className="slots">
                  <div className="slot"><div className="lbl"><b>过场脚本</b><span className="tag req">可选</span></div><ScriptPicker value={cfg.scripts.transition} onChange={(v) => setScript('transition', v)} category="transition" /><span className="why">剩余帧数超过过场预留（{fmtInt(cfg.transitionReserve)}）时运行</span></div>
                  <div className="slot"><div className="lbl"><b>录像脚本</b><span className="tag req">可选</span></div><ScriptPicker value={cfg.scripts.record} onChange={(v) => setScript('record', v)} category="record" /><span className="why">判定出闪后发送 Capture 录像</span></div>
                  <div className={'slot ' + (slotMissing('escape') ? 'missing ' : '') + (focusSlot?.slot === 'escape' ? 'focus' : '')}>
                    <div className="lbl"><label className="chk"><input type="checkbox" checked={cfg.escapeContinue} onChange={(e) => set({ escapeContinue: e.target.checked })} /><b>逃跑续搜</b></label>{cfg.escapeContinue && <span className={'tag ' + (slotMissing('escape') ? 'warn' : 'req')}>必需</span>}</div>
                    {cfg.escapeContinue && <ScriptPicker value={cfg.scripts.escape} onChange={(v) => setScript('escape', v)} category="escape" autoOpen={focusSlot?.slot === 'escape' ? focusSlot.seq : undefined} missing={slotMissing('escape')} />}
                    <span className="why">明确未出闪且还有后续候选时，逃跑并在本轮继续搜索</span>
                  </div>
                  <div className="slot"><div className="lbl"><b>过场校正配置</b></div><select className="sel sm" value={cfg.transitionConfigId} onChange={(e) => set({ transitionConfigId: e.target.value })}>{seedCfgs.filter((c) => c.kind === 'transition').map((c) => <option key={c.id}>{c.id}</option>)}</select><span className="why">过场后最多校正 2 次，失败直接进入下一轮</span></div>
                </div>
              )}
            </div>
          </section>

          {/* 4 时序 */}
          <section className="step">
            <div className="step-h">
              <span className="step-n ok"><I.check s={13} /></span>
              <h3>时序与判闪</h3>
              <span className="summary">delay {STRATEGY[cfg.delay.strategy]} · 下轮预计 {cfg.delay.nextEstimate} · 判闪阈值 {cfg.shinyThresholdSec.toFixed(2)} 秒</span>
            </div>
            <div className="step-b">
              <div style={{ display: 'grid', gridTemplateColumns: 'repeat(auto-fit, minmax(150px, 1fr))', gap: 10 }}>
                <div className="field">
                  <label>delay 策略</label>
                  <button className="sel" style={{ textAlign: 'left' }} onClick={() => setDelayOpen(true)} data-testid="delay-btn">{STRATEGY[cfg.delay.strategy]} · 下轮 <b className="num">{cfg.delay.nextEstimate}</b></button>
                  <span className="hint">每轮开始时冻结，按精灵独立保存</span>
                </div>
                <div className="field">
                  <label>判闪阈值{starter && <span className="tag">御三家独立</span>}</label>
                  <NumInput value={cfg.shinyThresholdSec} min={1} max={15} step={0.05} suffix="秒" onChange={(v) => set({ shinyThresholdSec: v })} />
                  <span className="hint">{starter ? '「去吧/上吧」到战斗按钮' : '「出现了！」到「去吧/上吧」'}的间隔超过即判为出闪</span>
                </div>
                {!starter && (
                  <>
                    <div className="field"><label>搜索范围</label><NumInput value={cfg.range} min={1000} max={10_000_000} step={10000} suffix="帧" onChange={(v) => set({ range: v })} /><span className="hint">在本轮 Seed 中查找目标的帧范围</span></div>
                    <div className="field"><label>最大等待</label><NumInput value={cfg.maxWait} min={0} suffix="帧" onChange={(v) => set({ maxWait: v })} /><span className="hint">距目标小于此值时不再过帧</span></div>
                    <div className="field"><label>校正与补救</label><button className="sel" style={{ textAlign: 'left' }} onClick={() => setCorrOpen(true)}>上限 {fmtInt(cfg.correction.maxAdv)} · {cfg.correction.attempts} 次</button><span className="hint">失败后{cfg.correction.onFail === 'reseed' ? `重测 Seed（${cfg.correction.reseedAttempts} 次）` : '进入下一轮'}</span></div>
                  </>
                )}
              </div>
            </div>
          </section>
        </div>

        {/* 启动面板 */}
        <aside className="launch">
          <div className="card launch-card">
            <div className="row">
              <b style={{ fontWeight: 500 }}>启动条件</b>
              <span className="sp" />
              <span className="dim" style={{ fontSize: 12 }}>{({ script: '从测种脚本开始', capture: '直接捕获 Seed', correction: '从校正开始' } as const)[cfg.start]}</span>
            </div>
            <div data-testid="preflight">
              {preflight.filter((p) => p.required || p.status !== 'ok').map((p) => (
                <div className="check" key={p.id}>
                  <span className="ic">{p.status === 'ok' ? <I.check s={14} className="good-t" /> : p.status === 'warn' || !p.required ? <I.info s={14} className="dim" /> : <I.warn s={14} className="warn-t" />}</span>
                  <span className="t">
                    {p.label}{!p.required && <span className="dim">（可选）</span>}
                    <small title={p.detail}>{p.detail}</small>
                  </span>
                  {p.status !== 'ok' && p.fix && <button className={'btn xs ' + (p.required ? 'fix' : 'ghost')} onClick={() => requestFix(p.fix!)} data-fix={p.id}>{p.required ? '去补齐' : '设置'}</button>}
                </div>
              ))}
            </div>
            {miss.length > 0 && (
              <div className="blocker" data-testid="blocker">
                <b>{miss.length === 1 ? `还差 1 项：${miss[0].label}` : `还差 ${miss.length} 项`}</b>
                {miss.length === 1 && miss[0].why && <span className="dim" style={{ fontSize: 12 }}>{miss[0].why}</span>}
                {miss.length === 1 && miss[0].fix && <button className="btn fix sm" onClick={() => requestFix(miss[0].fix!)} data-testid="blocker-fix">补齐 {miss[0].label}</button>}
              </div>
            )}
            <div className="field">
              <label>运行次数</label>
              <Seg value={cfg.loop.kind} onChange={(k) => set({ loop: k === 'count' ? { kind: 'count', count: (cfg.loop as any).count ?? 10 } : { kind: k } as any })} options={[{ v: 'once', l: '单次' }, { v: 'count', l: '指定次数' }, { v: 'infinite', l: '无限循环' }]} />
              {cfg.loop.kind === 'count' && <NumInput value={cfg.loop.count} min={1} max={9999} suffix="轮" onChange={(v) => set({ loop: { kind: 'count', count: v } })} />}
            </div>
            <button className="btn primary lg" disabled={miss.length > 0 || starting} onClick={start} data-testid="start" title={miss.length ? `还差：${miss.map((m) => m.label).join('、')}` : undefined}>
              {starting ? <Spinner /> : <I.play s={15} />}
              开始{starter ? '御三家全自动' : ''}
            </button>
            <span className="dim" style={{ fontSize: 11.5, textAlign: 'center' }}>开始时会自动保存当前配置</span>
          </div>
        </aside>
      </div>
      {delayOpen && <DelayModal cfg={cfg} onClose={() => setDelayOpen(false)} onChange={(d) => set({ delay: d })} />}
      {corrOpen && <CorrectionModal cfg={cfg} onClose={() => setCorrOpen(false)} onChange={(c) => set({ correction: c.correction, transitionReserve: c.transitionReserve })} />}
    </div>
  );
}

function TargetEditor({ cfg, set }: { cfg: HuntConfig; set: (p: Partial<HuntConfig>) => void }) {
  const [open, setOpen] = useState(false);
  const [q, setQ] = useState('');
  const [editing, setEditing] = useState<number | null>(null);
  const btn = useRef<HTMLButtonElement>(null);
  const list = SPECIES.filter((s) => !q || s.name.includes(q) || String(s.id).includes(q) || s.group.includes(q));
  const groups = [...new Set(list.map((s) => s.group))];
  const add = (id: number) => {
    if (cfg.targets.some((t) => t.species === id)) return;
    set({ targets: [...cfg.targets, { species: id, filter: { shiny: 'either' } }] });
    setOpen(false);
    setQ('');
  };
  return (
    <div className="target-list" style={{ position: 'relative' }}>
      {cfg.targets.map((t, i) => (
        <div className="target" key={t.species}>
          <Sprite id={t.species} />
          <div className="col" style={{ gap: 0 }}>
            <b style={{ fontWeight: 500 }}>{spName(t.species)}</b>
            <span className="f">{filterText(t.filter)}</span>
          </div>
          <button className="btn ghost xs" onClick={() => setEditing(i)} title="筛选条件"><I.sliders s={13} /></button>
          <button className="btn ghost xs" onClick={() => set({ targets: cfg.targets.filter((_, j) => j !== i) })} title="移除"><I.x s={13} /></button>
        </div>
      ))}
      <button ref={btn} className="btn" style={{ height: 40 }} onClick={() => setOpen(!open)} data-testid="add-target"><I.plus s={14} />添加目标</button>
      <Popover open={open} onClose={() => setOpen(false)} anchorRef={btn} className="picker" style={{ top: 46, left: 0 }}>
        <div style={{ padding: 8, borderBottom: '1px solid var(--line)' }}>
          <input autoFocus className="inp sm" style={{ width: '100%' }} placeholder="名称 / 图鉴号 / 分组" value={q} onChange={(e) => setQ(e.target.value)} onKeyDown={(e) => e.key === 'Enter' && list[0] && add(list[0].id)} />
        </div>
        <div className="picker-list">
          {groups.map((g) => (
            <div key={g}>
              <div className="picker-g">{g}</div>
              {list.filter((s) => s.group === g).map((s) => (
                <div key={s.id} className="picker-item" onClick={() => add(s.id)} style={cfg.targets.some((t) => t.species === s.id) ? { opacity: 0.4 } : undefined}>
                  <Sprite id={s.id} size="sm" />{s.name}<small>Lv.{s.level} · {s.flawless ? `${s.flawless}V` : '无保底'}</small>
                </div>
              ))}
            </div>
          ))}
        </div>
      </Popover>
      {editing !== null && cfg.targets[editing] && (
        <FilterModal
          species={cfg.targets[editing].species}
          value={cfg.targets[editing].filter}
          onClose={() => setEditing(null)}
          onChange={(f) => set({ targets: cfg.targets.map((t, j) => (j === editing ? { ...t, filter: f } : t)) })}
        />
      )}
    </div>
  );
}

export function filterText(f: HuntConfig['targets'][number]['filter']) {
  const parts: string[] = [];
  parts.push({ any: '不限异色', either: '星闪或方闪', star: '仅星闪', square: '仅方闪' }[f.shiny ?? 'any']);
  if (f.natures?.length) parts.push(f.natures.length > 2 ? `${f.natures.length} 种性格` : f.natures.join('/'));
  if (f.ivMin?.some((v) => v > 0)) parts.push('IV ' + f.ivMin.map((v) => (v === 31 ? 'V' : v ? `≥${v}` : '·')).join(''));
  return parts.join(' · ');
}

function FilterModal({ species, value, onChange, onClose }: { species: number; value: HuntConfig['targets'][number]['filter']; onChange: (f: HuntConfig['targets'][number]['filter']) => void; onClose: () => void }) {
  const [f, setF] = useState(value);
  const mins = f.ivMin ?? [0, 0, 0, 0, 0, 0];
  return (
    <Modal title={`筛选条件 · ${spName(species)}`} onClose={onClose} width={520} footer={<><button className="btn ghost" onClick={onClose}>取消</button><button className="btn primary" onClick={() => { onChange(f); onClose(); }}>确定</button></>}>
      <div className="col" style={{ gap: 14 }}>
        <div className="field"><label>异色</label><Seg value={f.shiny ?? 'any'} onChange={(v) => setF({ ...f, shiny: v })} options={[{ v: 'either', l: '星闪或方闪' }, { v: 'star', l: '仅星闪' }, { v: 'square', l: '仅方闪' }, { v: 'any', l: '不限' }]} /></div>
        <div className="field">
          <label>个体值下限</label>
          <div className="ivgrid" style={{ gridTemplateColumns: 'repeat(6, minmax(0,1fr))' }}>
            {['HP', '攻击', '防御', '特攻', '特防', '速度'].map((n, i) => (
              <label key={n} className="col" style={{ gap: 3, fontSize: 11.5, color: 'var(--tx-3)' }}>{n}<NumInput value={mins[i]} min={0} max={31} onChange={(v) => setF({ ...f, ivMin: mins.map((m, j) => (j === i ? v : m)) })} className="sm" /></label>
            ))}
          </div>
        </div>
        <div className="field">
          <label>性格（不选表示不限）</label>
          <div className="row wrap" style={{ gap: 4 }}>
            {NATURES.map((n) => {
              const on = f.natures?.includes(n);
              return <button key={n} className={'btn xs ' + (on ? 'on' : '')} onClick={() => setF({ ...f, natures: on ? f.natures!.filter((x) => x !== n) : [...(f.natures ?? []), n] })}>{n}</button>;
            })}
          </div>
        </div>
      </div>
    </Modal>
  );
}

function DelayModal({ cfg, onChange, onClose }: { cfg: HuntConfig; onChange: (d: HuntConfig['delay']) => void; onClose: () => void }) {
  const [d, setD] = useState(cfg.delay);
  const [struck, setStruck] = useState<number[]>([]);
  const samples = [
    { round: 31, vals: [81] }, { round: 30, vals: [80] }, { round: 28, vals: [79, 82] }, { round: 27, vals: [80] }, { round: 25, vals: [78] },
  ];
  return (
    <Modal title={`delay 策略 · ${spName(cfg.targets[0]?.species ?? 493)}`} onClose={onClose} width={560} footer={<><span className="dim" style={{ marginRight: 'auto', fontSize: 12 }}>修改只影响下一轮</span><button className="btn ghost" onClick={onClose}>取消</button><button className="btn primary" onClick={() => { onChange(d); onClose(); }}>确定</button></>}>
      <div className="col" style={{ gap: 14 }}>
        <div className="field"><label>策略</label>
          <div className="row wrap" style={{ gap: 4 }}>{(Object.keys(STRATEGY) as DelayStrategy[]).map((k) => <button key={k} className={'btn sm ' + (d.strategy === k ? 'on' : '')} onClick={() => setD({ ...d, strategy: k })}>{STRATEGY[k]}</button>)}</div>
        </div>
        <div className="row wrap">
          <div className="field" style={{ width: 140 }}><label>基准 delay</label><NumInput value={d.base} min={0} max={500} onChange={(v) => setD({ ...d, base: v })} /><span className="hint">没有有效样本时使用</span></div>
          <div className="field" style={{ width: 140 }}><label>统计窗口</label><NumInput value={d.window} min={1} max={100} suffix="轮" onChange={(v) => setD({ ...d, window: v })} /></div>
          <div className="field"><label>下轮预计</label><div style={{ fontSize: 22, fontWeight: 500 }} className="num sig">{d.strategy === 'fixed' ? d.base : d.nextEstimate}</div></div>
        </div>
        <div className="field">
          <label>最近样本（来自成功的自动反查）</label>
          <div className="tbl-wrap"><table className="tbl"><thead><tr><th>轮次</th><th>实际 delay</th><th className="r">操作</th></tr></thead><tbody>
            {samples.map((s) => (
              <tr key={s.round} style={struck.includes(s.round) ? { textDecoration: 'line-through', opacity: 0.5 } : undefined}>
                <td className="num">#{s.round}</td><td className="num">{s.vals.join('、')}{s.vals.length > 1 && <span className="tag" style={{ marginLeft: 6 }}>多候选 · 默认忽略</span>}</td>
                <td className="r"><button className="btn ghost xs" onClick={() => setStruck(struck.includes(s.round) ? struck.filter((x) => x !== s.round) : [...struck, s.round])}>{struck.includes(s.round) ? '恢复' : '划除'}</button></td>
              </tr>
            ))}
          </tbody></table></div>
        </div>
      </div>
    </Modal>
  );
}

function CorrectionModal({ cfg, onChange, onClose }: { cfg: HuntConfig; onChange: (c: Pick<HuntConfig, 'correction' | 'transitionReserve'>) => void; onClose: () => void }) {
  const [c, setC] = useState(cfg.correction);
  const [res, setRes] = useState(cfg.transitionReserve);
  return (
    <Modal title="校正与补救" onClose={onClose} width={480} footer={<><button className="btn ghost" onClick={onClose}>取消</button><button className="btn primary" onClick={() => { onChange({ correction: c, transitionReserve: res }); onClose(); }}>确定</button></>}>
      <div className="col" style={{ gap: 12 }}>
        <div className="field"><label>校正帧数上限</label><NumInput value={c.maxAdv} min={1} max={1_000_000} step={10000} suffix="帧" onChange={(v) => setC({ ...c, maxAdv: v })} /><span className="hint">本次过帧量不超过此值时校正，超过则完整重测 Seed</span></div>
        <div className="field"><label>普通校正最多尝试</label><NumInput value={c.attempts} min={1} max={10} suffix="次" onChange={(v) => setC({ ...c, attempts: v })} /></div>
        <div className="field"><label>连续失败后</label><Seg value={c.onFail} onChange={(v) => setC({ ...c, onFail: v })} options={[{ v: 'reseed', l: '重测 Seed，留在本轮' }, { v: 'nextRound', l: '直接进入下一轮' }]} /></div>
        {c.onFail === 'reseed' && <div className="field"><label>重测 Seed 最多</label><NumInput value={c.reseedAttempts} min={1} max={5} suffix="次" onChange={(v) => setC({ ...c, reseedAttempts: v })} /></div>}
        <div className="field"><label>过场预留帧数</label><NumInput value={res} min={0} step={10000} suffix="帧" onChange={setRes} /><span className="hint">过场脚本运行后固定最多 2 次过场校正</span></div>
      </div>
    </Modal>
  );
}

// ════════════════════════════ 运行 ════════════════════════════
function HuntRun({ cfg }: { cfg: HuntConfig }) {
  const task = useStore((s) => s.task)!;
  const est = useStore((s) => s.delayEstimate);
  const [delayOpen, setDelayOpen] = useState(false);
  const starter = task.kind === 'starter';
  const phases = starter ? STARTER_PHASES : HUNT_PHASES;
  const s = task.summary;
  const species = s?.frozen.species ?? cfg.targets[0]?.species ?? 493;
  const p = task.progress;
  const loopText = task.loop.kind === 'infinite' ? '无限循环' : task.loop.kind === 'count' ? `共 ${task.loop.count} 轮` : '单次';
  const stopped = task.status === 'stopped';

  const nowText = useMemo(() => {
    if (stopped) return undefined;
    if (task.status === 'stopping') return '正在停止…';
    switch (task.phase) {
      case 'capture': return task.capture ? `正在捕获 Seed：眨眼 ${task.capture.done}/${task.capture.total}` : '正在捕获 Seed';
      case 'waitTrigger': return p ? `等待 RNG 推进到触发帧 ${fmtInt(p.triggerAdv)}，届时运行撞闪脚本` : '等待触发帧';
      case 'starterDialog': return `${task.phaseLabel}${task.attempt ? `（OCR 确认点 ${task.attempt}/${task.of}）` : ''}`;
      default: return task.phaseLabel;
    }
  }, [task, p, stopped]);

  const headline = (() => {
    if (task.status === 'stopping') return { what: '正在停止', sub: '等待任务确认' };
    if (task.phase === 'waitTrigger' || task.phase === 'starterDialog') return { what: starter ? '等待选择时机' : '等待触发帧', sub: starter ? '到点自动按 A → 上 → A' : `到点运行 ${cfg.scripts.shiny ?? '撞闪脚本'}` };
    if (task.phase === 'capture') return { what: '捕获 Seed', sub: task.capture ? `眨眼 ${task.capture.done}/${task.capture.total}` : '' };
    return { what: task.phaseLabel, sub: '' };
  })();

  const onFix = useCallback((a: any) => {
    if (a.kind === 'openThreshold') {
      dismissTask();
      setTimeout(() => toast('判闪阈值位于「时序与判闪」', 'info'), 100);
      return;
    }
    if (a.kind === 'connectVideo') {
      setState((st) => ({ ui: { ...st.ui, videoOpen: true } }));
      return;
    }
    requestFix(a);
  }, []);

  return (
    <div className="page run" data-testid="hunt-run">
      <div className="page-h" style={{ marginBottom: 0 }}>
        <Sprite id={species} />
        <h1>{starter ? '御三家全自动' : '定点乱数'} · {spName(species)}</h1>
        <span className="tag">{loopText}</span>
        <span className="tag">第 {task.round} 轮</span>
        <span className="sp" />
        {stopped ? null : (
          <button className="btn danger" onClick={stopTask} disabled={task.status === 'stopping'} data-testid="stop">
            {task.status === 'stopping' ? <Spinner /> : <I.stop s={13} />}
            {task.status === 'stopping' ? '正在停止…' : '停止'}
          </button>
        )}
      </div>

      {stopped && task.report && <StopReportCard report={task.report} onBackToConfig={dismissTask} onFix={onFix} />}
      <StoppingNote task={task} />

      {!stopped && (
        <section className={'card'} style={{ overflow: 'hidden' }}>
          <div className={'now ' + (task.status === 'stopping' ? 'stopping' : '')}>
            <div className="col" style={{ gap: 6 }}>
              <div className="eyebrow">
                <span>本轮正在</span>
                {task.researched && <span className="tag link">同轮重新搜索 ×{s?.researchCount ?? 1}</span>}
              </div>
              <div className="what" data-testid="headline">{headline.what}<small>{headline.sub}</small></div>
            </div>
            {p ? <Countdown task={task} label={starter ? '距选择精灵 · 预计' : '距撞闪脚本启动 · 预计'} /> : task.capture && task.phase === 'capture' ? <div className="big mono"><small>眨眼</small>{task.capture.done}/{task.capture.total}</div> : null}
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
          <FrozenCard task={task} nextEstimate={est?.nextEstimate} nextReason={est ? est.reason + '，下轮生效' : undefined} onOpenDelay={() => setDelayOpen(true)} />
          <div className="card">
            <div className="card-h"><h3>本轮 Seed</h3></div>
            <div className="card-b"><dl className="kv" style={{ margin: 0 }}>
              <dt>Seed</dt><dd><SeedLine s0={s?.seed0} s1={s?.seed1} /></dd>
              <dt>候选</dt><dd className="num">{s?.candidateCount ?? '—'} 个符合条件</dd>
              <dt>判闪阈值</dt><dd className="num">{cfg.shinyThresholdSec.toFixed(2)} 秒</dd>
              {starter && <><dt>可调整</dt><dd className="dim" style={{ fontSize: 12 }}>眼睛 ROI 与匹配阈值、delay 策略、判闪阈值（停止后修改）</dd></>}
            </dl></div>
          </div>
        </div>
      </div>
      {delayOpen && <DelayModal cfg={cfg} onClose={() => setDelayOpen(false)} onChange={(d) => { api().request('hunt.saveConfig', { config: { ...cfg, delay: d } }); toast('delay 策略已更新，下一轮生效；本轮仍使用冻结值', 'good'); }} />}
    </div>
  );
}

export { phaseName, normSeed, getState };
