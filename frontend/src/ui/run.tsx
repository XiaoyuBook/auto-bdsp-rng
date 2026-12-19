import { useEffect, useState } from 'react';
import type { Candidate, ControllerNeutral, Phase, StopReport, TimelineItem } from '../contract/types';
import { api, etaNow, isBlinkPhase, navigate, openLog, pastTrigger, projectedAdv, stopTask, targetEtaNow, taskStopping, type TaskView } from '../store';
import { errorText } from '../lib/frames';
import { fmtClock, fmtDuration, fmtElapsed, fmtInt, tid6 } from '../lib/format';
import { I, Spinner } from './icons';
import { IvCell, Seed, Shiny, Sprite, useNow } from './common';
import { NATURES, STATS_SHORT, spName } from '../data/game';
import { PALETTE } from './palette';

// ───────── 阶段条 ─────────
export const HUNT_PHASES: Array<{ k: Phase[]; l: string }> = [
  { k: ['seedScript'], l: '测种' },
  { k: ['capture', 'reseed'], l: '捕获' },
  { k: ['search'], l: '搜索' },
  { k: ['advance', 'transition'], l: '过帧' },
  { k: ['correction'], l: '校正' },
  { k: ['waitTrigger'], l: '等待触发' },
  { k: ['shiny'], l: '撞闪' },
  { k: ['ocr'], l: '判闪' },
  { k: ['reverse', 'escape'], l: '反查' },
];
export const STARTER_PHASES: Array<{ k: Phase[]; l: string }> = [
  { k: ['seedScript'], l: '测种' },
  { k: ['capture'], l: '捕获' },
  { k: ['search'], l: '搜索' },
  { k: ['starterDialog', 'waitTrigger'], l: '对话推进' },
  { k: ['shiny'], l: '选择精灵' },
  { k: ['ocr'], l: '判闪' },
  { k: ['reverse'], l: '反查' },
];
export const TID_PHASES: Array<{ k: Phase[]; l: string }> = [
  { k: ['seedScript'], l: '测种' },
  { k: ['capture'], l: '捕获' },
  { k: ['search'], l: '搜索' },
  { k: ['waitTrigger'], l: '等待触发' },
  { k: ['naming'], l: '取名' },
];

/** 当前阶段的推进比例：眨眼阶段按已计眨眼，等待触发按已推进的帧，撞闪按触发帧到目标的预计推进；其余阶段没有可量化的进度。 */
export function phaseProgress(task: Pick<TaskView, 'phase' | 'capture' | 'progress'>, now?: number): number | undefined {
  if (isBlinkPhase(task.phase) && task.capture && task.capture.total > 0) return task.capture.done / task.capture.total;
  const p = task.progress;
  if (task.phase === 'shiny' && p && pastTrigger(task)) {
    const span = p.targetAdv - p.triggerAdv;
    return span > 0 ? (projectedAdv(p, now) - p.triggerAdv) / span : 1;
  }
  if ((task.phase === 'waitTrigger' || task.phase === 'starterDialog') && p) {
    const span = p.triggerAdv - p.waitStartAdv;
    return span > 0 ? (p.currentAdv - p.waitStartAdv) / span : 1;
  }
  return undefined;
}

/** 当前阶段进度环的周长（r = 10.5 的圆）。 */
const RING = 2 * Math.PI * 10.5;

/**
 * 流程阶段条：节点由连线串起，已完成为实心勾，当前阶段放大并带光晕，
 * `progress`（0–1）给出时用进度环显示本阶段的推进（眨眼计数、等待触发的帧进度）。
 */
export function PhaseStrip({ phases, phase, stopped, startSkip, progress }: { phases: Array<{ k: Phase[]; l: string }>; phase: Phase; stopped?: Phase; startSkip?: number; progress?: number }) {
  const cur = phases.findIndex((p) => p.k.includes(stopped ?? phase));
  const ratio = progress === undefined || !Number.isFinite(progress) ? undefined : Math.min(1, Math.max(0, progress));
  return (
    <div className="phases" role="list" aria-label="流程阶段" style={{ gridTemplateColumns: `repeat(${phases.length}, minmax(52px, 1fr))` }}>
      {phases.map((p, i) => {
        const skip = startSkip !== undefined && i < startSkip && i !== cur;
        const cls = i === cur ? (stopped ? 'stop' : 'cur') : skip ? 'skip' : i < cur ? 'done' : '';
        // 连线状态跟随左侧节点：通往已走过阶段的线为实线，跳过的起点为虚线。
        const lead = i === 0 ? '' : skip || (startSkip !== undefined && i === startSkip && i <= cur) ? 'skip' : i <= cur ? 'done' : '';
        return (
          <div key={p.l} className={'ph ' + cls + (lead ? ' lead-' + lead : '')} role="listitem" aria-current={i === cur ? 'step' : undefined}>
            <span className="ph-dot">
              {cls === 'done' && <I.check s={10} />}
              {cls === 'stop' && <I.x s={9} />}
              {cls === 'cur' && ratio !== undefined && (
                <svg className="ph-ring" viewBox="0 0 24 24" aria-hidden="true">
                  <circle cx="12" cy="12" r="10.5" />
                  {ratio > 0 && <circle cx="12" cy="12" r="10.5" className="ph-ring-v" strokeDasharray={RING} strokeDashoffset={RING * (1 - ratio)} />}
                </svg>
              )}
            </span>
            <span className="ph-l">{p.l}</span>
          </div>
        );
      })}
    </div>
  );
}

// ───────── Adv 轴 ─────────
// SPEC-03/07/14：进度轴只显示后台上报的帧数。放大短区间只影响绘图，不改倒计时和触发帧。
// SPEC-14：取名按目标 Adv 提前启动，不涉及宝可梦遭遇。图例和配置页使用相同含义。
export function AdvAxis({ p, delay, waitFrames, delayLabel = '按键到遭遇的延迟', triggerLabel = '触发帧', targetLabel = '目标 Adv' }: { p: NonNullable<TaskView['progress']>; delay: number; waitFrames: number; delayLabel?: string; triggerLabel?: string; targetLabel?: string }) {
  const start = p.waitStartAdv;
  // SPEC-07/14：顺延后可能只等一帧。两个非空区间各留至少 18% 放标签，
  // 同帧的触发点与端点合并，不能为了显示宽度画出不存在的 delay。
  const lead = Math.max(0, p.triggerAdv - start);
  const tail = p.targetAdv - p.triggerAdv;
  const share = lead / Math.max(1, lead + tail);
  const trigger = !tail ? 1 : !lead ? 0 : Math.max(0.18, Math.min(0.82, share));
  const pos = (a: number) => a < p.triggerAdv
    ? (a - start) / Math.max(1, lead) * trigger
    : trigger + (a - p.triggerAdv) / Math.max(1, tail) * (1 - trigger);
  const cur = Math.min(1, Math.max(0, pos(p.currentAdv)));
  const pct = (x: number) => `${(x * 100).toFixed(3)}%`;
  return (
    <div>
      <div className="axis" data-testid="adv-axis">
        <div className="axis-track">
          <div className="axis-fill" style={{ width: pct(cur) }} />
          {waitFrames > 0 && <div className="axis-seg wait" style={{ left: pct(trigger), width: pct(pos(p.triggerAdv + waitFrames) - trigger) }} title={`撞闪脚本内部等待 _闪帧 ${waitFrames}`} />}
          {delay > 0 && <div className="axis-seg delay" style={{ left: pct(pos(p.triggerAdv + waitFrames)), width: pct(1 - pos(p.triggerAdv + waitFrames)) }} title={`本轮 delay ${delay}`} />}
          <div className="axis-mark bottom" style={{ left: 0, transform: 'none', alignItems: 'flex-start' }}><span className="num">{fmtInt(start)}</span><span className="dim">{trigger === 0 ? `开始等待 · ${triggerLabel}` : '开始等待'}</span></div>
          <div className="axis-mark cur" style={{ left: pct(cur), top: -26, ...(cur < 0.1 ? { transform: 'none', alignItems: 'flex-start' } : cur > 0.9 ? { transform: 'translateX(-100%)', alignItems: 'flex-end' } : {}) }}><span className="num">当前 {fmtInt(p.currentAdv)}</span></div>
          {lead > 0 && tail > 0 && <div className="axis-mark trig bottom" style={{ left: pct(trigger) }}><span className="num">{fmtInt(p.triggerAdv)}</span><span>{triggerLabel}</span></div>}
          <div className="axis-mark tgt bottom" style={{ left: '100%', transform: 'translateX(-100%)', alignItems: 'flex-end' }}><span className="num">{fmtInt(p.targetAdv)}</span><span>{tail === 0 ? `${triggerLabel} · ${targetLabel}` : targetLabel}</span></div>
        </div>
      </div>
      <div className="axis-legend">
        <span><i style={{ background: 'var(--sig)' }} />已推进</span>
        {waitFrames > 0 && <span><i style={{ background: 'rgba(242, 193, 78, 0.6)' }} />_闪帧 {waitFrames}（脚本内部等待）</span>}
        <span><i style={{ background: PALETTE.linkSoft }} />delay {delay}（{delayLabel}）</span>
        {lead > 0 && tail > 0 && trigger !== share && <span className="dim">· {trigger > share ? '等待段' : '末段'}已放大显示</span>}
      </div>
    </div>
  );
}

// ───────── 倒计时 ─────────
export function Countdown({ task, label, toTarget }: { task: TaskView; label: string; toTarget?: boolean }) {
  // SPEC-03/14：定时器只触发重绘，首份进度和后续采样都要在渲染时读钟。
  useNow(100, !!task.progress && task.status === 'running');
  const eta = toTarget ? targetEtaNow(task.progress) : etaNow(task.progress);
  return (
    <div className="big mono" data-testid="countdown">
      <small>{label}</small>
      {task.progress ? fmtDuration(eta) : '—'}
    </div>
  );
}

// ───────── 时间线 ─────────
export function Timeline({ items, nowText, emptyText = '本轮尚无事件' }: { items: TimelineItem[]; nowText?: string; emptyText?: string }) {
  const [el, setEl] = useState<HTMLUListElement | null>(null);
  useEffect(() => {
    if (el) el.scrollTop = el.scrollHeight;
  }, [el, items.length, nowText]);
  return (
    <ul className="tl" ref={setEl} data-testid="timeline">
      {items.map((t) => (
        <li key={t.id} className={t.kind}>
          <time>{fmtClock(t.ts)}</time>
          <span className="bul" />
          <span>{t.text}</span>
        </li>
      ))}
      {nowText && (
        <li className="now-li">
          <time>现在</time>
          <span className="bul" />
          <span>{nowText}</span>
        </li>
      )}
      {!items.length && !nowText && <li><span /><span /><span className="dim">{emptyText}</span></li>}
    </ul>
  );
}

// ───────── 候选卡 ─────────
export function CandidateCard({ c, title, note }: { c: Candidate; title: string; note?: string }) {
  return (
    <section className="gsec" data-tour="run-locked">
      <h2 className="gsec-t">
        {title}
        {note && <span className="tag link">{note}</span>}
        <span className="gsec-aside"><Shiny v={c.shiny} /></span>
      </h2>
      <div className="grp">
        <div className="cand">
          <b>{spName(c.species)}</b>
          <small>Adv <b className="num">{fmtInt(c.adv)}</b> · {c.nature} · {c.characteristic}</small>
        </div>
        <div className="ivs">
          {c.ivs.map((v, i) => (
            <div key={i}>
              <span>{STATS_SHORT[i]}</span>
              <b><IvCell v={v} /></b>
            </div>
          ))}
        </div>
      </div>
    </section>
  );
}

// ───────── 本轮冻结 ─────────
export function FrozenCard({ task, nextEstimate, nextReason, onOpenDelay }: { task: TaskView; nextEstimate?: number; nextReason?: string; onOpenDelay?: () => void }) {
  const s = task.summary;
  if (!s) return null;
  return (
    <section className="gsec" data-testid="frozen">
      <h2 className="gsec-t">
        本轮 delay
        <span className="gsec-aside"><I.lock s={11} /> 轮次开始时冻结</span>
      </h2>
      <div className="grp">
      <div className="freeze">
        <div>
          <dt>本轮使用</dt>
          <dd className="num">
            {s.frozen.delay} <small>帧</small>
          </dd>
          <div className="dim" style={{ fontSize: 11.5 }}>本轮重搜、续搜、补救测种都沿用此值</div>
        </div>
        <div>
          <dt>下轮预计</dt>
          <dd className="num" style={{ color: nextEstimate !== undefined && nextEstimate !== s.frozen.delay ? 'var(--link)' : undefined }}>
            {nextEstimate ?? '—'} <small>帧</small>
          </dd>
          <div className="dim" style={{ fontSize: 11.5 }}>{nextReason ?? '新反查样本只影响下轮'}</div>
        </div>
      </div>
      {onOpenDelay && (
        <button className="lrow lrow-btn" onClick={onOpenDelay}>
          <span className="lrow-k">调整 delay 策略（下轮生效）</span>
          <I.chevron s={14} className="lrow-chev" />
        </button>
      )}
      </div>
    </section>
  );
}

// ───────── 最近轮次 ─────────
export const OUTCOME: Record<string, { l: string; tone: string }> = {
  running: { l: '进行中', tone: 'sig' },
  notShiny: { l: '未出闪', tone: '' },
  shiny: { l: '出闪', tone: 'gold' },
  noCandidate: { l: '无候选', tone: '' },
  captureExhausted: { l: '测种耗尽', tone: 'bad' },
  missedTrigger: { l: '错过触发帧', tone: 'warn' },
  userStopped: { l: '用户停止', tone: '' },
  deviceLost: { l: '设备断开', tone: 'bad' },
  scriptError: { l: '脚本失败', tone: 'bad' },
  missed: { l: '未命中', tone: 'warn' },
  // SPEC-11/12: 没有判闪证据时提醒人工核对，保留与明确未闪不同的视觉状态。
  unknown: { l: '未判定／待人工核对', tone: 'warn' },
  stopped: { l: '已停止', tone: '' },
  reverseGuard: { l: '反查保护', tone: 'gold' },
  named: { l: '已取名', tone: 'good' },
  starterMissed: { l: '错过选择时机', tone: 'warn' },
};

export function RecentRounds({ task }: { task: TaskView }) {
  const all = [...task.history, ...(task.summary ? [task.summary] : [])].slice(-8);
  if (!all.length) return null;
  return (
    <section className="gsec">
      <h2 className="gsec-t">
        本次运行
        <button className="btn link sm gsec-act" onClick={() => navigate('records', { runId: task.runId })}>全部记录</button>
      </h2>
      <div className="grp grp-pad hist">
        {all.map((r) => {
          const o = OUTCOME[r.outcome];
          return (
            <button key={r.round} className="hist-i" onClick={() => navigate('records', { runId: r.runId, round: r.round })} title={`第 ${r.round} 轮：${o.l}`}>
              <span className="dim num">#{r.round}</span>
              <span className={'tag ' + o.tone}>{o.l}</span>
            </button>
          );
        })}
      </div>
    </section>
  );
}

// ───────── 底部操作栏 ─────────
/** 运行中常驻在页底：左侧是当前状态或停止进度，右侧是停止按钮，滚到哪里都能停。 */
export function RunBar({ task, status }: { task: TaskView; status: string }) {
  if (task.status === 'stopped') return null;
  const stopping = taskStopping(task);
  return (
    <div className="actionbar" data-tour="run-actionbar">
      {stopping || task.status === 'preparing' ? <StoppingNote task={task} /> : (
        <div className="ab-status">
          <span className="dot sig live" />
          <span className="ab-t"><b>运行中：{status}</b><small>第 {task.round} 轮，已运行 {fmtElapsed(Date.now() - task.startedAt)}</small></span>
        </div>
      )}
      <span className="sp" />
      <button className="btn danger lg" onClick={stopTask} disabled={stopping} data-testid="stop">
        {stopping ? <Spinner /> : <I.stop s={13} />}
        {stopping ? '正在停止…' : task.status === 'preparing' ? '取消准备' : '停止'}
      </button>
    </div>
  );
}

// ───────── 停机报告 ─────────
const TONE: Record<string, string> = { reverseGuard: 'warn', shinyFound: 'warn', starterShiny: 'warn', starterUnknown: 'bad', deviceLost: 'bad', scriptError: 'bad', sameSeedNoCandidate: 'bad', missedTrigger: 'bad', captureExhausted: 'bad', completed: 'good', user: '' };

export function ControllerNeutralInfo({ receipt }: { receipt?: ControllerNeutral }) {
  if (!receipt || receipt.status === 'notNeeded') return null;
  const label = { pending: '正在确认控制器释放', confirmed: '已确认控制器回到中性',
    unconfirmed: '控制器中性状态未确认', failed: '控制器释放失败' }[receipt.status];
  const warn = receipt.status === 'unconfirmed' || receipt.status === 'failed';
  return <div className={warn ? 'callout warn' : 'dim'} role={warn ? 'status' : undefined}>
    <b>{label}</b>{receipt.reason && <div>{receipt.reason}</div>}
    {receipt.cleanupError && <div>{receipt.cleanupError}</div>}
    {receipt.guidance && <div>{receipt.guidance}</div>}
  </div>;
}

export function StopReportCard({ report, onBackToConfig, onFix }: { report: StopReport; onBackToConfig: () => void; onFix?: (a: StopReport['suggestions'][number]['action']) => void }) {
  const [cands, setCands] = useState<Candidate[]>([]);
  const [error, setError] = useState('');
  useEffect(() => {
    let active = true;
    setCands([]);
    setError('');
    const refs = report.candidateRefs?.length ? report.candidateRefs : report.candidateIds.map((candidateId) => ({ candidateId }));
    if (!refs.length) return;
    Promise.all(refs.map((ref) =>
      api().request('records.candidates', { runId: report.runId, round: report.round, offset: 0, limit: 1, ...ref })
    )).then((results) => {
      if (active) setCands(results.flatMap((result) => result.rows));
    }).catch((err: unknown) => { if (active) setError(errorText(err)); });
    return () => { active = false; };
  }, [report]);
  const tone = report.outcome === 'named' || report.outcome === 'noCandidate' ? 'good' : TONE[report.outcome ?? report.code] ?? '';
  const Ic = tone === 'good' ? I.check : tone === 'warn' ? I.star : tone === 'bad' ? I.warn : I.stop;
  return (
    <section className={'report ' + tone} data-testid="stop-report" aria-live="polite">
      <div className="report-h">
        <div className="report-ic"><Ic s={18} /></div>
        <div className="grow">
          <div className="dim" style={{ fontSize: 12, marginBottom: 2 }}>
            运行 <span className="mono">{report.runId}</span> · 第 {report.round} 轮 · 停在「{phaseName(report.phase)}」
            {report.inputsStopped === true && <> · <span>已停止后续输入</span></>}
            {report.framePath && <> · <span className="gold" title={report.framePath}>已保存停机帧</span></>}
          </div>
          <h2>{report.title}</h2>
          <p>{report.detail}</p>
        </div>
      </div>
      <ControllerNeutralInfo receipt={report.controllerNeutral} />
      {(report.outcome === 'named' || report.code === 'named') && <div className="callout">请在游戏中核对实际 TID。</div>}
      {report.evidence.length > 0 && (
        <dl className="evidence" style={{ margin: 0 }}>
          {report.evidence.map((e) => (
            <div key={e.label} className={'ev ' + (e.tone ?? '')}>
              <dt>{e.label}</dt>
              <dd>{e.value}</dd>
              {e.compare && <Compare c={e.compare} />}
            </div>
          ))}
        </dl>
      )}
      {error && <div className="callout warn" role="alert">{error}</div>}
      {cands.length > 0 && (
        <div style={{ padding: '12px 16px 0' }}>
          <div className="sec-t">触发保护的候选</div>
          {cands.map((c) => (
            <div key={c.id} className="row wrap" style={{ gap: 14, padding: '8px 10px', borderRadius: 8, background: 'var(--gold-bg)', border: '1px solid var(--gold-line)' }} data-testid="guard-candidate">
              <Sprite id={c.species} />
              <span>Adv <b className="num">{fmtInt(c.adv)}</b></span>
              <Shiny v={c.shiny} />
              <span>{c.nature}</span>
              <span className="dim">{c.characteristic}</span>
              <span className="mono" style={{ fontSize: 12 }}>{c.ivs.join(' / ')}</span>
              <span className="dim mono" style={{ fontSize: 11.5 }}>PID {c.pid}</span>
              <span className="sp" />
              <button className="btn sm" onClick={() => navigate('records', { runId: report.runId, round: report.round, candidate: c.rowId ?? c.id, snapshotId: c.snapshotId })}>在本轮候选中查看</button>
            </div>
          ))}
        </div>
      )}
      <div className="report-f">
        <button className="btn" onClick={() => openLog({ runId: report.runId, round: report.round })} data-testid="open-round-log"><I.log s={14} />本轮日志</button>
        <button className="btn" onClick={() => navigate('records', { runId: report.runId, round: report.round, candidate: report.candidateRefs?.[0]?.rowId ?? report.candidateIds[0], snapshotId: report.candidateRefs?.[0]?.snapshotId })}><I.history s={14} />轮次记录</button>
        {report.suggestions
          .filter((s) => s.action.kind !== 'openRecord')
          .map((s) => (
            <button key={s.label} className="btn" onClick={() => onFix?.(s.action)}>{s.label}</button>
          ))}
        <span className="sp" />
        <button className="btn primary" onClick={onBackToConfig}>返回配置</button>
      </div>
    </section>
  );
}

function Compare({ c }: { c: NonNullable<StopReport['evidence'][number]['compare']> }) {
  const max = Math.max(1, c.threshold, c.measured) * 1.3;
  const th = (c.threshold / max) * 100;
  const me = (c.measured / max) * 100;
  return (
    <div>
      <div className="cmp" style={{ ['--th' as any]: `${th}%`, ['--me' as any]: `${me}%` }}>
        <div className="bar" />
        <div className="th" />
        <div className="me" />
      </div>
      <div className="cmp-l">
        <span>测得 {c.measured}{c.unit}</span>
        <span className="gold">阈值 {c.threshold}{c.unit} · {c.higherMeans}</span>
      </div>
    </div>
  );
}

const PH: Record<string, string> = { seedScript: '测种脚本', capture: '捕获 Seed', search: '搜索', advance: '过帧', transition: '过场', correction: '校正', reseed: '补救重测', waitTrigger: '等待触发帧', shiny: '撞闪', ocr: 'OCR 判闪', reverse: '自动反查', escape: '逃跑续搜', starterDialog: '御三家对话', naming: '取名', idle: '空闲', stopping: '停止' };
export const phaseName = (p: string) => PH[p] ?? p;

// ───────── 运行头部 ─────────
export function StoppingNote({ task }: { task: TaskView }) {
  if (task.status === 'preparing') return <div className="callout" role="status"><Spinner />正在准备</div>;
  if (!taskStopping(task)) return null;
  const now = Date.now();
  return (
    <div className="callout warn" data-testid="stopping">
      <Spinner />
      <span>
        {task.status === 'releasing' ? '正在释放控制器和其他资源…' : '正在取消，等待任务确认…'}
        {task.stopRequestedAt && <span className="dim"> 已等待 {((now - task.stopRequestedAt) / 1000).toFixed(0)} 秒</span>}
      </span>
    </div>
  );
}

export function SeedLine({ s0, s1 }: { s0?: string; s1?: string }) {
  if (!s0) return <span className="dim">尚未捕获</span>;
  return (
    <span className="col" style={{ gap: 0, fontSize: 12 }}>
      <Seed v={s0} label="Seed0" />
      <Seed v={s1} label="Seed1" />
    </span>
  );
}

export { NATURES, tid6 };
