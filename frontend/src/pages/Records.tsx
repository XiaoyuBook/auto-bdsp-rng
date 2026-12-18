import { useEffect, useRef, useState } from 'react';
import type { Candidate, RecordScope, ReverseEvidence, RoundSummary, SearchSnapshot, StopReport, TimelineItem } from '../contract/types';
import { api, getState, openLog, toast, useStore } from '../store';
import { I } from '../ui/icons';
import { IvCell, Seed, Seg, Shiny, Sprite, useMask } from '../ui/common';
import { ControllerNeutralInfo, OUTCOME, Timeline, phaseName } from '../ui/run';
import { fmtClock, fmtInt } from '../lib/format';
import { errorText } from '../lib/frames';
import { spName } from '../data/game';
import './records.css';

const PER_PAGE = 100;

type RoundKey = Pick<RoundSummary, 'runId' | 'round'>;
const SNAPSHOT_LABELS = { initial: '首次搜索', refilter: '重新筛选', reseed: '换 Seed', legacy: '本轮候选' };
const REVERSE_LABELS = { none: '无匹配', unique: '唯一匹配', multiple: '多重匹配' };

// SPEC-19：反查和锁定行可能同 Adv。有快照时用行号，旧轮次和缺省行号兼容候选 ID。
function recordRowKey(row: Candidate, snapshotId?: string) {
  return snapshotId ? row.rowId ?? row.id : row.id;
}

export function RecordsPage() {
  const nav = useStore((s) => s.nav);
  const { runId, round, candidate, snapshotId } = nav.params ?? {};
  return <RecordsView key={nav.seq} initialRun={typeof runId === 'string' ? runId : undefined}
    initialRound={typeof round === 'number' ? round : undefined} initialSnapshot={typeof snapshotId === 'string' ? snapshotId : undefined} initialCandidate={typeof candidate === 'string' ? candidate : undefined} />;
}

function RecordsView({ initialRun, initialRound, initialCandidate, initialSnapshot }: { initialRun?: string; initialRound?: number; initialCandidate?: string; initialSnapshot?: string }) {
  const task = useStore((s) => s.task, (a, b) => a?.status === b?.status && a?.summary === b?.summary && a?.locked === b?.locked && a?.searchSnapshot === b?.searchSnapshot);
  const connected = useStore((s) => s.connected);
  const hasStoppedTidRows = useStore((s) => s.task?.kind === 'tid' && s.task.status === 'stopped' && s.task.tidMatches !== undefined);
  const recordsRevision = useStore((s) => s.recordsRevision);
  const initialRevision = useRef(recordsRevision);
  const [roundList, setRoundList] = useState<{ revision: number; rows: RoundSummary[] }>();
  const rounds = roundList?.revision === recordsRevision ? roundList.rows : [];
  const [picked, setPicked] = useState<RoundKey | undefined>(
    initialRun !== undefined && initialRound !== undefined ? { runId: initialRun, round: initialRound } : undefined,
  );
  const [filter, setFilter] = useState<'all' | 'issue'>('all');
  const [error, setError] = useState('');
  const [notice, setNotice] = useState('');
  const [refresh, setRefresh] = useState(0);
  const [busy, setBusy] = useState(false);
  const [clearing, setClearing] = useState(false);
  const clearRevision = useRef(0);
  const activity = useStore((s) => s.activity);
  const [operationId, setOperationId] = useState<string>();
  const saving = activity.blockers.some((item) => item.id === operationId && item.stage === 'saving');
  const pickedRound = rounds.find(({ runId, round }) => runId === picked?.runId && round === picked?.round);
  const current = pickedRound ?? (picked ? undefined : rounds.find((r) => r.runId === initialRun) ?? rounds[0]);
  const visibleRounds = filter === 'all' ? rounds : rounds.filter((r) => !['notShiny', 'running', 'named'].includes(r.outcome));
  const groupedRounds = new Map<string, RoundSummary[]>();
  for (const row of visibleRounds) {
    const group = groupedRounds.get(row.runId) ?? [];
    if (!groupedRounds.has(row.runId)) groupedRounds.set(row.runId, group);
    group.push(row);
  }

  useEffect(() => {
    if (!connected || clearing) return;
    let active = true;
    const revision = clearRevision.current;
    const isCurrent = () => active && revision === clearRevision.current && getState().recordsRevision === recordsRevision;
    api().request('records.rounds', {}).then((rows) => {
      if (!isCurrent()) return;
      setRoundList({ revision: recordsRevision, rows: [...rows].sort((a, b) => b.startedAt - a.startedAt || b.round - a.round) });
      if (recordsRevision !== initialRevision.current) {
        setPicked((previous) => previous && rows.some((row) => row.runId === previous.runId && row.round === previous.round) ? previous : undefined);
      }
    }).catch((err: unknown) => { if (isCurrent()) setError(errorText(err)); });
    return () => { active = false; };
  }, [connected, task?.summary, task?.status, recordsRevision, refresh, clearing]);

  const transfer = async (kind: 'copy' | 'export', scope: RecordScope) => {
    const id = crypto.randomUUID();
    setOperationId(id);
    setBusy(true);
    setError('');
    try {
      const result = await api().request(kind === 'copy' ? 'records.copy' : 'records.export', { ...scope, operationId: id });
      if (!result.cancelled) toast(`已${kind === 'copy' ? '复制' : '导出'} ${fmtInt(result.rows)} 条记录`, 'good');
    } catch (err) {
      setError(errorText(err));
    } finally {
      setBusy(false);
      setOperationId(undefined);
    }
  };

  const clearRecords = async () => {
    // SPEC-LOOP：清理范围是整个会话的已结束轮次，筛选条件不缩小范围，运行中的一轮仍需反查和停机保护。
    if (busy || !confirm('将清空本次会话中所有已结束轮次的历史记录、候选和自动 TID 行表。正在执行的轮次、独立 ID 表和已进入保存阶段的导出会保留。')) return;
    setBusy(true);
    setClearing(true);
    setError('');
    setNotice('');
    try {
      const result = await api().request('records.clear', {});
      clearRevision.current++;
      setRoundList(undefined);
      setPicked(undefined);
      setNotice(`已清空 ${fmtInt(result.cleared)} 轮历史记录`);
      setRefresh((value) => value + 1);
    } catch (err) {
      setError(errorText(err));
    } finally {
      setClearing(false);
      setBusy(false);
    }
  };

  return (
    <div className="page wide records-page">
      <div className="page-h records-heading">
        <h1>轮次记录</h1>
        <span className="sub">当前会话的 Seed、候选和结果。</span>
        <span className="sp" />
        <div className="row wrap">
          <TransferButtons scope={{ scope: 'session' }} label="会话" disabled={busy || !rounds.length || activity.mode !== 'normal'} transfer={transfer} />
          {operationId && (saving ? <span role="status">保存中</span> : <button className="btn sm" onClick={() => {
            void api().request('records.cancelTransfer', { operationId }).catch((err: unknown) => setError(errorText(err)));
          }}>取消准备</button>)}
          <button className="btn danger sm" disabled={busy || (!rounds.length && !hasStoppedTidRows)} onClick={clearRecords}>清空历史记录</button>
        </div>
      </div>
      {notice && <div className="dim" role="status">{notice}</div>}
      {error && <div className="callout warn" role="alert">{error}</div>}
      <div className="split records-split">
        <div className="card records-sidebar">
          <div className="card-h">
            <Seg value={filter} onChange={setFilter} options={[{ v: 'all', l: '全部' }, { v: 'issue', l: '需关注' }]} />
            <span className="sp" /><span className="dim num">{visibleRounds.length} 轮</span>
          </div>
          <div className="list records-rounds" data-testid="round-list">
            {[...groupedRounds].map(([runId, rows]) => (
              <div key={runId}>
                <div className="picker-g">运行 <span className="mono">{runId}</span></div>
                {rows.map((r) => {
                  const outcome = OUTCOME[r.outcome] ?? { l: r.outcome, tone: '' };
                  const selected = current?.runId === r.runId && current.round === r.round;
                  return (
                    <button key={r.round} type="button" className={'list-i records-round' + (selected ? ' on' : '')}
                      aria-pressed={selected} onClick={() => setPicked({ runId: r.runId, round: r.round })}>
                      {r.frozen.species ? <Sprite id={r.frozen.species} size="sm" /> : <I.tid s={16} className="dim" />}
                      <span className="num">#{r.round}</span>
                      <span className="dim num" style={{ fontSize: 11.5 }}>{fmtClock(r.startedAt, false)}</span>
                      <span className="sp" />
                      <span className={'tag ' + outcome.tone}>{outcome.l}</span>
                    </button>
                  );
                })}
              </div>
            ))}
            {!visibleRounds.length && <div className="empty">{rounds.length ? '没有需关注的轮次' : '还没有轮次记录'}</div>}
          </div>
        </div>
        {current ? <RoundDetails key={JSON.stringify([refresh, recordsRevision, current.runId, current.round])} round={current} taskStatus={task?.status}
          activeSummary={task?.summary} activeSnapshot={task?.searchSnapshot} busy={busy || activity.mode !== 'normal'} transfer={transfer}
          initialSnapshot={!refresh && recordsRevision === initialRevision.current && current.runId === initialRun && current.round === initialRound ? initialSnapshot : undefined}
          initialCandidate={!refresh && recordsRevision === initialRevision.current && current.runId === initialRun && current.round === initialRound ? initialCandidate : undefined} />
          : <div className="empty">{picked && rounds.length ? '该轮次已不在历史记录中' : '选择左侧的轮次'}</div>}
      </div>
    </div>
  );
}

interface TransferProps {
  transfer: (kind: 'copy' | 'export', scope: RecordScope) => void;
  disabled: boolean;
}

function TransferButtons({ scope, label, disabled, transfer }: TransferProps & { scope: RecordScope; label: string }) {
  return <>
    <button className="btn sm" disabled={disabled} onClick={() => transfer('copy', scope)}><I.copy s={13} />复制{label}</button>
    <button className="btn sm" disabled={disabled} onClick={() => transfer('export', scope)}><I.download s={13} />导出{label}</button>
  </>;
}

function RoundDetails({ round, taskStatus, activeSummary, activeSnapshot, initialCandidate, initialSnapshot, busy, transfer }: {
  round: RoundSummary;
  taskStatus?: string;
  activeSummary?: RoundSummary;
  activeSnapshot?: SearchSnapshot;
  initialCandidate?: string;
  initialSnapshot?: string;
  busy: boolean;
  transfer: TransferProps['transfer'];
}) {
  const { runId, round: roundNumber } = round;
  const active = activeSummary?.runId === runId && activeSummary.round === roundNumber;
  const activeRevision = active ? activeSummary : undefined;
  const [timeline, setTimeline] = useState<TimelineItem[]>([]);
  const [report, setReport] = useState<StopReport | null>(null);
  const [error, setError] = useState('');
  const [query, setQuery] = useState('');
  const [snapshots, setSnapshots] = useState<SearchSnapshot[]>([]);
  const [pickedSnapshot, setPickedSnapshot] = useState(initialSnapshot);
  const [evidence, setEvidence] = useState<{ snapshotId: string; rows: ReverseEvidence[] }>();
  const snapshotId = pickedSnapshot ?? round.snapshotId ?? snapshots.at(-1)?.snapshotId;
  const snapshot = snapshots.find((item) => item.snapshotId === snapshotId);
  const evidenceRows = evidence?.snapshotId === snapshotId ? evidence?.rows : undefined;
  const snapshotRevision = active && activeSnapshot?.runId === runId && activeSnapshot.round === roundNumber ? activeSnapshot : undefined;
  const [page, setPage] = useState(0);
  const [results, setResults] = useState<{ total: number; rows: Candidate[] }>({ total: 0, rows: [] });
  const [loadedKey, setLoadedKey] = useState('');
  const [loading, setLoading] = useState(true);
  const [selection, setSelection] = useState<string | undefined>(initialCandidate);
  const [locate, setLocate] = useState<string | undefined>(initialCandidate);
  const [scrollTarget, setScrollTarget] = useState<string>();
  const table = useRef<HTMLTableElement>(null);
  const resultKey = JSON.stringify([snapshotId, query.trim(), page]);
  const visibleRows = loadedKey === resultKey ? results.rows : [];
  const outcome = OUTCOME[round.outcome] ?? { l: round.outcome, tone: '' };
  const key = { runId, round: roundNumber };
  const snapshotScope: RecordScope = snapshotId ? { ...key, snapshotId, scope: 'snapshot' } : key;
  const selectedScope = snapshotId ? { ...snapshotScope, rowId: selection } : { ...key, candidateId: selection };

  useEffect(() => {
    if (round.kind === 'tid') return;
    let current = true;
    api().request('records.snapshots', { runId, round: roundNumber }).then((items) => {
      if (current) setSnapshots(items);
    }).catch((err: unknown) => { if (current) setError(errorText(err)); });
    return () => { current = false; };
  }, [runId, roundNumber, round.kind, round.snapshotId, snapshotRevision, taskStatus]);

  useEffect(() => {
    if (!snapshotId) return;
    let current = true;
    api().request('records.reverseEvidence', { snapshotId }).then((rows) => {
      if (current) setEvidence({ snapshotId, rows });
    }).catch((err: unknown) => { if (current) setError(errorText(err)); });
    return () => { current = false; };
  }, [snapshotId, snapshot, snapshotRevision, taskStatus]);

  useEffect(() => {
    let current = true;
    const payload = { runId, round: roundNumber };
    api().request('records.timeline', payload).then((entries) => { if (current) setTimeline(entries); })
      .catch((err: unknown) => { if (current) setError(errorText(err)); });
    api().request('records.stopReport', payload).then((value) => { if (current) setReport(value); })
      .catch((err: unknown) => { if (current) setError(errorText(err)); });
    return () => { current = false; };
  }, [runId, roundNumber, activeRevision, taskStatus]);

  useEffect(() => {
    if (!locate || round.kind === 'tid') return;
    let current = true;
    api().request('records.candidates', { runId, round: roundNumber, offset: 0, limit: 1, ...(snapshotId ? { snapshotId, rowId: locate } : { candidateId: locate }) }).then(({ foundIndex, rows }) => {
      if (!current) return;
      if (foundIndex !== undefined) {
        setPage(Math.floor(foundIndex / PER_PAGE));
        // SPEC-19：旧停机报告传候选 ID，按网关返回的快照行号统一高亮、滚动和导出。
        const selected = rows[0] ? recordRowKey(rows[0], snapshotId) : locate;
        setSelection(selected);
        setScrollTarget(selected);
      } else if (!rows.length) {
        setSelection(undefined);
        setError('该候选已不在本轮记录中。');
      }
      setLocate(undefined);
    }).catch((err: unknown) => { if (current) { setError(errorText(err)); setLocate(undefined); } });
    return () => { current = false; };
  }, [runId, roundNumber, locate, round.kind, snapshotId]);

  useEffect(() => {
    if (round.kind === 'tid' || locate) return;
    let current = true;
    setLoading(true);
    api().request('records.candidates', { runId, round: roundNumber, offset: page * PER_PAGE, limit: PER_PAGE, snapshotId, q: query.trim() || undefined }).then((result) => {
      if (!current) return;
      const lastPage = Math.max(0, Math.ceil(result.total / PER_PAGE) - 1);
      if (page > lastPage) {
        setPage(lastPage);
        return;
      }
      setResults(result);
      setLoadedKey(resultKey);
      setLoading(false);
    }).catch((err: unknown) => { if (current) { setError(errorText(err)); setLoading(false); } });
    return () => { current = false; };
  }, [runId, roundNumber, query, page, resultKey, locate, activeRevision, round.candidateCount, round.outcome, round.kind, snapshotId, snapshot, snapshotRevision]);

  useEffect(() => {
    if (!scrollTarget || loadedKey !== resultKey || !table.current) return;
    const target = Array.from(table.current.querySelectorAll('tr[data-cid]')).find((row) => (row as HTMLElement).dataset.cid === scrollTarget);
    if (!target) return;
    target.scrollIntoView({ block: 'center', behavior: 'smooth' });
    setScrollTarget(undefined);
  }, [scrollTarget, loadedKey, resultKey, results]);

  const chooseEvidence = (candidateId: string, candidateSnapshot?: string) => {
    if (candidateSnapshot) setPickedSnapshot(candidateSnapshot);
    setQuery('');
    setSelection(candidateId);
    setLocate(candidateId);
    setError('');
  };

  return <div className="col records-detail">
    {error && <div className="callout warn" role="alert">{error}</div>}
    <section className="card">
      <div className="card-h">
        <h3 data-testid="record-round">运行 {runId} · 第 {roundNumber} 轮 · {round.kind === 'tid' ? 'TID' : spName(round.frozen.species)}</h3>
        <span className={'tag ' + outcome.tone}>{outcome.l}</span>
        {round.researchCount > 0 && <span className="tag link">同轮重搜 ×{round.researchCount}</span>}
        <span className="sp" />
        <button className="btn sm" onClick={() => openLog(key)} data-testid="record-log"><I.log s={13} />查看本轮日志</button>
        <TransferButtons scope={{ ...key, scope: 'round' }} label="整轮" disabled={busy} transfer={transfer} />
      </div>
      <div className="card-b">
        <dl className="kv records-seed">
          <dt>Seed0</dt><dd><Seed v={round.seed0} label="Seed0" /></dd>
          <dt>本轮 delay</dt><dd className="num">{round.frozen.delay}{round.kind !== 'tid' && round.actualDelay !== undefined && <span className="dim">（反查实际 {round.actualDelay}）</span>}</dd>
          <dt>Seed1</dt><dd><Seed v={round.seed1} label="Seed1" /></dd>
          <dt>锁定 Adv</dt><dd className="num">{fmtInt(round.lockedAdv)}</dd>
          <dt>开始</dt><dd className="num">{fmtClock(round.startedAt)}</dd>
          <dt>候选</dt><dd className="num">{fmtInt(round.candidateCount)}</dd>
        </dl>
        {/* SPEC-24: 轮次没有停机报告时也要提醒玩家核对训练家卡片。 */}
        {round.kind === 'tid' && round.outcome === 'named' && !report && <div className="callout">请在游戏中核对实际 TID。</div>}
        {report && <RecordStopEvidence report={report} showCandidate={chooseEvidence} />}
        {round.warnings.length > 0 && <div className="callout warn" style={{ marginTop: 10 }}><I.warn s={14} />{round.warnings.join('；')}</div>}
      </div>
    </section>
    <section className="card">
      <div className="card-h"><h3>经过</h3></div>
      <Timeline items={timeline} emptyText="此轮没有记录事件" />
    </section>
    {round.kind !== 'tid' && <section className="card records-table-card">
      <div className="card-h">
        <h3>候选快照</h3>
        {snapshots.length > 0 && <label className="row">
          <span className="sr-only">搜索快照</span><select className="sel sm" aria-label="搜索快照" value={snapshotId ?? ''} onChange={(event) => {
            setPickedSnapshot(event.target.value);
            setPage(0);
            setSelection(undefined);
            setLocate(undefined);
            setScrollTarget(undefined);
          }}>
            {snapshots.map((item, index) => <option key={item.snapshotId} value={item.snapshotId}>{SNAPSHOT_LABELS[item.kind] ?? item.kind} · {index + 1} · {fmtInt(item.rawCount)} 条</option>)}
          </select>
        </label>}
        <span className="dim num" style={{ fontSize: 12 }}>{loading || locate || loadedKey !== resultKey ? '查询中…' : `${fmtInt(results.total)} 条`}</span>
        <span className="sp" />
        <input className="inp sm" style={{ width: 160 }} aria-label="搜索本轮全部候选" placeholder="Adv / 性格 / PID" value={query} onChange={(e) => {
          setQuery(e.target.value);
          setPage(0);
          setLocate(undefined);
          setScrollTarget(undefined);
          setError('');
        }} />
        {snapshotId && <TransferButtons scope={snapshotScope} label="快照" disabled={busy} transfer={transfer} />}
        <TransferButtons scope={selectedScope} label="所选" disabled={busy || !selection} transfer={transfer} />
      </div>
      {snapshot && <div className="row wrap card-b">
        {/* 兼容嵌套 seed 对象与历史顶层 seed0/seed1，避免快照结构缺省时触发渲染异常导致黑屏。 */}
        <Seed label="Seed0" v={snapshot.seed?.seed0 ?? snapshot.seed0} /><Seed label="Seed1" v={snapshot.seed?.seed1 ?? snapshot.seed1} />
        <span>候选 {fmtInt(snapshot.rawCount)} · 可触发 {fmtInt(snapshot.reachableCount)}</span>
        {snapshot.lockedRowId && <button className="btn xs" onClick={() => chooseEvidence(snapshot.lockedRowId!, snapshotId)}>定位锁定目标{snapshot.lockedAdv !== undefined ? ` · Adv ${fmtInt(snapshot.lockedAdv)}` : ''}</button>}
      </div>}
      {evidenceRows?.length ? <div className="card-b col">
        {evidenceRows.map((item) => <div className="row wrap" key={item.evidenceId}>
          <span className="tag sig">反查 · {REVERSE_LABELS[item.matchKind] ?? item.matchKind}</span>
          {item.rows?.map((row) => {
            const id = recordRowKey(row, snapshotId);
            return <button className="btn xs" key={id} aria-pressed={selection === id}
              onClick={() => chooseEvidence(id, item.snapshotId)}>Adv {fmtInt(row.adv)} · PID {row.pid}</button>;
          })}
        </div>)}
      </div> : null}
      <div className="tbl-wrap records-table">
        <table className="tbl" data-testid="record-cands" ref={table}>
          <thead><tr><th scope="col">选择</th><th scope="col">状态</th><th scope="col" className="r">Adv</th><th scope="col">异色</th><th scope="col">性格</th><th scope="col">个性</th>
            {['HP', '攻', '防', '特攻', '特防', '速'].map((name) => <th key={name} scope="col" className="r">{name}</th>)}
            <th scope="col" className="c">特性</th><th scope="col">PID</th><th scope="col">EC</th><th scope="col">命中条件组</th><th scope="col">同步来源</th>
          </tr></thead>
          <tbody>{visibleRows.map((candidate) => {
            // SPEC-19：桌面端唯一命中只带 unique，多重命中才带 matched。
            const unique = candidate.tags?.includes('unique');
            const matched = unique || candidate.tags?.includes('matched');
            const locked = candidate.tags?.includes('locked');
            const syncLabel = candidate.syncSource === 'sync' || candidate.tags?.includes('synced') ? '同步' : candidate.source === 'reverse' ? '反查' : candidate.syncSource === 'no_sync' || candidate.source === 'normal' ? '未同步' : '—';
            const id = recordRowKey(candidate, snapshotId);
            const selected = selection === id;
            return <tr key={id} data-cid={id}
              className={`${selected ? 'sel ' : ''}${candidate.shiny !== 'none' ? 'hl-gold' : locked ? 'hl' : ''}`}
              onClick={() => setSelection(id)}>
              <td><input type="radio" name="record-selection" aria-label={`选择 Adv ${candidate.adv}`} checked={selected} onChange={() => setSelection(id)} /></td>
              <td>
                {matched && <span className={'tag ' + (unique ? 'gold' : 'sig')}>{unique ? '反查唯一匹配' : '反查匹配'}</span>}
                {locked && <span className="tag sig">锁定目标</span>}
              </td>
              <td className="r num">{fmtInt(candidate.adv)}</td><td><Shiny v={candidate.shiny} /></td>
              <td>{candidate.nature}</td><td className="dim">{candidate.characteristic}</td>
              {candidate.ivs.map((v, i) => <td key={i} className="r"><IvCell v={v} /></td>)}
              <td className="c">{candidate.ability}</td><td className="mono">{candidate.pid}</td><td className="mono">{candidate.ec}</td>
              <td>{candidate.matchedGroups?.map((index) => index + 1).join('、') || '—'}</td>
              <td>{syncLabel}</td>
            </tr>;
          })}</tbody>
        </table>
        {!loading && !locate && loadedKey === resultKey && !visibleRows.length && <div className="empty">{query.trim() ? '没有符合条件的候选' : '本轮没有候选'}</div>}
      </div>
      {loadedKey === resultKey && results.total > PER_PAGE && <div className="pager records-pager">
        <button className="btn xs" disabled={page === 0 || loading} onClick={() => setPage((value) => value - 1)}>上一页</button>
        <span className="num">{page + 1} / {Math.ceil(results.total / PER_PAGE)}</span>
        <button className="btn xs" disabled={(page + 1) * PER_PAGE >= results.total || loading} onClick={() => setPage((value) => value + 1)}>下一页</button>
      </div>}
    </section>}
  </div>;
}

function RecordStopEvidence({ report, showCandidate }: { report: StopReport; showCandidate: (id: string, snapshotId?: string) => void }) {
  const mask = useMask();
  return <section className="callout records-stop" data-testid="record-report">
    <I.info s={14} />
    <div className="col" style={{ gap: 5 }}>
      <b>{report.title}</b>
      <div>{mask(report.detail)}</div>
      <dl className="kv" style={{ margin: 0 }}>
        <dt>停止阶段</dt><dd>{phaseName(report.phase)}</dd>
        <dt>后续输入</dt><dd>{report.inputsStopped === true ? '已停止后续输入' : report.inputsStopped === false ? '停止未确认' : '无确认记录'}</dd>
        <dt>停机帧</dt><dd>{report.framePath ? <>已保存 <span className="mono">{mask(report.framePath)}</span></> : '无保存记录'}</dd>
        {report.evidence.map((item, index) => <EvidencePair key={index} label={item.label} value={item.value} />)}
      </dl>
      <ControllerNeutralInfo receipt={report.controllerNeutral} />
      {report.candidateRefs?.length ? <div className="row wrap">
        {report.candidateRefs.map((ref, index) => <button key={ref.rowId} className="btn xs" onClick={() => showCandidate(ref.rowId, ref.snapshotId)}>定位反查候选 {index + 1}</button>)}
      </div> : report.candidateIds.length > 0 && <div className="row wrap">
        {report.candidateIds.map((id) => <button key={id} className="btn xs" onClick={() => showCandidate(id)}>定位候选 {id}</button>)}
      </div>}
    </div>
  </section>;
}

function EvidencePair({ label, value }: { label: string; value: string }) {
  return <><dt>{label}</dt><dd>{value}</dd></>;
}
