import { useEffect, useMemo, useState } from 'react';
import type { Candidate, RoundSummary, TimelineItem } from '../contract/types';
import { api, openLog, useStore } from '../store';
import { I } from '../ui/icons';
import { IvCell, Seed, Seg, Shiny, Sprite } from '../ui/common';
import { OUTCOME, Timeline } from '../ui/run';
import { copyText, downloadText, fmtClock, fmtInt } from '../lib/format';
import { spName } from '../data/game';

export function RecordsPage() {
  const nav = useStore((s) => s.nav);
  const task = useStore((s) => s.task);
  const [rounds, setRounds] = useState<RoundSummary[]>([]);
  const [sel, setSel] = useState<{ runId: string; round: number } | null>(null);
  const [cands, setCands] = useState<Candidate[]>([]);
  const [tl, setTl] = useState<TimelineItem[]>([]);
  const [hl, setHl] = useState<string | null>(null);
  const [filter, setFilter] = useState<'all' | 'issue'>('all');
  const [q, setQ] = useState('');

  useEffect(() => {
    api().request('records.rounds', {}).then((r) => {
      setRounds(r);
      const p = nav.params;
      if (p?.runId && p?.round) setSel({ runId: p.runId, round: p.round });
      else if (p?.runId) {
        const last = r.filter((x) => x.runId === p.runId).at(-1);
        if (last) setSel({ runId: last.runId, round: last.round });
      } else if (!sel && r.length) setSel({ runId: r.at(-1)!.runId, round: r.at(-1)!.round });
      setHl(p?.candidate ?? null);
    });
  }, [nav.seq, task?.round, task?.status]);

  useEffect(() => {
    if (!sel) return;
    api().request('records.candidates', { runId: sel.runId, round: sel.round, offset: 0, limit: 100 }).then((r) => setCands(r.rows));
    api().request('records.timeline', { runId: sel.runId, round: sel.round }).then(setTl);
  }, [sel, task?.status]);

  useEffect(() => {
    if (hl) setTimeout(() => document.querySelector(`[data-cid="${hl}"]`)?.scrollIntoView({ block: 'center', behavior: 'smooth' }), 200);
  }, [hl, cands]);

  const cur = rounds.find((r) => r.runId === sel?.runId && r.round === sel?.round);
  const shownRounds = useMemo(() => [...rounds].reverse().filter((r) => filter === 'all' || !['notShiny', 'running', 'named'].includes(r.outcome)), [rounds, filter]);
  const shownCands = cands.filter((c) => !q || String(c.adv).startsWith(q) || c.nature.includes(q) || c.pid.startsWith(q.toUpperCase()));
  const runs = [...new Set(rounds.map((r) => r.runId))];

  return (
    <div className="page wide" style={{ height: '100%', display: 'flex', flexDirection: 'column', paddingBottom: 12 }}>
      <div className="page-h">
        <h1>轮次记录</h1>
        <span className="sub">当前会话的每一轮：Seed、锁定目标、候选与处理结果。退出前请导出需要保留的记录。</span>
      </div>
      <div className="split" style={{ flex: 1, minHeight: 0 }}>
        <div className="card" style={{ display: 'flex', flexDirection: 'column', minHeight: 0 }}>
          <div className="card-h"><Seg value={filter} onChange={setFilter} options={[{ v: 'all', l: '全部' }, { v: 'issue', l: '需关注' }]} /><span className="sp" /><span className="dim num" style={{ fontSize: 12 }}>{rounds.length} 轮</span></div>
          <div className="list" style={{ overflow: 'auto', padding: 6 }} data-testid="round-list">
            {runs.slice().reverse().map((run) => (
              <div key={run}>
                <div className="picker-g">运行 <span className="mono">{run}</span></div>
                {shownRounds.filter((r) => r.runId === run).map((r) => {
                  const o = OUTCOME[r.outcome];
                  const on = sel?.runId === r.runId && sel.round === r.round;
                  return (
                    <div key={r.round} className={'list-i ' + (on ? 'on' : '')} onClick={() => { setSel({ runId: r.runId, round: r.round }); setHl(null); }}>
                      {r.frozen.species ? <Sprite id={r.frozen.species} size="sm" /> : <I.tid s={16} className="dim" />}
                      <span className="num">#{r.round}</span>
                      <span className="dim num" style={{ fontSize: 11.5 }}>{fmtClock(r.startedAt, false)}</span>
                      <span className="sp" />
                      <span className={'tag ' + o.tone}>{o.l}</span>
                    </div>
                  );
                })}
              </div>
            ))}
            {!rounds.length && <div className="empty">还没有轮次记录</div>}
          </div>
        </div>

        <div className="col" style={{ minHeight: 0, overflow: 'auto', gap: 12 }}>
          {cur ? (
            <>
              <div className="card">
                <div className="card-h">
                  <h3>第 {cur.round} 轮 · {cur.kind === 'tid' ? 'TID' : spName(cur.frozen.species)}</h3>
                  <span className={'tag ' + OUTCOME[cur.outcome].tone}>{OUTCOME[cur.outcome].l}</span>
                  {cur.researchCount > 0 && <span className="tag link">同轮重搜 ×{cur.researchCount}</span>}
                  <span className="sp" />
                  <button className="btn sm" onClick={() => openLog({ runId: cur.runId, round: cur.round })} data-testid="record-log"><I.log s={13} />查看本轮日志</button>
                </div>
                <div className="card-b">
                  <dl className="kv" style={{ margin: 0, gridTemplateColumns: 'auto 1fr auto 1fr' }}>
                    <dt>Seed0</dt><dd><Seed v={cur.seed0} label="Seed0" /></dd>
                    <dt>本轮 delay</dt><dd className="num">{cur.frozen.delay}{cur.actualDelay !== undefined && <span className="dim">（反查实际 {cur.actualDelay}）</span>}</dd>
                    <dt>Seed1</dt><dd><Seed v={cur.seed1} label="Seed1" /></dd>
                    <dt>锁定 Adv</dt><dd className="num">{fmtInt(cur.lockedAdv)}</dd>
                    <dt>开始</dt><dd className="num">{fmtClock(cur.startedAt)}</dd>
                    <dt>候选</dt><dd className="num">{cur.candidateCount === 0 ? <span className="warn-t">无候选</span> : cur.candidateCount}</dd>
                  </dl>
                  {cur.warnings.length > 0 && <div className="callout warn" style={{ marginTop: 10 }}><I.warn s={14} />{cur.warnings.join('；')}</div>}
                </div>
              </div>
              <div className="card">
                <div className="card-h"><h3>经过</h3></div>
                <Timeline items={tl} emptyText="此轮没有记录事件" />
              </div>
              {cur.kind !== 'tid' && (
                <div className="card" style={{ display: 'flex', flexDirection: 'column' }}>
                  <div className="card-h">
                    <h3>候选快照</h3>
                    <span className="dim num" style={{ fontSize: 12 }}>{cands.length} 条</span>
                    <span className="sp" />
                    <input className="inp sm" style={{ width: 150 }} placeholder="Adv / 性格 / PID" value={q} onChange={(e) => setQ(e.target.value)} />
                    <button className="btn sm" onClick={() => copyText(cands.map((c) => [c.adv, c.shiny, c.nature, ...c.ivs, c.pid].join('\t')).join('\n'))}><I.copy s={13} />复制</button>
                    <button className="btn sm" onClick={() => downloadText(`轮次_${cur.runId}_${cur.round}.csv`, ['Adv,异色,性格,个性,HP,攻,防,特攻,特防,速,PID,EC,标记'].concat(cands.map((c) => [c.adv, c.shiny, c.nature, c.characteristic, ...c.ivs, c.pid, c.ec, (c.tags ?? []).join('|')].join(','))).join('\r\n'))}><I.download s={13} />导出</button>
                  </div>
                  <div className="tbl-wrap" style={{ border: 0, borderRadius: 0, maxHeight: 420 }}>
                    <table className="tbl" data-testid="record-cands">
                      <thead><tr><th>状态</th><th className="r">Adv</th><th>异色</th><th>性格</th><th>个性</th>{['HP', '攻', '防', '特攻', '特防', '速'].map((n) => <th key={n} className="r">{n}</th>)}<th className="c">特性</th><th>PID</th></tr></thead>
                      <tbody>
                        {shownCands.map((c) => (
                          <tr key={c.id} data-cid={c.id} className={(hl === c.id ? 'sel flash ' : '') + (c.shiny !== 'none' ? 'hl-gold' : c.tags?.includes('locked') ? 'hl' : '')}>
                            <td>{c.tags?.includes('matched') ? <span className="tag gold">反查唯一匹配</span> : c.tags?.includes('locked') ? <span className="tag sig">锁定目标</span> : ''}</td>
                            <td className="r num">{fmtInt(c.adv)}</td>
                            <td><Shiny v={c.shiny} /></td>
                            <td>{c.nature}</td>
                            <td className="dim">{c.characteristic}</td>
                            {c.ivs.map((v, i) => <td key={i} className="r"><IvCell v={v} /></td>)}
                            <td className="c">{c.ability}</td>
                            <td className="mono">{c.pid}</td>
                          </tr>
                        ))}
                      </tbody>
                    </table>
                    {!cands.length && <div className="empty">本轮没有候选（搜索范围内无符合条件的个体）</div>}
                  </div>
                </div>
              )}
            </>
          ) : (
            <div className="empty">选择左侧的轮次</div>
          )}
        </div>
      </div>
    </div>
  );
}
