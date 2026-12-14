import { useEffect, useRef, useState, useSyncExternalStore, type ReactNode } from 'react';
import type { Commands, TidRow, TidTableQuery } from '../contract/types';
import { api, toast, useStore } from '../store';
import { errorText } from '../lib/frames';
import { fmtDateTime, fmtDuration, fmtInt, normSeed, tid6 } from '../lib/format';
import { NumInput, Seg } from '../ui/common';
import { I, Spinner } from '../ui/icons';

export interface TidTableSeed {
  seed0: string;
  seed1: string;
  adv?: number;
  measuredAt?: number;
}

type TableSource = { tableId: string } | { runId: string; round: number };
const PAGE_SIZE = 200;
const MAX_RANGE = 1_000_000_000;
const MAX_SORT_ROWS = 2_000_000;
const SEED = /^(?:0x)?[\da-f]{1,16}$/i;
const COLUMNS = [
  ['adv', 'Adv'], ['tid', 'TID'], ['sid', 'SID'], ['tsv', 'TSV'], ['display', 'Display TID'],
  ['elapsedMs', '累计用时'], ['arrivalAt', '预计到达时间'],
] as const;
type Sort = { key: (typeof COLUMNS)[number][0]; dir: 1 | -1 };
const DEFAULT_SORT: Sort = { key: 'adv', dir: 1 };
let seedDraft: TidTableSeed = { seed0: '', seed1: '' };
let rangeDraft = 204;

// SPEC-28：切回自动 TID 会卸载本页，网关却只保留最近一次成功发布的手动表。
// 让重新进入的页面也能接到回执，用提交对象区分同一输入的连续两次请求。
type TableState = {
  completed?: { query: TidTableQuery; result: Commands['tid.table.generate']['res'] };
  pending?: TidTableQuery;
  cancelling?: boolean;
  error?: { query: TidTableQuery; message: string };
};
let tableState: TableState = {};
const listeners = new Set<() => void>();
function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => listeners.delete(listener);
}
function updateTable(change: Partial<TableState>) {
  tableState = { ...tableState, ...change };
  for (const listener of listeners) listener();
}

// SPEC-28：匹配和「仅目标」均按提交时的号码集合计算，顺序无关。测种位置和时间还会改变到达时间列。
function sameQuery(a: TidTableQuery, b: TidTableQuery) {
  if (a.seed0 !== b.seed0 || a.seed1 !== b.seed1 || a.range !== b.range || a.adv !== b.adv || a.measuredAt !== b.measuredAt) return false;
  if (a.targets === b.targets) return true;
  const left = new Set(a.targets), right = new Set(b.targets);
  return left.size === right.size && [...left].every((id) => right.has(id));
}

const validSeed = (value: TidTableSeed) => [value.seed0, value.seed1].every((word) => SEED.test(word))
  && [value.seed0, value.seed1].some((word) => !/^0+$/.test(normSeed(word)));

export function TidIdTable({ tabs, targets, handoff, consumeHandoff }: {
  tabs: ReactNode;
  targets?: number[];
  handoff?: TidTableSeed;
  consumeHandoff: () => void;
}) {
  const [seed, setSeed] = useState(seedDraft);
  const [range, setRange] = useState(rangeDraft);
  const { completed, pending, cancelling = false, error } = useSyncExternalStore(subscribe, () => tableState);
  const handledHandoff = useRef<TidTableSeed>();
  const valid = validSeed(seed) && Number.isInteger(range) && range >= 0 && range <= MAX_RANGE;
  const queryFor = (value: TidTableSeed): TidTableQuery => ({
    ...value, seed0: normSeed(value.seed0), seed1: normSeed(value.seed1), range, targets,
  });
  const query = valid && targets !== undefined ? queryFor(seed) : undefined;
  const generated = query && completed && sameQuery(query, completed.query) ? completed.result : undefined;
  const generating = !!(query && pending && sameQuery(query, pending));

  const editSeed = (value: TidTableSeed) => {
    seedDraft = value;
    setSeed(value);
  };
  const generate = async (request: TidTableQuery) => {
    if (tableState.cancelling) return;
    const previous = tableState.completed;
    updateTable({ pending: request, error: undefined });
    try {
      const result = await api().request('tid.table.generate', request);
      // SPEC-28：成功发布已替换旧表，即使回执晚于取消确认也不能沿用旧 ID。后续请求已发布的表不受影响。
      if (tableState.pending !== request) {
        if (previous && tableState.completed === previous) updateTable({ completed: undefined });
        return;
      }
      updateTable({ completed: tableState.cancelling ? undefined : { query: request, result }, pending: undefined, error: undefined });
    } catch (err) {
      if (tableState.pending !== request) return;
      updateTable({ pending: undefined, error: tableState.cancelling ? undefined : { query: request, message: errorText(err) } });
    }
  };
  const cancel = async (request: TidTableQuery) => {
    // SPEC-28：取消命令没有表 ID，等网关确认再允许下一次生成，防止切页后误取消新作业。
    if (tableState.pending !== request || tableState.cancelling) return;
    updateTable({ cancelling: true, error: undefined });
    try {
      await api().request('tid.table.cancelGeneration', {});
      updateTable({ pending: undefined, cancelling: false });
    } catch (err) {
      // 取消发送失败时原作业仍可能在跑，保留等待和再次取消的入口。
      updateTable({ cancelling: false, error: { query: request, message: errorText(err) } });
    }
  };

  useEffect(() => {
    // SPEC-28：配置加载中不等同于空池，测种交接须等实际号码就绪再消费。
    if (!handoff || targets === undefined || cancelling || handledHandoff.current === handoff) return;
    handledHandoff.current = handoff;
    editSeed(handoff);
    consumeHandoff?.();
    if (validSeed(handoff)) void generate(queryFor(handoff));
  }, [handoff, targets, cancelling]);

  return (
    <div className="page wide" data-testid="tid-id-table">
      <div className="page-h"><h1>独立 ID 表</h1><span className="sp" />{tabs}</div>
      <section className="card" style={{ marginBottom: 12 }}>
        <div className="card-b col" style={{ gap: 10 }}>
          <div className="fields">
            {(['seed0', 'seed1'] as const).map((key, index) => (
              <label className="field" style={{ flex: '1 1 172px' }} key={key}>
                <span>Seed{index}</span>
                <input className="inp mono" placeholder="16 位十六进制" data-testid={`tid-table-${key}`} value={seed[key]}
                  onChange={(event) => editSeed({ seed0: seed.seed0, seed1: seed.seed1, [key]: event.target.value.trim().toUpperCase() })} />
              </label>
            ))}
            <label className="field" style={{ width: 145 }}><span>搜索范围（从 Adv 0）</span>
              <NumInput aria-label="ID 表搜索范围" value={range} min={0} max={MAX_RANGE} onChange={(value) => { rangeDraft = value; setRange(value); }} />
            </label>
            <button className="btn primary field-btn" data-testid="tid-table-generate" disabled={!query || generating || cancelling} onClick={() => query && void generate(query)}>
              {generating ? <Spinner /> : <I.play s={14} />}生成 ID 表
            </button>
            {pending && <button className="btn field-btn" disabled={cancelling} onClick={() => void cancel(pending)}>取消生成</button>}
          </div>
          <div className="dim">
            {seed.measuredAt !== undefined ? `测种时间 ${fmtDateTime(seed.measuredAt)} · Adv ${fmtInt(seed.adv ?? 0)}` : '手填 Seed 仅计算相对用时。'}
            {!!targets?.length && ` · 使用自动 TID 的 ${fmtInt(targets.length)} 个目标号码`}
            {query && completed && !generated && !generating && ' · 输入或目标号码已变更，请重新生成 ID 表。'}
          </div>
          {query && error && sameQuery(query, error.query) && <div className="callout warn" role="alert">{error.message}</div>}
        </div>
      </section>
      {generated && <TidRows key={generated.tableId} source={{ tableId: generated.tableId }} matches={generated.matches}
        matchCount={generated.matchCount} target={generated.targetAdv ?? generated.matches[0]} />}
    </div>
  );
}

export function TidRows({ source, matches, matchCount, target, currentAdv, defaultOnly = false }: {
  source: TableSource;
  matches: number[];
  matchCount?: number;
  target?: number;
  currentAdv?: number;
  defaultOnly?: boolean;
}) {
  const [only, setOnly] = useState(defaultOnly);
  const [page, setPage] = useState(0);
  const [selectedSort, setSort] = useState<Sort>(DEFAULT_SORT);
  const [fullTotal, setFullTotal] = useState<number>();
  const viewTotal = only ? matchCount ?? matches.length : fullTotal;
  const overSortLimit = (viewTotal ?? 0) > MAX_SORT_ROWS;
  const sort = overSortLimit && selectedSort.key !== 'adv' ? DEFAULT_SORT : selectedSort;
  const [result, setResult] = useState<{ key: string; total: number; rows: TidRow[] }>();
  const [selected, setSelected] = useState<number>();
  const [prefix, setPrefix] = useState('');
  const [error, setError] = useState('');
  const [transfer, setTransfer] = useState<string>();
  const activity = useStore((s) => s.activity);
  const saving = activity.blockers.some((item) => item.id === transfer && item.stage === 'saving');
  const [locating, setLocating] = useState(false);
  const view = useRef(0);
  const table = useRef<HTMLTableSectionElement>(null);
  const scrollTo = useRef<number>();
  const tableId = 'tableId' in source ? source.tableId : undefined;
  const runId = 'runId' in source ? source.runId : undefined;
  const round = 'round' in source ? source.round : undefined;
  const key = `${tableId}:${runId}:${round}:${only}:${page}:${sort.key}:${sort.dir}`;
  useEffect(() => {
    let active = true;
    setFullTotal(undefined);
    api().request('tid.rows', { tableId, runId, round, offset: 0, limit: 0, onlyTargets: false }).then(({ total }) => {
      if (active) setFullTotal(total);
    }).catch(() => {});
    return () => { active = false; };
  }, [tableId, runId, round]);
  const total = result?.total ?? 0;
  const pages = Math.max(1, Math.ceil(total / PAGE_SIZE));
  const rows = result?.key === key ? result.rows : [];
  const selectedRow = rows.find((row) => row.adv === selected);
  const hasData = total > 0 || (only && !!result);

  useEffect(() => {
    let current = true;
    setError('');
    api().request('tid.rows', { tableId, runId, round, offset: page * PAGE_SIZE, limit: PAGE_SIZE, onlyTargets: only, sort })
      .then((response) => { if (current) setResult({ ...response, key }); })
      .catch((err: unknown) => { if (current) setError(errorText(err)); });
    return () => { current = false; };
  }, [tableId, runId, round, only, page, sort, key]);

  useEffect(() => {
    if (result?.key !== key || scrollTo.current === undefined) return;
    const row = table.current?.querySelector(`[data-adv="${scrollTo.current}"]`);
    if (row) {
      row.scrollIntoView({ block: 'center' });
      scrollTo.current = undefined;
    }
  }, [result, key, selected]);

  const changeView = () => {
    view.current += 1;
    setLocating(false);
    setSelected(undefined);
    scrollTo.current = undefined;
  };
  const locate = async (query: { findPrefix: string } | { targetAdv: number }) => {
    const revision = ++view.current;
    const targeting = 'targetAdv' in query;
    const targetsOnly = !targeting && only;
    const locateSort = !targetsOnly && (fullTotal ?? 0) > MAX_SORT_ROWS ? DEFAULT_SORT : sort;
    setLocating(true);
    setError('');
    try {
      const response = await api().request('tid.rows', { ...source, ...query, offset: 0, limit: 0, sort: locateSort, onlyTargets: targetsOnly });
      if (revision !== view.current) return;
      if (response.foundIndex === undefined) {
        toast('未找到匹配的 ID 表行', 'warn');
        return;
      }
      const offset = response.foundIndex;
      const found = await api().request('tid.rows', { ...source, offset, limit: 1, sort: locateSort, onlyTargets: targetsOnly });
      if (revision !== view.current || !found.rows[0]) return;
      scrollTo.current = found.rows[0].adv;
      setSelected(found.rows[0].adv);
      setOnly(targetsOnly);
      setSort(locateSort);
      setPage(Math.floor(offset / PAGE_SIZE));
    } catch (err) {
      if (revision === view.current) setError(errorText(err));
    } finally {
      if (revision === view.current) setLocating(false);
    }
  };
  const send = async (command: 'tid.table.copy' | 'tid.table.export', adv?: number) => {
    const operationId = crypto.randomUUID();
    setTransfer(operationId);
    setError('');
    try {
      const response = await api().request(command, { ...source, adv, operationId });
      if (response.cancelled) return;
      const action = command === 'tid.table.copy' ? '复制' : '导出';
      toast(`已${action} ${fmtInt(response.rows)} 条 ID 数据`, 'good');
    } catch (err) {
      setError(errorText(err));
    } finally {
      setTransfer(undefined);
    }
  };
  const cancel = () => void api().request('tid.table.cancelTransfer', { operationId: transfer }).catch((err: unknown) => setError(errorText(err)));
  const find = () => { if (prefix.trim()) void locate({ findPrefix: prefix.trim() }); };
  const go = (value: number) => { changeView(); setPage(value); };
  const matched = new Set(matches);

  return (
    <section className="card" data-testid="tid-rows">
      <div className="card-h row wrap">
        <h3>ID 数据</h3>
        <Seg value={only ? 'targets' : 'all'} onChange={(value) => { changeView(); setOnly(value === 'targets'); setPage(0);
          if (value === 'all' && (fullTotal ?? 0) > MAX_SORT_ROWS) setSort(DEFAULT_SORT); }}
          options={[{ v: 'all', l: '全部' }, { v: 'targets', l: `仅目标 ${fmtInt(matchCount ?? matches.length)}` }]} />
        <input className="inp sm" style={{ width: 160 }} aria-label="查找 ID 表前缀" placeholder="Adv / Display TID 等前缀" maxLength={32} value={prefix}
          onChange={(event) => { view.current += 1; setLocating(false); setPrefix(event.target.value); }} onKeyDown={(event) => { if (event.key === 'Enter' && !event.nativeEvent.isComposing) find(); }} />
        <button className="btn sm" disabled={!prefix.trim() || locating} onClick={find}><I.search s={13} />查找</button>
        <button className="btn sm" disabled={target === undefined || locating} onClick={() => target !== undefined && void locate({ targetAdv: target })}><I.target s={13} />定位目标</button>
      </div>
      <div className="row wrap" style={{ padding: '7px 14px' }}>
        <button className="btn sm" disabled={!selectedRow || Boolean(transfer) || activity.mode !== 'normal'} onClick={() => selectedRow && void send('tid.table.copy', selectedRow.adv)}><I.copy s={13} />复制选中</button>
        <button className="btn sm" disabled={!hasData || Boolean(transfer) || activity.mode !== 'normal'} onClick={() => void send('tid.table.copy')}>复制全部</button>
        <button className="btn sm" disabled={!hasData || Boolean(transfer) || activity.mode !== 'normal'} onClick={() => void send('tid.table.export')}><I.download s={13} />导出全部 CSV</button>
        {transfer && (saving ? <span role="status">保存中</span> : <button className="btn sm" onClick={cancel}><Spinner s={12} />取消准备</button>)}
        <span className="dim">{result?.key === key && `${fmtInt(total)} 条`}</span>
      </div>
      <div className="dim card-b">{overSortLimit ? '当前结果超过 2,000,000 条。可仅看目标、缩小范围、按 Adv 排序或导出 CSV。' : '非 Adv 排序最多支持 2,000,000 条。'}</div>
      {error && <div className="callout warn" role="alert">{error}</div>}
      <div className="tbl-wrap" style={{ maxHeight: 390, border: 0, borderRadius: 0 }}>
        <table className="tbl" data-testid="tid-table">
          <thead><tr>{COLUMNS.map(([id, label]) => (
            <th key={id} aria-sort={sort.key === id ? sort.dir === 1 ? 'ascending' : 'descending' : 'none'}>
              <button className="btn ghost xs" disabled={id !== 'adv' && (overSortLimit || viewTotal === undefined)} onClick={() => {
                changeView(); setPage(0); setSort({ key: id, dir: sort.key === id && sort.dir === 1 ? -1 : 1 });
              }}>{label}{sort.key === id ? sort.dir === 1 ? ' ↑' : ' ↓' : ''}</button>
            </th>
          ))}</tr></thead>
          <tbody ref={table}>
            {rows.map((row) => (
              <tr key={row.adv} tabIndex={0} aria-selected={selected === row.adv} data-adv={row.adv}
                className={[selected === row.adv && 'sel', row.adv === target ? 'hl-gold' : matched.has(row.adv) && 'hl', currentAdv !== undefined && row.adv < currentAdv && 'past'].filter(Boolean).join(' ')}
                onClick={() => setSelected(row.adv)} onKeyDown={(event) => { if (event.key === 'Enter' || event.key === ' ') { event.preventDefault(); setSelected(row.adv); } }}>
                <td className="num">{fmtInt(row.adv)}</td><td className="num">{row.tid}</td><td className="num">{row.sid}</td><td className="num">{row.tsv}</td>
                <td className="mono" title={row.adv === target ? '定位目标' : undefined}>{tid6(row.display)}</td>
                <td className="num">{row.elapsedMs == null ? '—' : fmtDuration(row.elapsedMs)}</td>
                <td className="num">{row.arrivalAt === undefined ? '—' : fmtDateTime(row.arrivalAt)}</td>
              </tr>
            ))}
            {result?.key === key && !rows.length && <tr><td colSpan={7} className="dim">没有符合条件的号码</td></tr>}
          </tbody>
        </table>
      </div>
      {pages > 1 && <div className="pager" style={{ padding: '6px 14px' }}>
        <button className="btn xs" disabled={page === 0} onClick={() => go(0)}>首页</button>
        <button className="btn xs" disabled={page === 0} onClick={() => go(page - 1)}>上一页</button>
        <span className="num">第 {fmtInt(page + 1)} / {fmtInt(pages)} 页</span>
        <button className="btn xs" disabled={page + 1 >= pages} onClick={() => go(page + 1)}>下一页</button>
        <button className="btn xs" disabled={page + 1 >= pages} onClick={() => go(pages - 1)}>末页</button>
      </div>}
    </section>
  );
}
