import { useEffect, useMemo, useState } from 'react';
import type { StaticQuery, StaticRow } from '../contract/types';
import { api, useStore, toast } from '../store';
import { I, Spinner } from '../ui/icons';
import { IvCell, NumInput, Seg, Shiny, Sprite } from '../ui/common';
import { spName } from '../data/game';
import { SearchSelect, natureOptions, speciesOptions } from '../ui/SearchSelect';
import { copyText, fmtInt, normSeed } from '../lib/format';

const SEED_RE = /^[0-9a-fA-F]{1,16}$/;
type SortKey = 'adv' | 'shiny' | 'nature' | 'ivsum' | `iv${number}` | 'height' | 'weight';

export function StaticPage() {
  const [q, setQ] = useState<StaticQuery>(() => {
    const saved = localStorage.getItem('static.q');
    return saved
      ? JSON.parse(saved)
      : { seed0: '', seed1: '', initialAdv: 0, extraAdv: 100000, offset: 0, species: 493, lead: 'none', filter: { shiny: 'any' } };
  });
  const [paste, setPaste] = useState('');
  const [job, setJob] = useState<string | null>(null);
  const [rows, setRows] = useState<StaticRow[]>([]);
  const [total, setTotal] = useState(0);
  const [page, setPage] = useState(0);
  const [sort, setSort] = useState<{ key: SortKey; dir: 1 | -1 }>({ key: 'adv', dir: 1 });
  const [sel, setSel] = useState<number | null>(null);
  const [find, setFind] = useState('');
  const [condOpen, setCondOpen] = useState(true);
  const [exporting, setExporting] = useState(false);
  const prog = useStore((s) => (job ? s.staticProgress[job] : undefined));
  const lastSeed = useStore((s) => s.captureResult);
  const per = 200;
  const spOpts = useMemo(() => speciesOptions(), []);
  const natAny = useMemo(() => natureOptions({ value: '', label: '不限' }), []);
  const natSync = useMemo(() => natureOptions(), []);

  const s0ok = SEED_RE.test(q.seed0);
  const s1ok = SEED_RE.test(q.seed1);
  const ready = s0ok && s1ok;

  // 粘贴整段：支持 "Seed0 Seed1"、Seed[0-3] 四段 32 位
  const applyPaste = (txt: string) => {
    const hex = txt.match(/[0-9a-fA-F]{8,16}/g) ?? [];
    if (hex.length >= 4 && hex.slice(0, 4).every((h) => h.length === 8)) setQ({ ...q, seed0: (hex[0] + hex[1]).toUpperCase(), seed1: (hex[2] + hex[3]).toUpperCase() });
    else if (hex.length >= 2) setQ({ ...q, seed0: normSeed(hex[0]!), seed1: normSeed(hex[1]!) });
    else return false;
    return true;
  };

  const run = async () => {
    if (!ready) return;
    localStorage.setItem('static.q', JSON.stringify(q));
    if (job && prog && !prog.done) await api().request('static.cancel', { jobId: job });
    const r = await api().request('static.generate', { query: { ...q, seed0: normSeed(q.seed0), seed1: normSeed(q.seed1) } });
    setJob(r.jobId);
    setRows([]);
    setTotal(0);
    setPage(0);
    setSel(null);
  };

  useEffect(() => {
    if (!job || !prog) return;
    if (prog.done && !prog.cancelled) setCondOpen(false);
    api().request('static.page', { jobId: job, offset: page * per, limit: per, sort: sort.key === 'adv' && sort.dir === 1 ? undefined : { key: sort.key as any, dir: sort.dir } }).then((r) => {
      setRows(r.rows);
      setTotal(r.total);
    });
  }, [job, prog?.done, prog?.matched, page, sort]);

  const doFind = async () => {
    if (!job || !find) return;
    const r = await api().request('static.page', { jobId: job, offset: 0, limit: 0, sort: sort.key === 'adv' && sort.dir === 1 ? undefined : { key: sort.key as any, dir: sort.dir }, findPrefix: find });
    if (r.foundIndex === undefined) return toast(`没有以 ${find} 开头的 Adv / PID / EC`, 'warn');
    setPage(Math.floor(r.foundIndex / per));
    setSel(r.foundIndex);
    setTimeout(() => document.querySelector(`[data-i="${r.foundIndex}"]`)?.scrollIntoView({ block: 'center' }), 150);
  };

  const doExport = async (format: 'csv' | 'txt') => {
    if (!job) return;
    setExporting(true);
    try {
      const r = await api().request('static.export', { jobId: job, format });
      toast(`已导出 ${fmtInt(r.rows)} 条完整候选：${r.path}`, 'good', 5000);
    } finally {
      setExporting(false);
    }
  };

  const th = (k: SortKey, l: string, cls = '') => (
    <th key={k} className={'sortable ' + cls} onClick={() => setSort((s) => ({ key: k, dir: s.key === k ? (-s.dir as 1 | -1) : k === 'adv' ? 1 : -1 }))}>
      {l}
      {sort.key === k && <span className="arr">{sort.dir === 1 ? '↑' : '↓'}</span>}
    </th>
  );

  const pct = prog ? Math.min(100, (prog.scanned / prog.range) * 100) : 0;
  const pages = Math.max(1, Math.ceil(total / per));
  const summary = useMemo(() => `${spName(q.species)} · Adv ${fmtInt(q.initialAdv)} – ${fmtInt(q.initialAdv + q.extraAdv)}${q.lead === 'synchronize' ? ` · 同步 ${q.syncNature}` : ''} · ${{ any: '不限异色', either: '仅异色', star: '仅星闪', square: '仅方闪' }[q.filter.shiny ?? 'any']}`, [q]);

  return (
    <div className="page wide" style={{ display: 'flex', flexDirection: 'column', height: '100%', paddingBottom: 12 }}>
      <div className="page-h">
        <h1>定点数据</h1>
        <span className="sub">离线输入 Seed，生成、筛选、查找并导出全部候选。无需连接设备。</span>
      </div>
      <section className="card" style={{ flex: 'none' }}>
        <div className="card-h" style={{ cursor: 'pointer' }} onClick={() => job && setCondOpen(!condOpen)}>
          <h3>查询条件</h3>
          {!condOpen && <span className="muted ellipsis" style={{ fontSize: 12.5 }} title={`Seed0 ${q.seed0} · Seed1 ${q.seed1} · Offset ${q.offset}`}>{summary}</span>}
          <span className="sp" />
          {job && <I.down s={14} style={{ transform: condOpen ? 'rotate(180deg)' : undefined }} />}
        </div>
        {condOpen && (
          <div className="card-b col" style={{ gap: 12 }}>
            <div className="fields">
              <div className="field" style={{ flex: '1 1 190px' }}>
                <label>Seed0 {q.seed0 && !s0ok && <span className="bad-t">需为十六进制</span>}</label>
                <input className={'inp mono ' + (q.seed0 && !s0ok ? 'bad' : '')} placeholder="例如 52894F4C57C832DD" value={q.seed0} onChange={(e) => setQ({ ...q, seed0: e.target.value.trim().toUpperCase() })} onPaste={(e) => { const t = e.clipboardData.getData('text'); if (t.match(/[0-9a-f]{8,}/gi)?.length! >= 2 && applyPaste(t)) e.preventDefault(); }} data-testid="seed0" />
              </div>
              <div className="field" style={{ flex: '1 1 190px' }}>
                <label>Seed1 {q.seed1 && !s1ok && <span className="bad-t">需为十六进制</span>}</label>
                <input className={'inp mono ' + (q.seed1 && !s1ok ? 'bad' : '')} placeholder="例如 FB09215F46310E06" value={q.seed1} onChange={(e) => setQ({ ...q, seed1: e.target.value.trim().toUpperCase() })} data-testid="seed1" />
              </div>
              <div className="field" style={{ flex: '0 1 auto' }}>
                <label>快速填入</label>
                <div className="row">
                <input className="inp" style={{ width: 150 }} placeholder="或粘贴 Seed[0-3]" value={paste} onChange={(e) => setPaste(e.target.value)} onKeyDown={(e) => e.key === 'Enter' && (applyPaste(paste) ? setPaste('') : toast('没有识别到 Seed', 'warn'))} />
                {lastSeed?.seed0 && <button className="btn sm" onClick={() => setQ({ ...q, seed0: lastSeed.seed0!, seed1: lastSeed.seed1! })} title="使用最近一次捕获的 Seed">用最近捕获</button>}
                </div>
              </div>
            </div>
            <div className="fields">
              <div className="field" style={{ flex: '1 1 180px' }}>
                <label>目标宝可梦</label>
                <SearchSelect value={q.species} options={spOpts} onChange={(v) => setQ({ ...q, species: v })} placeholder="名称片段或图鉴号" testId="static-species" ariaLabel="目标宝可梦" />
              </div>
              <div className="field" style={{ width: 120 }}><label>初始帧</label><NumInput value={q.initialAdv} min={0} onChange={(v) => setQ({ ...q, initialAdv: v })} /></div>
              <div className="field" style={{ width: 130 }}><label>追加帧数</label><NumInput value={q.extraAdv} min={0} max={50_000_000} step={10000} onChange={(v) => setQ({ ...q, extraAdv: v })} /></div>
              <div className="field" style={{ width: 90 }}><label>Offset</label><NumInput value={q.offset} min={0} onChange={(v) => setQ({ ...q, offset: v })} /></div>
              <div className="field" style={{ flex: '1 1 230px' }}>
                <label>队首{q.lead === 'synchronize' && <span className="dim">· 同步性格</span>}</label>
                <div className="row">
                  <select className="sel grow" value={q.lead} onChange={(e) => setQ({ ...q, lead: e.target.value as any, syncNature: e.target.value === 'synchronize' ? q.syncNature ?? '胆小' : undefined })}><option value="none">无</option><option value="synchronize">同步</option><option value="cuteCharm">迷人之躯</option></select>
                  {q.lead === 'synchronize' && <SearchSelect value={q.syncNature ?? '胆小'} options={natSync} onChange={(v) => setQ({ ...q, syncNature: v })} width={130} placeholder="性格片段" testId="static-sync" ariaLabel="同步性格" />}
                </div>
              </div>
            </div>
            <div className="fields">
              <div className="field"><label>异色</label><Seg value={q.filter.shiny ?? 'any'} onChange={(v) => setQ({ ...q, filter: { ...q.filter, shiny: v } })} options={[{ v: 'any', l: '不限' }, { v: 'either', l: '星或方' }, { v: 'star', l: '星闪' }, { v: 'square', l: '方闪' }]} /></div>
              <div className="field">
                <label>IV 下限</label>
                <div className="row" style={{ gap: 4 }}>
                  {['HP', '攻', '防', '特攻', '特防', '速'].map((n, i) => (
                    <label key={n} className="col" style={{ gap: 1, fontSize: 10.5, color: 'var(--tx-3)', width: 44 }}>{n}<NumInput value={q.filter.ivMin?.[i] ?? 0} min={0} max={31} className="sm" onChange={(v) => { const m = [...(q.filter.ivMin ?? [0, 0, 0, 0, 0, 0])]; m[i] = v; setQ({ ...q, filter: { ...q.filter, ivMin: m } }); }} /></label>
                  ))}
                </div>
              </div>
              <div className="field" style={{ width: 160 }}><label>筛选性格</label><SearchSelect value={q.filter.natures?.[0] ?? ''} options={natAny} onChange={(v) => setQ({ ...q, filter: { ...q.filter, natures: v ? [v] : undefined } })} placeholder="性格片段" testId="static-nature" ariaLabel="筛选性格" /></div>
              <span className="sp" />
              <button className="btn primary lg field-btn" disabled={!ready} onClick={run} data-testid="generate"><I.play s={14} />生成</button>
            </div>
          </div>
        )}
      </section>

      {job && (
        <section className="card" style={{ marginTop: 12, flex: 1, minHeight: 240, display: 'flex', flexDirection: 'column' }}>
          <div className="card-h">
            {prog && !prog.done ? (
              <>
                <Spinner />
                <span>正在生成 <b className="num">{pct.toFixed(0)}%</b> · 已命中 <b className="num">{fmtInt(prog.matched)}</b></span>
                <button className="btn ghost xs" onClick={() => api().request('static.cancel', { jobId: job })}>取消</button>
              </>
            ) : (
              <>
                <h3 data-testid="result-count">{prog?.cancelled ? '已取消，' : ''}共 <span className="num">{fmtInt(total)}</span> 个候选</h3>
                <span className="dim" style={{ fontSize: 12 }}>扫描 {fmtInt(prog?.range)} 帧</span>
              </>
            )}
            <span className="sp" />
            <div className="row" style={{ position: 'relative' }}>
              <I.search s={13} className="dim" style={{ position: 'absolute', left: 8 }} />
              <input className="inp sm" style={{ width: 160, paddingLeft: 26 }} placeholder="Adv / PID / EC 前缀" value={find} onChange={(e) => setFind(e.target.value)} onKeyDown={(e) => e.key === 'Enter' && doFind()} />
            </div>
            <button className="btn sm" disabled={!total} onClick={() => copyText(rows.map((r) => [r.adv, r.shiny, r.nature, ...r.ivs, r.pid].join('\t')).join('\n')).then(() => toast('已复制本页', 'good'))}><I.copy s={13} />复制本页</button>
            <button className="btn sm primary" disabled={!total || !prog?.done || exporting} onClick={() => doExport('csv')} data-testid="export-csv">{exporting ? <Spinner /> : <I.download s={13} />}导出全部 CSV</button>
            <button className="btn sm" disabled={!total || !prog?.done || exporting} onClick={() => doExport('txt')}>TXT</button>
          </div>
          <div className="tbl-wrap" style={{ flex: 1, border: 0, borderRadius: 0 }}>
            <table className="tbl" data-testid="static-table">
              <thead>
                <tr>
                  {th('adv', 'Adv', 'r')}
                  {th('shiny', '异色')}
                  {th('nature', '性格')}
                  <th>个性</th>
                  {['HP', '攻', '防', '特攻', '特防', '速'].map((n, i) => th(`iv${i}`, n, 'r'))}
                  {th('ivsum', '总和', 'r')}
                  <th className="c">特性</th>
                  <th className="c">性别</th>
                  <th>EC</th>
                  <th>PID</th>
                  {th('height', '身高', 'r')}
                  {th('weight', '体重', 'r')}
                </tr>
              </thead>
              <tbody>
                {rows.map((r, i) => {
                  const gi = page * per + i;
                  return (
                    <tr key={r.adv + ':' + i} data-i={gi} className={(sel === gi ? 'sel ' : '') + (r.shiny !== 'none' ? 'hl-gold' : '')} onClick={() => setSel(gi)}>
                      <td className="r num">{fmtInt(r.adv)}</td>
                      <td><Shiny v={r.shiny} /></td>
                      <td>{r.nature}</td>
                      <td className="dim">{r.characteristic}</td>
                      {r.ivs.map((v, k) => <td key={k} className="r"><IvCell v={v} /></td>)}
                      <td className="r num">{r.ivs.reduce((a, b) => a + b, 0)}</td>
                      <td className="c">{r.ability}</td>
                      <td className="c">{r.gender === 'male' ? '♂' : r.gender === 'female' ? '♀' : '—'}</td>
                      <td className="mono dim">{r.ec}</td>
                      <td className="mono">{r.pid}</td>
                      <td className="r num">{r.height}</td>
                      <td className="r num">{r.weight}</td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
            {!rows.length && prog?.done && <div className="empty"><Sprite id={q.species} />搜索范围内没有符合条件的候选。可以放宽筛选或加大追加帧数。</div>}
          </div>
          {total > per && (
            <div className="pager" style={{ padding: '6px 14px', borderTop: '1px solid var(--line)' }}>
              <button className="btn xs" disabled={page === 0} onClick={() => setPage(0)}>首页</button>
              <button className="btn xs" disabled={page === 0} onClick={() => setPage(page - 1)}>上一页</button>
              <span className="num">第 {page + 1} / {pages} 页 · 每页 {per} 条</span>
              <button className="btn xs" disabled={page + 1 >= pages} onClick={() => setPage(page + 1)}>下一页</button>
              <span className="sp" />
              <span className="dim">排序与查找覆盖全部 {fmtInt(total)} 条；导出包含全部结果</span>
            </div>
          )}
        </section>
      )}
      {!job && (
        <div className="empty" style={{ flex: 1 }}>
          <I.table s={30} />
          <div>输入 Seed0 和 Seed1 后点「生成」。也可以直接粘贴手动测种得到的 Seed[0-3]。</div>
        </div>
      )}
    </div>
  );
}
