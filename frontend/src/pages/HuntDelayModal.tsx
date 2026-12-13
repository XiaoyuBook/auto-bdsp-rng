import { useEffect, useState } from 'react';
import type { Commands, DelayStrategy, HuntDelay } from '../contract/types';
import { errorText } from '../lib/frames';
import { MAX_HUNT_DELAY, STARTER_DELAY_LIMIT, STRATEGY } from '../lib/hunt';
import { spName } from '../data/game';
import { api } from '../store';
import { Modal, NumInput } from '../ui/common';
import './hunt-delay.css';

const PAGE_SIZE = 10;
type SamplePage = Commands['hunt.delaySamples']['res'];
type Sample = SamplePage['rows'][number];
const SAMPLE_STATUS: Record<Sample['status'], string> = {
  excluded: '已划除', empty: '无候选', fixed_strategy: '固定策略不统计',
  ambiguous: '多个候选，已忽略', outside_window: '超出统计窗口', used: '参与估算',
};

function sampleTime(observedAt: Sample['observedAt']) {
  const date = new Date(observedAt);
  return Number.isNaN(date.getTime()) ? '—' : date.toLocaleString();
}

export function HuntDelayModal({ delay, species, starter, frozenDelay, sampleRevision, previewDelay, onChange, onSamplesChanged, onClose, saveImmediately = false }: {
  delay: HuntDelay;
  species: number;
  starter: boolean;
  frozenDelay?: number;
  sampleRevision?: number;
  previewDelay?: HuntDelay;
  onChange: (delay: HuntDelay) => void | Promise<void>;
  onSamplesChanged: (delay?: HuntDelay) => void;
  onClose: () => void;
  saveImmediately?: boolean;
}) {
  const [draft, setDraft] = useState<HuntDelay>();
  const [baseText, setBaseText] = useState<string>();
  const [offset, setOffset] = useState(0);
  const [refresh, setRefresh] = useState(0);
  const [result, setResult] = useState<{ page: SamplePage; delay?: HuntDelay }>();
  const [loading, setLoading] = useState(true);
  const [queryError, setQueryError] = useState('');
  const [actionError, setActionError] = useState('');
  const [saving, setSaving] = useState(false);
  const [changingSamples, setChangingSamples] = useState(false);
  const [confirmClear, setConfirmClear] = useState(false);
  const previewInput = draft ?? previewDelay;
  const currentPreview = result?.delay === previewInput ? result?.page.delay : undefined;
  const displayed = previewInput ?? currentPreview ?? delay;
  const next = displayed.strategy === 'fixed' ? displayed.base : currentPreview?.nextEstimate;
  const recommended = result?.page.delay.recommendedBase ?? delay.recommendedBase;
  const invalidBase = baseText !== undefined && (!/^\d+$/.test(baseText) || Number(baseText) > MAX_HUNT_DELAY);
  const invalid = starter && next !== undefined && (next < 0 || next >= STARTER_DELAY_LIMIT);
  const waitingForPreview = displayed.strategy !== 'fixed' && next === undefined;
  const busy = saving || changingSamples;
  const total = result?.page.total ?? 0;

  useEffect(() => {
    let active = true;
    setLoading(true);
    setQueryError('');
    const timer = window.setTimeout(() => {
      api().request('hunt.delaySamples', { species, starter, offset, limit: PAGE_SIZE, delay: previewInput })
        .then((page) => {
          if (!active) return;
          if (offset && offset >= page.total) setOffset(Math.max(0, Math.floor((page.total - 1) / PAGE_SIZE) * PAGE_SIZE));
          else setResult({ page, delay: previewInput });
        })
        .catch((error: unknown) => { if (active) setQueryError(errorText(error)); })
        .finally(() => { if (active) setLoading(false); });
    }, 125);
    return () => { active = false; window.clearTimeout(timer); };
  }, [species, starter, previewInput, offset, refresh, sampleRevision]);

  const edit = (change: Partial<HuntDelay>) => {
    setActionError('');
    setDraft({ ...displayed, ...change });
  };
  const close = () => { if (!busy) onClose(); };
  const save = async () => {
    if (!draft) return close();
    if (invalidBase || invalid || next === undefined) return;
    setSaving(true);
    setActionError('');
    try {
      await onChange({ ...draft, nextEstimate: next });
      onClose();
    } catch (error) {
      setActionError(errorText(error));
    } finally {
      setSaving(false);
    }
  };
  const modifySamples = async (change: 'clear' | Sample) => {
    setActionError('');
    setChangingSamples(true);
    try {
      if (change === 'clear') {
        await api().request('hunt.clearDelaySamples', { species });
        setOffset(0);
      } else {
        // SPEC-08: 两个模式可能都有同一轮号，草稿物种和模式可能尚未保存，不能靠磁盘配置猜测。
        await api().request('hunt.setDelaySampleExcluded', { species, starter, round: change.round, excluded: !change.excluded });
      }
      setConfirmClear(false);
      setResult(undefined);
      setRefresh((value) => value + 1);
      // The run card reflects committed settings even while a different draft is open here.
      const saved = await api().request('hunt.delaySamples', { species, starter, offset: 0, limit: 1 });
      onSamplesChanged(saved.delay);
    } catch (error) {
      setActionError(errorText(error));
      onSamplesChanged();
    } finally {
      setChangingSamples(false);
    }
  };

  return (
    <Modal title={`Delay 策略 · ${spName(species)}`} onClose={close} width={680} footer={<>
      <span className="dim hunt-delay-foot">样本操作即时保存。策略从下一轮起生效。</span>
      <button className="btn ghost" onClick={close} disabled={busy}>取消</button>
      <button className="btn primary" onClick={save} disabled={busy || invalidBase || (!!draft && (invalid || waitingForPreview))}>
        {saving ? '保存中…' : saveImmediately ? '保存' : '确定'}
      </button>
    </>}>
      <div className="col hunt-delay" data-testid="hunt-delay-modal">
        <div className="field">
          <label>策略</label>
          <div className="row wrap" style={{ gap: 4 }} role="group" aria-label="Delay 策略">
            {(Object.keys(STRATEGY) as DelayStrategy[]).map((strategy) => (
              <button key={strategy} className={'btn sm ' + (displayed.strategy === strategy ? 'on' : '')}
                aria-pressed={displayed.strategy === strategy} disabled={busy} onClick={() => edit({ strategy })}>
                {STRATEGY[strategy]}
              </button>
            ))}
          </div>
        </div>
        <div className="hunt-delay-fields">
          <div className="field">
            <label htmlFor="hunt-base-delay">基准 delay</label>
            <input className="inp num" id="hunt-base-delay" inputMode="numeric" disabled={busy}
              value={baseText ?? displayed.base} aria-invalid={invalidBase}
              onChange={(event) => {
                const text = event.target.value.replace(/[０-９]/g, (digit) => String.fromCharCode(digit.charCodeAt(0) - 0xfee0));
                setBaseText(text);
                if (/^\d+$/.test(text) && Number(text) <= MAX_HUNT_DELAY) edit({ base: Number(text) });
              }} />
            <span className="hint">{invalidBase ? `请输入 0–${MAX_HUNT_DELAY} 的整数` : '固定策略或没有有效样本时使用'}</span>
            <div className="row wrap">
              <span className="dim">{recommended === undefined ? '暂无推荐值' : `推荐 ${recommended} 帧`}</span>
              {recommended !== undefined && <button className="btn ghost xs" disabled={busy || displayed.base === recommended}
                onClick={() => { setBaseText(undefined); edit({ base: recommended }); }}>使用推荐值</button>}
            </div>
          </div>
          {displayed.strategy !== 'fixed' && <>
            <div className="field">
              <label htmlFor="hunt-delay-window">统计窗口</label>
              <NumInput id="hunt-delay-window" disabled={busy} value={displayed.window} min={1} max={1000} suffix="轮"
                onChange={(window) => edit({ window: Math.trunc(window) })} />
              <span className="hint">最近 N 个有效轮次</span>
            </div>
            <div className="field">
              <label htmlFor="hunt-delay-multiple">多个候选</label>
              <select id="hunt-delay-multiple" className="sel" disabled={busy}
                value={displayed.multiCandidatePolicy ?? 'ignore'}
                onChange={(event) => edit({ multiCandidatePolicy: event.target.value === 'weighted' ? 'weighted' : 'ignore' })}>
                <option value="ignore">忽略该轮</option>
                <option value="weighted">候选均分该轮权重</option>
              </select>
            </div>
          </>}
          {displayed.strategy === 'ema' && <div className="field">
            <label htmlFor="hunt-delay-alpha">最新样本权重</label>
            <NumInput id="hunt-delay-alpha" disabled={busy} value={Math.round((displayed.ewmaAlpha ?? 0.5) * 100)}
              min={1} max={100} suffix="%" onChange={(percent) => edit({ ewmaAlpha: Math.trunc(percent) / 100 })} />
          </div>}
          {displayed.strategy === 'dense' && <div className="field">
            <label htmlFor="hunt-delay-dense">密集区间跨度</label>
            <NumInput id="hunt-delay-dense" disabled={busy} value={displayed.denseIntervalWidth ?? 2}
              min={0} max={100} suffix="帧" onChange={(width) => edit({ denseIntervalWidth: Math.trunc(width) })} />
          </div>}
        </div>
        <dl className="hunt-delay-estimate">
          {frozenDelay !== undefined && <div><dt>本轮冻结</dt><dd className="num">{frozenDelay}</dd></div>}
          <div aria-live="polite"><dt>下轮预计</dt><dd className="num sig" data-testid="hunt-delay-preview">{next ?? (queryError ? '—' : '估算中…')}</dd></div>
        </dl>
        {invalid && <div className="callout warn" role="alert">御三家全自动要求下轮预计 Delay &lt; {STARTER_DELAY_LIMIT}。当前为 {next}。</div>}
        {actionError && <div className="callout warn" role="alert">{actionError}</div>}
        <div className="field">
          <div className="row wrap">
            <b>当前物种的反查样本</b><span className="dim">共 {total} 轮</span><span className="sp" />
            {!confirmClear && <button className="btn ghost sm" disabled={busy || loading || !total} onClick={() => setConfirmClear(true)}>清空样本</button>}
          </div>
          {confirmClear && <div className="callout warn row wrap">
            <span>清空 {spName(species)} 的全部反查样本？此操作不可恢复。</span>
            <button className="btn ghost sm" disabled={busy} onClick={() => setConfirmClear(false)}>保留样本</button>
            <button className="btn danger sm" disabled={busy} onClick={() => void modifySamples('clear')}>确认清空</button>
          </div>}
          {queryError && <div className="callout warn" role="alert">{queryError}<button className="btn sm" onClick={() => setRefresh((value) => value + 1)}>重试</button></div>}
          {loading && <span className="hint" role="status">正在加载反查样本…</span>}
          {!loading && !queryError && !total && <span className="hint">当前物种暂无反查样本。</span>}
          {!!result?.page.rows.length && <div className="tbl-wrap"><table className="tbl" data-testid="hunt-delay-samples">
            <thead><tr><th scope="col">轮次</th><th scope="col">记录时间</th><th scope="col">Delay 候选</th><th scope="col">估算状态</th><th scope="col">操作</th></tr></thead>
            <tbody>{result.page.rows.map((sample) => <tr key={sample.round} className={sample.excluded ? 'hunt-delay-excluded' : undefined}>
              <td className="num">#{sample.round}</td><td>{sampleTime(sample.observedAt)}</td>
              <td className="num hunt-delay-candidates">{sample.candidates.join('、') || '—'}</td>
              <td>{SAMPLE_STATUS[sample.status]}</td>
              <td><button className="btn ghost xs" disabled={busy || loading} onClick={() => void modifySamples(sample)}
                aria-label={`${sample.excluded ? '恢复' : '划除'}第 ${sample.round} 轮样本`}>
                {sample.excluded ? '恢复' : '划除'}
              </button></td>
            </tr>)}</tbody>
          </table></div>}
          {total > PAGE_SIZE && <div className="row wrap hunt-delay-pagination" aria-label="Delay 样本分页">
            <button className="btn sm" disabled={busy || loading || offset === 0} onClick={() => setOffset(0)}>首页</button>
            <button className="btn sm" disabled={busy || loading || offset === 0} onClick={() => setOffset((value) => value - PAGE_SIZE)}>上一页</button>
            <span className="num">{offset + 1}–{Math.min(total, offset + PAGE_SIZE)} / {total}</span>
            <button className="btn sm" disabled={busy || loading || offset + PAGE_SIZE >= total} onClick={() => setOffset((value) => value + PAGE_SIZE)}>下一页</button>
            <button className="btn sm" disabled={busy || loading || offset + PAGE_SIZE >= total}
              onClick={() => setOffset(Math.floor((total - 1) / PAGE_SIZE) * PAGE_SIZE)}>末页</button>
          </div>}
        </div>
      </div>
    </Modal>
  );
}
