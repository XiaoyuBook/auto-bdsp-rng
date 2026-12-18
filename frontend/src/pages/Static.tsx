import { useEffect, useMemo, useRef, useState, type KeyboardEvent } from 'react';
import type { StaticPage as StaticPageResponse, StaticQuery, StaticSort, StaticSortKey } from '../contract/types';
import { api, getState, useStore, toast } from '../store';
import { isTauri } from '../desktop/backend';
import { errorText } from '../lib/frames';
import { I, Spinner } from '../ui/icons';
import { IvCell, NumInput, Seg, Shiny, Sprite } from '../ui/common';
import { spName } from '../data/game';
import { SearchSelect, natureOptions, speciesOptions } from '../ui/SearchSelect';
import { openSaves, useSaves } from '../ui/Saves';
import { activeSave, profileOf, versionConflict } from '../lib/saves';
import { fmtInt, normSeed } from '../lib/format';
import './static-table.css';

const SEED_RE = /^[0-9a-fA-F]{1,16}$/;
const PAGE_SIZE = 200;
const SHINY_LABELS = { any: '不限异色', none: '仅非闪', either: '仅异色', star: '仅星闪', square: '仅方闪' };
const IV_COLUMNS = [['iv0', 'HP'], ['iv1', '攻'], ['iv2', '防'], ['iv3', '特攻'], ['iv4', '特防'], ['iv5', '速']] as const;
const IV_RANGE_FIELDS = [
  ['HP', 'HP'],
  ['攻', '攻击'],
  ['防', '防御'],
  ['特攻', '特攻'],
  ['特防', '特防'],
  ['速', '速度'],
] as const;
const DEFAULT_SORT: StaticSort = { key: 'adv', dir: 1 };
const ADV_MAX = isTauri ? 10_000_000 : Number.MAX_SAFE_INTEGER;
const EXTRA_MAX = isTauri ? 1_000_000_000 : 50_000_000;
const OFFSET_MAX = isTauri ? 1_000_000 : Number.MAX_SAFE_INTEGER;
const DEFAULT_QUERY: StaticQuery = {
  seed0: '', seed1: '', initialAdv: 0, extraAdv: 100000, offset: 0, species: 493, lead: 'none', filter: { shiny: 'any' },
};

function loadQuery(): StaticQuery {
  try {
    const saved = JSON.parse(localStorage.getItem('static.q') ?? 'null') as Partial<StaticQuery> | null;
    // 定点数据页已精简掉精确 PID、存档覆写与额外条件组入口，加载旧缓存时主动清理，避免产生隐藏条件。
    return { ...DEFAULT_QUERY, ...saved, pid: undefined, profile: undefined, groups: undefined, filter: { ...DEFAULT_QUERY.filter, ...saved?.filter } };
  } catch {
    return DEFAULT_QUERY;
  }
}

const inRange = (value: number, max: number) => Number.isInteger(value) && value >= 0 && value <= max;

export function StaticPage() {
  const [q, setQ] = useState(loadQuery);
  const [paste, setPaste] = useState('');
  const [requestedJob, setRequestedJob] = useState<string | null>(null);
  const latestJob = useStore((s) => {
    if (!isTauri) return undefined;
    const ids = Object.keys(s.staticProgress);
    return ids[ids.length - 1];
  });
  const queryJob = requestedJob ?? latestJob;
  const queryProgress = useStore((s) => queryJob ? s.staticProgress[queryJob] : undefined);
  const completedJob = useStore((s) => Object.values(s.staticProgress).reverse().find((item) => item.done && !item.cancelled && !item.error)?.jobId);
  const job = completedJob ?? queryJob;
  const activity = useStore((s) => s.activity);
  const [transferId, setTransferId] = useState<string>();
  const saving = activity.blockers.some((item) => item.id === transferId && item.stage === 'saving');
  const prog = useStore((s) => (job ? s.staticProgress[job] : undefined));
  const lastSeed = useStore((s) => s.captureResult);
  const [result, setResult] = useState<{ key: string; data: StaticPageResponse } | null>(null);
  const [page, setPage] = useState(0);
  const [sort, setSort] = useState<StaticSort>(DEFAULT_SORT);
  const [sel, setSel] = useState<number | null>(null);
  const [find, setFind] = useState('');
  const [condOpen, setCondOpen] = useState(true);
  const [starting, setStarting] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [exporting, setExporting] = useState(false);
  const [copying, setCopying] = useState(false);
  const [actionError, setActionError] = useState('');
  const [pageError, setPageError] = useState<{ key: string; message: string } | null>(null);
  const mounted = useRef(false);
  const startingRef = useRef(false);
  const viewRevision = useRef(0);
  const findRevision = useRef(0);
  const cancellation = useRef<{ jobId: string; promise: Promise<void> } | null>(null);
  const tableBody = useRef<HTMLTableSectionElement>(null);
  const ivBarRef = useRef<HTMLDivElement>(null);
  const scrollTarget = useRef<number | null>(null);
  const collapsedJob = useRef<string | null>(null);
  const tableKey = `${job}:${page}:${sort.key}:${sort.dir}`;
  const rows = !prog?.error && result?.key === tableKey ? result.data.rows : [];
  const total = result?.data.jobId === job ? result?.data.total ?? 0 : 0;
  const requestSort = sort.key === 'adv' && sort.dir === 1 ? undefined : sort;
  const hasProgress = !!prog;
  const progressMatched = prog?.matched;
  const progressDone = prog?.done;
  const progressError = prog?.error;

  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);

  const spOpts = useMemo(() => speciesOptions(), []);
  const natAny = useMemo(() => natureOptions({ value: '', label: '不限' }), []);
  const natSync = useMemo(() => natureOptions(), []);

  const s0ok = SEED_RE.test(q.seed0);
  const s1ok = SEED_RE.test(q.seed1);
  const validRange = inRange(q.initialAdv, ADV_MAX) && inRange(q.extraAdv, EXTRA_MAX) && inRange(q.offset, OFFSET_MAX);
  // 玩家存档决定版本与展示 PID 用的 TID/SID；另一版本的独占目标不能生成。
  const current = activeSave(useSaves());
  const versionNote = current ? versionConflict(q.species, current.version) : null;
  const ready = s0ok && s1ok && validRange && !!current && !versionNote;

  // 粘贴整段：支持 "Seed0 Seed1"、Seed[0-3] 四段 32 位
  const applyPaste = (txt: string) => {
    const hex = txt.match(/[0-9a-fA-F]{8,16}/g) ?? [];
    if (hex.length >= 4 && hex.slice(0, 4).every((h) => h.length === 8)) setQ({ ...q, seed0: (hex[0] + hex[1]).toUpperCase(), seed1: (hex[2] + hex[3]).toUpperCase() });
    else if (hex.length >= 2) setQ({ ...q, seed0: normSeed(hex[0]!), seed1: normSeed(hex[1]!) });
    else return false;
    return true;
  };

  function requestCancel(jobId: string) {
    if (cancellation.current?.jobId === jobId) return cancellation.current.promise;
    setCancelling(true);
    const promise = api().request('static.cancel', { jobId }).finally(() => {
      if (cancellation.current?.jobId === jobId) {
        cancellation.current = null;
        if (mounted.current) setCancelling(false);
      }
    });
    cancellation.current = { jobId, promise };
    return promise;
  }

  const cancel = async () => {
    if (!queryJob) return;
    setActionError('');
    const revision = viewRevision.current;
    try {
      await requestCancel(queryJob);
    } catch (error) {
      if (mounted.current && revision === viewRevision.current) setActionError(`取消失败：${errorText(error)}`);
    }
  };

  const run = async () => {
    if (!ready || startingRef.current) return;
    startingRef.current = true;
    viewRevision.current += 1;
    findRevision.current += 1;
    scrollTarget.current = null;
    setStarting(true);
    setActionError('');
    try {
      const query = { ...q, seed0: normSeed(q.seed0), seed1: normSeed(q.seed1), profile: current ? profileOf(current) : undefined };
      if (queryJob && !getState().staticProgress[queryJob]?.done) await requestCancel(queryJob);
      if (!mounted.current) return;
      const response = await api().request('static.generate', { query });
      try { localStorage.setItem('static.q', JSON.stringify(q)); } catch { /* 查询不依赖本机存储。 */ }
      if (!mounted.current) return;
      setRequestedJob(response.jobId);
    } catch (error) {
      if (mounted.current) setActionError(`生成失败：${errorText(error)}`);
    } finally {
      startingRef.current = false;
      if (mounted.current) setStarting(false);
    }
  };

  useEffect(() => {
    viewRevision.current += 1;
    findRevision.current += 1;
    scrollTarget.current = null;
    setPage(0);
    setSel(null);
    setPageError(null);
  }, [job]);

  useEffect(() => {
    if (!job || !prog?.done || prog.cancelled || prog.error || collapsedJob.current === job) return;
    collapsedJob.current = job;
    setCondOpen(false);
  }, [job, prog?.done, prog?.cancelled, prog?.error]);

  useEffect(() => {
    if (!job || !hasProgress || progressError || starting || (isTauri && !progressDone)) return;
    let current = true;
    const revision = viewRevision.current;
    api().request('static.page', { jobId: job, offset: page * PAGE_SIZE, limit: PAGE_SIZE, sort: requestSort }).then((data) => {
      if (!current || revision !== viewRevision.current || data.jobId !== job) return;
      setResult({ key: tableKey, data });
      setPageError(null);
    }).catch((error: unknown) => {
      if (current && revision === viewRevision.current) setPageError({ key: tableKey, message: `读取结果失败：${errorText(error)}` });
    });
    return () => { current = false; };
  }, [job, page, hasProgress, isTauri ? undefined : progressMatched, progressDone, progressError, requestSort, starting, tableKey]);

  useEffect(() => {
    if (scrollTarget.current === null || result?.key !== tableKey) return;
    const row = tableBody.current?.querySelector(`[data-i="${scrollTarget.current}"]`);
    if (!row) return;
    row.scrollIntoView({ block: 'center' });
    scrollTarget.current = null;
  }, [result, tableKey, sel]);

  const doFind = async () => {
    const prefix = find.trim();
    if (!job || !prefix || !prog?.done || prog.error || starting) return;
    const revision = ++findRevision.current;
    setActionError('');
    try {
      const response = await api().request('static.page', { jobId: job, offset: 0, limit: 0, sort: requestSort, findPrefix: prefix });
      if (!mounted.current || revision !== findRevision.current || response.jobId !== job) return;
      if (response.foundIndex === undefined) {
        toast(`没有以 ${prefix} 开头的 Adv / PID / EC`, 'warn');
        return;
      }
      const nextPage = Math.floor(response.foundIndex / PAGE_SIZE);
      if (nextPage !== page) viewRevision.current += 1;
      scrollTarget.current = response.foundIndex;
      setPage(nextPage);
      setSel(response.foundIndex);
    } catch (error) {
      if (mounted.current && revision === findRevision.current) setActionError(`查找失败：${errorText(error)}`);
    }
  };

  const doCopy = async (adv?: number) => {
    if (!job || copying || exporting) return;
    setCopying(true);
    setActionError('');
    try {
      const response = await api().request('static.copy', { jobId: job, adv });
      if (mounted.current && !response.cancelled) toast(`已复制 ${fmtInt(response.rows)} 条候选`, 'good');
    } catch (error) {
      if (mounted.current) setActionError(`复制失败：${errorText(error)}`);
    } finally {
      if (mounted.current) setCopying(false);
    }
  };

  const doExport = async (format: 'csv' | 'txt') => {
    if (!job || exporting || activity.mode !== 'normal') return;
    const operationId = crypto.randomUUID();
    setTransferId(operationId);
    setExporting(true);
    setActionError('');
    try {
      const response = await api().request('static.export', { jobId: job, format, operationId });
      if (mounted.current && 'path' in response) toast(`已导出 ${fmtInt(response.rows)} 条完整候选：${response.path}`, 'good', 5000);
    } catch (error) {
      if (mounted.current) setActionError(`导出失败：${errorText(error)}`);
    } finally {
      if (mounted.current) { setExporting(false); setTransferId(undefined); }
    }
  };

  const changePage = (next: number) => {
    viewRevision.current += 1;
    findRevision.current += 1;
    scrollTarget.current = null;
    setSel(null);
    setPage(next);
  };

  const canSort = !!prog?.done && !prog.error && !prog.cancelled;
  const th = (key: StaticSortKey, label: string, cls = '') => (
    <th key={key} className={(canSort ? 'sortable ' : '') + cls} aria-sort={sort.key === key ? sort.dir === 1 ? 'ascending' : 'descending' : 'none'}>
      <button className="btn ghost xs" style={{ padding: 0, minWidth: 0, font: 'inherit' }} disabled={!canSort} onClick={() => {
        changePage(0);
        setSort((current) => ({ key, dir: current.key === key ? (current.dir === 1 ? -1 : 1) : key === 'adv' ? 1 : -1 }));
      }}>
        {label}{sort.key === key && <span className="arr">{sort.dir === 1 ? '↑' : '↓'}</span>}
      </button>
    </th>
  );

  const pct = queryProgress && queryProgress.range > 0 ? Math.min(100, (queryProgress.scanned / queryProgress.range) * 100) : 0;
  const profile = result?.data.jobId === job ? result?.data.appliedProfile ?? prog?.appliedProfile : prog?.appliedProfile;
  const pages = Math.max(1, Math.ceil(total / PAGE_SIZE));
  const error = actionError || queryProgress?.errorDetails?.guidance || queryProgress?.error || progressError || (pageError?.key === tableKey ? pageError.message : '');
  const summary = useMemo(() => `${spName(q.species)} · Adv ${fmtInt(q.initialAdv)} – ${fmtInt(q.initialAdv + q.extraAdv)}${q.lead === 'synchronize' ? ` · 同步 ${q.syncNature}` : isTauri && q.lead === 'cuteCharm' ? ` · 迷人之躯 ${q.leadGender === 'male' ? '♂' : '♀'}` : ''} · ${SHINY_LABELS[q.filter.shiny ?? 'any']}`, [q]);
  const selectedRow = sel === null ? undefined : rows[sel - page * PAGE_SIZE];
  const ivMin = q.filter.ivMin ?? [0, 0, 0, 0, 0, 0];
  const ivMax = q.filter.ivMax ?? [31, 31, 31, 31, 31, 31];
  const hasIvFilter = ivMin.some((v) => v > 0) || ivMax.some((v) => v < 31);
  // 保持每项下限不超过上限，避免提交到后端时触发 ivMin > ivMax 校验失败；全部为默认 0–31 时回落为 undefined。
  const updateIvBound = (index: number, which: 'min' | 'max', value: number) => {
    const nextMin = [...ivMin];
    const nextMax = [...ivMax];
    if (which === 'min') {
      nextMin[index] = value;
      if (value > nextMax[index]) nextMax[index] = value;
    } else {
      nextMax[index] = value;
      if (value < nextMin[index]) nextMin[index] = value;
    }
    setQ({
      ...q,
      filter: {
        ...q.filter,
        ivMin: nextMin.some((v) => v > 0) ? nextMin : undefined,
        ivMax: nextMax.some((v) => v < 31) ? nextMax : undefined,
      },
    });
  };
  // 在 12 个 IV 格之间按回车顺移或按 ← / → 跳转；渲染后再全选一次，避免上下限联动改值后光标落到末尾。
  const moveIvSlot = (slot: number, delta: -1 | 1) => {
    const inputs = ivBarRef.current?.querySelectorAll<HTMLInputElement>('input');
    const target = inputs?.[slot + delta];
    if (!target) return false;
    target.focus();
    target.select();
    requestAnimationFrame(() => {
      if (document.activeElement === target) target.select();
    });
    return true;
  };
  const handleIvKeyDown = (slot: number) => (event: KeyboardEvent<HTMLInputElement>) => {
    const input = event.currentTarget;
    if (event.key === 'Enter') {
      event.preventDefault();
      if (!moveIvSlot(slot, 1)) input.blur();
      return;
    }
    if (event.key === 'ArrowLeft' || event.key === 'ArrowRight') {
      const start = input.selectionStart ?? 0;
      const end = input.selectionEnd ?? 0;
      const len = input.value.length;
      const allSelected = start === 0 && end === len;
      const atEdge = event.key === 'ArrowLeft' ? start === 0 && end === 0 : start === len && end === len;
      if (allSelected || atEdge) {
        event.preventDefault();
        moveIvSlot(slot, event.key === 'ArrowLeft' ? -1 : 1);
      }
    }
  };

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
          <div className="card-b col static-query" style={{ gap: 12 }}>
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
              <div className="field" style={{ flex: '1.3 1 160px' }}>
                <label>目标宝可梦</label>
                <SearchSelect value={q.species} options={spOpts} onChange={(v) => setQ({ ...q, species: v })} placeholder="名称片段或图鉴号" testId="static-species" ariaLabel="目标宝可梦" />
                {versionNote && <span className="hint warn-t" role="alert" data-testid="version-conflict">{versionNote}<button className="btn link xs" onClick={openSaves}>切换存档</button></span>}
              </div>
              <div className="field" style={{ width: 104 }}><label>初始帧</label><NumInput value={q.initialAdv} min={0} max={ADV_MAX} aria-label="初始帧" onChange={(v) => setQ({ ...q, initialAdv: v })} /></div>
              <div className="field" style={{ width: 116 }}><label>追加帧数</label><NumInput value={q.extraAdv} min={0} max={EXTRA_MAX} step={10000} aria-label="追加帧数" onChange={(v) => setQ({ ...q, extraAdv: v })} /></div>
              <div className="field" style={{ width: 82 }}><label>Offset</label><NumInput value={q.offset} min={0} max={OFFSET_MAX} aria-label="Offset" onChange={(v) => setQ({ ...q, offset: v })} /></div>
              <div className="field" style={{ flex: q.lead === 'none' ? '1 1 140px' : '1.4 1 240px' }}>
                <label>队首{q.lead === 'synchronize' && <span className="dim">· 同步性格</span>}</label>
                <div className="row">
                  <select className="sel grow" aria-label="队首" value={q.lead} onChange={(e) => setQ({ ...q, lead: e.target.value as StaticQuery['lead'], syncNature: e.target.value === 'synchronize' ? q.syncNature ?? '胆小' : undefined })}><option value="none">无</option><option value="synchronize">同步</option><option value="cuteCharm">迷人之躯</option></select>
                  {q.lead === 'synchronize' && <SearchSelect value={q.syncNature ?? '胆小'} options={natSync} onChange={(v) => setQ({ ...q, syncNature: v })} width={130} placeholder="性格片段" testId="static-sync" ariaLabel="同步性格" />}
                  {isTauri && q.lead === 'cuteCharm' && (
                    <Seg value={q.leadGender ?? 'female'} onChange={(leadGender) => setQ({ ...q, leadGender })}
                      options={[{ v: 'female', l: '雌性 ♀' }, { v: 'male', l: '雄性 ♂' }]} />
                  )}
                </div>
              </div>
            </div>
            {/* 筛选条件分区：高频筛选（异色 / 筛选性格 + 整行个体值上下限） */}
            <div className="static-section col">
              <div className="fields static-filter-row">
                <div className="field static-shiny-field">
                  <label>异色</label>
                  <Seg value={q.filter.shiny ?? 'any'} onChange={(v) => setQ({ ...q, filter: { ...q.filter, shiny: v } })} options={[{ v: 'any', l: '不限' }, { v: 'none', l: '非闪' }, { v: 'either', l: '闪光' }, { v: 'star', l: '星闪' }, { v: 'square', l: '方闪' }]} />
                </div>
                <div className="field static-nature-field">
                  <label>筛选性格</label>
                  <SearchSelect value={q.filter.natures?.[0] ?? ''} options={natAny} onChange={(v) => setQ({ ...q, filter: { ...q.filter, natures: v ? [v] : undefined } })} placeholder="性格片段" testId="static-nature" ariaLabel="筛选性格" />
                </div>
              </div>
              <div className="field static-iv-field">
                <label>
                  <span>个体值 IV</span>
                  <span className="dim">下限 – 上限</span>
                  {hasIvFilter && (
                    <button
                      type="button"
                      className="static-iv-reset"
                      onClick={() => setQ({ ...q, filter: { ...q.filter, ivMin: undefined, ivMax: undefined } })}
                    >
                      重置
                    </button>
                  )}
                </label>
                <div ref={ivBarRef} className="iv-range-bar" role="group" aria-label="个体值 IV 范围">
                  {IV_RANGE_FIELDS.map(([short, full], i) => {
                    const lo = ivMin[i];
                    const hi = ivMax[i];
                    const isMax = lo === 31 && hi === 31;
                    const isZero = lo === 0 && hi === 0;
                    const isSet = lo > 0 || hi < 31;
                    return (
                      <div
                        key={short}
                        className={'iv-range-cell' + (isMax ? ' max' : isZero ? ' zero' : isSet ? ' set' : '')}
                        title={`${full} IV 范围（0–31，回车顺移，←/→ 切换，↑/↓ 微调）`}
                      >
                        <span className="iv-range-k">{short}</span>
                        <span className="iv-range-pair">
                          <NumInput
                            value={lo}
                            min={0}
                            max={31}
                            className={'iv-bound lo' + (lo > 0 ? ' active' : '')}
                            aria-label={`${full} IV 下限`}
                            onFocus={(e) => e.currentTarget.select()}
                            onKeyDown={handleIvKeyDown(i * 2)}
                            onChange={(v) => updateIvBound(i, 'min', v)}
                          />
                          <span className="iv-range-sep" aria-hidden="true">–</span>
                          <NumInput
                            value={hi}
                            min={0}
                            max={31}
                            className={'iv-bound hi' + (hi < 31 ? ' active' : '')}
                            aria-label={`${full} IV 上限`}
                            onFocus={(e) => e.currentTarget.select()}
                            onKeyDown={handleIvKeyDown(i * 2 + 1)}
                            onChange={(v) => updateIvBound(i, 'max', v)}
                          />
                        </span>
                      </div>
                    );
                  })}
                </div>
              </div>
            </div>
            <div className="static-actions">
              <span className="hint">每次最多保留 5,000,000 条匹配结果。超出上限时可缩小帧范围或收紧筛选。</span>
              <button className="btn primary static-generate-btn" disabled={!ready || starting || exporting || copying || activity.mode !== 'normal'} onClick={run} data-testid="generate">{starting ? <Spinner /> : <I.play s={14} />}生成</button>
            </div>
          </div>
        )}
      </section>

      {!validRange && <div className="callout warn" role="alert">初始帧、追加帧数和 Offset 必须为范围内的整数。</div>}
      {error && <div className="callout warn" role="alert" style={{ marginTop: 12 }}>{error}</div>}
      {queryJob && !queryProgress?.done && queryJob !== job && <div className="callout" role="status">
        <Spinner /> 正在生成新结果 {pct.toFixed(0)}%，当前表仍可用。
        <button className="btn xs" disabled={cancelling} onClick={cancel}>取消生成</button>
      </div>}
      {job && (
        <section className="card" style={{ marginTop: 12, flex: 1, minHeight: 240, display: 'flex', flexDirection: 'column' }}>
          <div className="card-h static-result-tools">
            {!prog?.done ? (
              <>
                <Spinner />
                <span>正在生成 <b className="num">{pct.toFixed(0)}%</b> · 已命中 <b className="num">{fmtInt(prog?.matched ?? 0)}</b></span>
                <button className="btn ghost xs" disabled={starting || cancelling} onClick={cancel}>{cancelling ? '取消中…' : '取消'}</button>
              </>
            ) : prog.error ? (
              <h3>生成失败</h3>
            ) : (
              <>
                <h3 data-testid="result-count">{prog.cancelled ? '已取消，' : ''}共 <span className="num">{fmtInt(isTauri && !prog.cancelled ? prog.matched : total)}</span> 个候选</h3>
                <span className="dim" style={{ fontSize: 12 }}>已扫描 {fmtInt(prog.scanned)} 帧</span>
              </>
            )}
            {profile && <span className="dim">{profile.version} · TID {profile.tid} · SID {profile.sid}{profile.pid ? ` · PID ${profile.pid}` : ''}</span>}
            <span className="sp" />
            <div className="row" style={{ position: 'relative' }}>
              <I.search s={13} className="dim" style={{ position: 'absolute', left: 8 }} />
              <input className="inp sm" style={{ width: 160, paddingLeft: 26 }} placeholder="Adv / PID / EC 前缀" value={find} disabled={!canSort} onChange={(e) => { findRevision.current += 1; setFind(e.target.value); }} onKeyDown={(e) => e.key === 'Enter' && doFind()} />
            </div>
            <button className="btn sm" disabled={!selectedRow || !canSort || copying || exporting} onClick={() => selectedRow && void doCopy(selectedRow.adv)}><I.copy s={13} />复制选中</button>
            <button className="btn sm" disabled={!total || !canSort || copying || exporting} onClick={() => void doCopy()}>{copying && <Spinner s={12} />}复制全部</button>
            <button className="btn sm primary" disabled={!canSort || prog?.cancelled || exporting || copying || activity.mode !== 'normal'} onClick={() => doExport('csv')} data-testid="export-csv">{exporting ? <Spinner /> : <I.download s={13} />}导出全部 CSV</button>
            <button className="btn sm" disabled={!canSort || prog?.cancelled || exporting || copying || activity.mode !== 'normal'} onClick={() => doExport('txt')}>TXT</button>
            {exporting && (saving ? <span role="status">保存中</span> : transferId && <button className="btn sm" onClick={() => {
              void api().request('transfer.cancel', { operationId: transferId }).catch((err: unknown) => setActionError(errorText(err)));
            }}>取消导出准备</button>)}
          </div>
          <div className="tbl-wrap" style={{ flex: 1, border: 0, borderRadius: 0 }}>
            <table className="tbl" data-testid="static-table">
              <thead>
                <tr>
                  {th('adv', 'Adv', 'r')}
                  {th('shiny', '异色')}
                  {th('nature', '性格')}
                  <th>个性</th>
                  {IV_COLUMNS.map(([key, label]) => th(key, label, 'r'))}
                  {th('ivsum', '总和', 'r')}
                  <th className="c" title="捕获等级，努力值为 0。顺序为 HP、攻、防、特攻、特防、速">实际能力值</th>
                  <th className="c">特性</th>
                  <th className="c">性别</th>
                  <th>EC</th>
                  <th>PID</th>
                  {th('height', '身高', 'r')}
                  {th('weight', '体重', 'r')}
                </tr>
              </thead>
              <tbody ref={tableBody}>
                {rows.map((r, i) => {
                  const gi = page * PAGE_SIZE + i;
                  return (
                    <tr key={r.adv + ':' + i} title={r.matchedGroups?.length ? `命中条件组 ${r.matchedGroups.map((index) => index + 1).join('、')}` : undefined} data-i={gi} tabIndex={0} aria-selected={sel === gi} className={(sel === gi ? 'sel ' : '') + (r.shiny !== 'none' ? 'hl-gold' : '')} onClick={() => setSel(gi)} onKeyDown={(event) => { if (event.key === 'Enter' || event.key === ' ') { event.preventDefault(); setSel(gi); } }}>
                      <td className="r num">{fmtInt(r.adv)}</td>
                      <td><Shiny v={r.shiny} /></td>
                      <td>{r.nature}</td>
                      <td className="dim">{r.characteristic}</td>
                      {r.ivs.map((v, k) => <td key={k} className="r"><IvCell v={v} /></td>)}
                      <td className="r num">{r.ivs.reduce((a, b) => a + b, 0)}</td>
                      <td className="c num nowrap">{r.stats?.join(' / ') ?? '—'}</td>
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
            {result?.key === tableKey && !rows.length && prog?.done && !prog.cancelled && !prog.error && <div className="empty"><Sprite id={q.species} />搜索范围内没有符合条件的候选。可以放宽筛选或加大追加帧数。</div>}
          </div>
          {total > PAGE_SIZE && !progressError && (
            <div className="pager" style={{ padding: '6px 14px', borderTop: '1px solid var(--line)' }}>
              <button className="btn xs" disabled={page === 0} onClick={() => changePage(0)}>首页</button>
              <button className="btn xs" disabled={page === 0} onClick={() => changePage(page - 1)}>上一页</button>
              <span className="num">第 {page + 1} / {pages} 页 · 每页 {PAGE_SIZE} 条</span>
              <button className="btn xs" disabled={page + 1 >= pages} onClick={() => changePage(page + 1)}>下一页</button>
              <button className="btn xs" disabled={page + 1 >= pages} onClick={() => changePage(pages - 1)}>末页</button>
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
