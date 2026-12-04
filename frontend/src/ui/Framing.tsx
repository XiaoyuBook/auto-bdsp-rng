import { useEffect, useMemo, useRef, useState } from 'react';
import type { PreviewFrame, Rect } from '../contract/types';
import { api, applyEyeCanvas, cancelEyeCanvas, getState, patchFraming, setUi, useStore } from '../store';
import { VideoStage, type StageHandle } from './VideoStage';
import { I, Spinner } from './icons';
import { NumInput } from './common';
import { coverage } from '../lib/geometry';
import type { Pt } from '../lib/geometry';
import { scoreView } from './MatchScore';
import { errorText, frameError, frameIdentity } from '../lib/frames';

const TITLE = { roi: '框选眼睛范围', template: '截取眼睛模板' } as const;

/**
 * 眼睛选取画布：由 Seed 配置编辑发起，复用主区的大画布。
 * 只显示本次相关的选框；结果先写入配置草稿，配置里点「保存配置」才提交。
 */
export function FramingWorkspace() {
  const f = useStore((s) => s.framing);
  const live = useStore((s) => s.frame);
  const video = useStore((s) => s.devices.video);
  const overlay = useStore((s) => s.overlay);
  const seedEdit = useStore((s) => s.seedEdit);
  const stage = useRef<StageHandle>(null);
  // 截取模板要用玩家框选的那一帧：进入画布时定格，玩家可主动换成最新一帧
  const [still, setStill] = useState<PreviewFrame | null>(live);
  const [cursor, setCursor] = useState<Pt | null>(null);
  const [zoom, setZoom] = useState(1);
  const [busy, setBusy] = useState(false);
  const [tplPending, setTplPending] = useState(false);
  const [captureError, setCaptureError] = useState('');
  const [previewError, setPreviewError] = useState('');
  const operation = useRef(0);
  useEffect(() => () => { operation.current++; }, []);
  useEffect(() => {
    (window as any).__framingStage = stage;
  });

  const openKey = f ? `${f.configId}|${f.from}` : '';
  useEffect(() => {
    if (!f) return;
    setStill(getState().frame);
    setTplPending(false);
    // 默认显示完整画面与已有选区
    const t = window.setTimeout(() => stage.current?.fit(), 40);
    return () => clearTimeout(t);
  }, [openKey]);
  useEffect(() => {
    if (!still && live) setStill(live);
  }, [live, still]);

  // 编辑期匹配反馈：按画布中的草稿计算
  useEffect(() => {
    if (!f) return;
    let active = true;
    const timeout = window.setTimeout(() => {
      const draftId = f.template?.draftId ?? f.prevTemplate?.draftId;
      api().request('config.previewRoi', { configId: f.previewId, roi: f.roi, threshold: f.threshold, templateDraftId: draftId })
        .then(() => { if (active) setPreviewError(''); })
        .catch((error: unknown) => { if (active) setPreviewError(errorText(error)); });
    }, 80);
    return () => { active = false; clearTimeout(timeout); };
  }, [f?.roi, f?.threshold, f?.template, f?.previewId]);

  useEffect(() => {
    if (!still || f?.mode !== 'template') return;
    let active = true;
    api().request('devices.pinFrame', frameIdentity(still)).catch((error: unknown) => {
      if (active) setCaptureError(frameError(error, '请换成最新一帧并重新框选。'));
    });
    return () => { active = false; };
  }, [still, f?.mode]);

  useEffect(() => {
    const k = (e: KeyboardEvent) => {
      if (e.key !== 'Escape' || !getState().framing || getState().ui.modal) return;
      if ((e.target as HTMLElement)?.closest?.('.ss-list')) return;
      e.preventDefault();
      cancel();
    };
    document.addEventListener('keydown', k);
    return () => document.removeEventListener('keydown', k);
  });

  const th = f?.threshold ?? 0.8;
  const sv = scoreView(overlay.matchScore, th, overlay.matchReason);
  const at = overlay.matchAt;
  const verdict = useMemo(() => {
    if (!f) return null;
    if (!live) return { tone: 'warn', text: '等待视频画面。可以先按 Esc 回到配置。' } as const;
    if (overlay.matchScore === undefined) return { tone: 'warn', text: overlay.matchReason ?? '还没有匹配分数。确认 ROI 能完整包住眼睛，且模板已就绪。' } as const;
    const score = overlay.matchScore;
    if (at && coverage(at, f.roi) < 0.999) return { tone: 'warn', text: '最佳匹配贴着 ROI 边缘，眨眼时可能被截断。建议四周各留出半只眼睛的余量。' } as const;
    if (score >= th) {
      const margin = score - th;
      return margin < 0.04
        ? ({ tone: 'warn', text: `能匹配，但分数只比阈值高 ${margin.toFixed(3)}，光线变化时可能丢帧。` } as const)
        : ({ tone: 'ok', text: `匹配稳定，比阈值高 ${margin.toFixed(3)}。细框是程序认定的眼睛位置。` } as const);
    }
    return { tone: 'bad', text: `低于阈值 ${th.toFixed(2)}。确认细框是否落在眼睛上；位置正确时可重新截取模板或调低阈值。` } as const;
  }, [f, live, overlay.matchScore, overlay.matchReason, th, at]);

  if (!f) return null;
  const mode = f.mode;
  const visibleFrame = mode === 'template' ? still : live;
  const sw = visibleFrame?.sourceWidth ?? live?.sourceWidth ?? 1920;
  const sh = visibleFrame?.sourceHeight ?? live?.sourceHeight ?? 1080;
  const sourceLost = !!still && (!live || still.sourceId !== live.sourceId || still.sourceWidth !== live.sourceWidth || still.sourceHeight !== live.sourceHeight);
  const stale = !!live && (!still || still.frameId !== live.frameId || sourceLost);
  const useLatest = () => {
    const frame = getState().frame;
    if (!frame) return;
    setCaptureError('');
    setStill(frame);
    if (sourceLost) {
      patchFraming({ tplRect: null });
      setTplPending(false);
      stage.current?.fit();
    }
  };
  const baseTplUrl = f.prevTemplate?.url ?? seedEdit?.cfg.templateUrl;
  const baseTplSize = f.prevTemplate?.rect ?? seedEdit?.cfg.templateSize;

  function cancel() {
    cancelEyeCanvas();
  }
  const capture = async (): Promise<boolean> => {
    const rect = f?.tplRect;
    if (!f || !rect || !still || busy) return false;
    const active = getState().frame;
    if (!active || active.sourceId !== still.sourceId) {
      setCaptureError('原始帧已过期。请换成最新一帧并重新框选。');
      return false;
    }
    const op = ++operation.current;
    setBusy(true);
    setCaptureError('');
    try {
      const d = await api().request('config.captureTemplate', { configId: f.previewId, rect, ...frameIdentity(still) });
      const current = getState().framing;
      if (op !== operation.current || !current || current.tplRect !== rect) return false;
      patchFraming({ template: d, touched: { ...current.touched, template: true } });
      setTplPending(false);
      return true;
    } catch (e) {
      if (op === operation.current) setCaptureError(frameError(e, '请换成最新一帧并重新框选。'));
      return false;
    } finally {
      if (op === operation.current) setBusy(false);
    }
  };
  const apply = async () => {
    if (tplPending) {
      const ok = await capture();
      if (!ok) return;
    }
    applyEyeCanvas();
  };
  const setRoi = (r: Rect) => patchFraming({ roi: r, touched: { ...f.touched, roi: true } });
  const setTplRect = (r: Rect) => {
    patchFraming({ tplRect: r });
    setTplPending(true);
    setCaptureError('');
  };
  const setTh = (t: number) => patchFraming({ threshold: Math.round(t * 100) / 100, touched: { ...f.touched, threshold: true } });
  const setMode = (m: 'roi' | 'template') => {
    if (busy || (m === 'template' && f.locked)) return;
    patchFraming({ mode: m });
  };

  const rects =
    mode === 'roi'
      ? [
          { id: 'roi', rect: f.roi, color: '#4fd8c4', label: `眼睛范围 ${f.roi.w}×${f.roi.h}`, editable: true },
          ...(at ? [{ id: 'match', rect: at, color: sv.tone === 'good' ? '#63d68e' : '#ff6b6b', label: overlay.matchScore !== undefined ? `匹配 ${overlay.matchScore.toFixed(3)}` : undefined, thin: true }] : []),
        ]
      : [
          { id: 'roi', rect: f.roi, color: 'rgba(79,216,196,0.7)', label: '眼睛范围', dashed: true },
          { id: 'tpl', rect: f.tplRect ?? { x: 0, y: 0, w: 0, h: 0 }, color: '#f4c452', label: f.tplRect ? `模板 ${f.tplRect.w}×${f.tplRect.h}` : undefined, editable: true },
        ];

  const changed = f.touched.roi || !!f.template || f.touched.threshold;


  return (
    <div className="framing" data-testid="framing" data-mode={mode}>
      <div className="framing-h">
        <h2 className="ellipsis" data-testid="framing-title">{TITLE[mode]} · <span className="mono">{f.configId}</span></h2>
        <div className="seg" role="tablist" aria-label="选取内容">
          <button role="tab" aria-selected={mode === 'roi'} className={mode === 'roi' ? 'on' : ''} onClick={() => setMode('roi')} data-testid="mode-roi">眼睛范围</button>
          <button
            role="tab"
            aria-selected={mode === 'template'}
            className={mode === 'template' ? 'on' : ''}
            disabled={f.locked}
            title={f.locked ? '御三家专用配置使用内置眼睛模板，不能替换' : '在画面上框出单只眼睛作为匹配模板'}
            onClick={() => setMode('template')}
            data-testid="mode-template"
          >
            {f.locked && <I.lock s={11} />}眼睛模板
          </button>
        </div>
        <span className="sp" />
        {changed && <span className="tag link nowrap">有改动 · 应用后写入草稿</span>}
        <button className="btn ghost" onClick={cancel} data-testid="framing-cancel" title="恢复进入画布前的草稿（Esc）">取消</button>
        <button className="btn primary" onClick={apply} disabled={busy || (tplPending && sourceLost)} data-testid="framing-apply">{busy ? <Spinner /> : <I.check s={14} />}应用并返回</button>
      </div>

      <div className="framing-stage">
        <VideoStage
          ref={stage}
          frame={visibleFrame}
          streamUrl={mode === 'roi' && video.status === 'connected' ? video.previewUrl : undefined}
          sourceWidth={sw}
          sourceHeight={sh}
          interactive={!busy && (mode !== 'template' || !sourceLost)}
          rects={rects}
          drawable
          onCursor={setCursor}
          onViewChange={(v) => setZoom(v.scale)}
          ariaLabel={TITLE[mode]}
          onRectChange={(id, r) => (id === 'roi' ? setRoi(r) : setTplRect(r))}
        />
        <div className="zoombar">
          <button className="btn ghost icon sm" title="缩小" onClick={() => stage.current?.zoomBy(1 / 1.5)}><I.zoomout s={15} /></button>
          <span className="num dim" style={{ width: 44, textAlign: 'center', fontSize: 12 }}>{Math.round(zoom * 100)}%</span>
          <button className="btn ghost icon sm" title="放大" onClick={() => stage.current?.zoomBy(1.5)}><I.zoomin s={15} /></button>
          <button className="btn ghost sm" title="完整画面（双击画面）" onClick={() => stage.current?.fit()}><I.fit s={14} />全图</button>
          <button className="btn ghost sm" title="放大到当前选框" onClick={() => stage.current?.zoomTo(mode === 'template' && f.tplRect ? f.tplRect : f.roi, mode === 'template' ? 2.5 : 1.3)} data-testid="zoom-sel"><I.target s={14} />选框</button>
        </div>
        <div className="coord" data-testid="coord">
          {cursor ? `${Math.floor(cursor.x)}, ${Math.floor(cursor.y)}` : '—'} · 源 {sw}×{sh}
          {mode === 'template' && still && <> · 定格帧 #{still.frameId}</>}
        </div>
      </div>

      <aside className="framing-side">
        {!live && <button className="btn sm fix" onClick={() => setUi({ popover: 'video' })}>连接视频源</button>}
        {previewError && <div className="callout warn" role="alert">{previewError}</div>}
        {mode === 'roi' && tplPending && (captureError || sourceLost) && <div className="callout warn" role="alert">{captureError || '原始帧已过期，请到眼睛模板选项换帧。'}</div>}
        {mode === 'roi' ? (
          <>
            <section className="col" style={{ gap: 6 }}>
              <div className="sec-t">匹配反馈 <span className="dim">· 按本次草稿计算</span></div>
              <div className="row" style={{ alignItems: 'baseline' }}>
                <span style={{ fontSize: 26, fontWeight: 500 }} className={'num ' + sv.cls} data-testid="score">{sv.text}</span>
                <span className="dim">/ 阈值 {th.toFixed(2)}</span>
              </div>
              {verdict && (
                <div className={'verdict ' + verdict.tone} data-testid="verdict">
                  {verdict.tone === 'ok' ? <I.check s={15} /> : <I.warn s={15} />}
                  <span>{verdict.text}</span>
                </div>
              )}
            </section>
            <section className="col" style={{ gap: 6 }}>
              <div className="row">
                <div className="sec-t" style={{ margin: 0 }}>匹配阈值</div>
                <span className="sp" />
                <NumInput value={th} min={0.5} max={0.99} step={0.01} onChange={setTh} className="sm" width={70} aria-label="匹配阈值" />
              </div>
              <input type="range" min={0.5} max={0.99} step={0.01} value={th} onChange={(e) => setTh(+e.target.value)} aria-label="匹配阈值滑块" />
            </section>
            <section className="col" style={{ gap: 6 }}>
              <div className="sec-t">眼睛范围 ROI（源画面像素）</div>
              <RectInputs r={f.roi} sw={sw} sh={sh} onChange={setRoi} />
              <div className="dim tip">程序在这个范围里搜索眼睛。四周给眨眼留出余量。</div>
            </section>
          </>
        ) : (
          <>
            <section className="col" style={{ gap: 8 }}>
              <div className="sec-t">眼睛模板</div>
              <div className="tpl-compare">
                <figure>
                  {baseTplUrl ? <img src={baseTplUrl} alt="原模板" /> : <span className="dim">无</span>}
                  <figcaption>原模板{baseTplSize ? ` ${baseTplSize.w}×${baseTplSize.h}` : ''}</figcaption>
                </figure>
                <I.chevron s={14} className="dim" />
                <figure className={f.template ? 'new' : ''}>
                  {f.template ? <img src={f.template.url} alt="新模板" data-testid="tpl-new" /> : <span className="dim">未截取</span>}
                  <figcaption>{f.template ? `新模板 ${f.template.rect.w}×${f.template.rect.h}` : '新模板'}</figcaption>
                </figure>
              </div>
              <button className="btn primary" onClick={capture} disabled={busy || !f.tplRect || !still || sourceLost} data-testid="tpl-capture">
                {busy ? <Spinner /> : <I.crop s={14} />}{f.template && !tplPending ? '已截取 · 重新截取' : '截取选框内像素'}
              </button>
              {(captureError || sourceLost) && <div className="callout warn" role="alert">{captureError || '视频源已切换或断开。请换成最新一帧后重新框选。'}</div>}
              {tplPending && f.template && <span className="warn-t tip">选框已移动，尚未重新截取；「应用并返回」时会按当前选框截取。</span>}
              <span className="dim tip">只截取定格帧的原始游戏像素，不含任何选框或文字。截取后右侧分数会按新模板重新计算。</span>
            </section>
            <section className="col" style={{ gap: 6 }}>
              <div className="row">
                <div className="sec-t" style={{ margin: 0 }}>定格帧 #{still?.frameId ?? '—'}</div>
                <span className="sp" />
                <button className="btn ghost xs" disabled={busy || !stale} onClick={useLatest} title="用最新一帧替换定格画面">{stale ? '换成最新一帧' : live ? '已是最新' : '等待新帧'}</button>
              </div>
              <div className="row" style={{ alignItems: 'baseline', gap: 6 }}>
                <span className="dim" style={{ fontSize: 12 }}>当前匹配</span>
                <b className={'num ' + sv.cls} data-testid="score">{sv.text}</b>
                <span className="dim" style={{ fontSize: 12 }}>/ 阈值 {th.toFixed(2)}</span>
              </div>
            </section>
            <section className="col" style={{ gap: 6 }}>
              <div className="sec-t">模板选框（源画面像素）</div>
              <RectInputs r={f.tplRect ?? { x: 0, y: 0, w: 0, h: 0 }} sw={sw} sh={sh} onChange={setTplRect} />
              <div className="dim tip">框出单只眼睛（含眼白），尽量贴边。可放大后微调。</div>
            </section>
          </>
        )}
        <div className="dim tip" style={{ marginTop: 'auto' }}>
          拖动空白处重画，拖边角调整；方向键移动 1 px，<kbd>Shift</kbd> 10 px，<kbd>Alt</kbd> 改尺寸。滚轮缩放，右键或空格拖动平移。<kbd>Esc</kbd> 取消。
        </div>
      </aside>
    </div>
  );
}

function RectInputs({ r, sw, sh, onChange }: { r: Rect; sw: number; sh: number; onChange: (r: Rect) => void }) {
  const f = (k: keyof Rect, max: number) => (
    <label>
      {k.toUpperCase()}
      <NumInput value={r[k]} min={k === 'w' || k === 'h' ? 2 : 0} max={max} onChange={(v) => onChange({ ...r, [k]: v })} className="sm mono" />
    </label>
  );
  return (
    <div className="rect-inputs">
      {f('x', sw - r.w)}
      {f('y', sh - r.h)}
      {f('w', sw - r.x)}
      {f('h', sh - r.y)}
    </div>
  );
}
