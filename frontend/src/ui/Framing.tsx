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
 * 右侧监视栏原地眼睛选取面板：点击按钮瞬间抓拍静态帧定格，
 * 直接在右侧视频区域框选眼睛范围 ROI 与眼睛模板，不遮挡左侧配置编辑卡。
 */
export function FramingWorkspace({ onCollapse }: { onCollapse?: () => void }) {
  const f = useStore((s) => s.framing);
  const live = useStore((s) => s.frame);
  const video = useStore((s) => s.devices.video);
  const overlay = useStore((s) => s.overlay);
  const seedEdit = useStore((s) => s.seedEdit);
  const stage = useRef<StageHandle>(null);
  const [still, setStill] = useState<PreviewFrame | null>(live);
  const [capturingStill, setCapturingStill] = useState(false);
  const [cursor, setCursor] = useState<Pt | null>(null);
  const [zoom, setZoom] = useState(1);
  const [busy, setBusy] = useState(false);
  const [tplPending, setTplPending] = useState(false);
  const [captureError, setCaptureError] = useState('');
  const [previewError, setPreviewError] = useState('');
  const operation = useRef(0);
  const snapOp = useRef(0);
  useEffect(() => () => { operation.current++; snapOp.current++; }, []);
  useEffect(() => {
    // 像素走查只在开发服务器暴露，关闭画布时不保留旧视图。
    if (!import.meta.env.DEV) return;
    (window as any).__framingStage = stage;
    return () => { if ((window as any).__framingStage === stage) delete (window as any).__framingStage; };
  }, []);

  const videoConnected = video.status === 'connected';
  const takeSnapshot = async (autoFocus?: { mode: 'roi' | 'template'; roi: Rect }) => {
    const op = ++snapOp.current;
    setCaptureError('');
    if (getState().devices.video.status !== 'connected') {
      setStill(null);
      return;
    }
    setCapturingStill(true);
    try {
      const snap = await api().request('devices.captureSnapshot', {});
      if (op !== snapOp.current) return;
      setStill(snap);
      if (getState().framing?.mode === 'template') setTplPending(true);
    } catch (error: unknown) {
      if (op !== snapOp.current) return;
      const fallback = getState().frame;
      if (fallback) {
        setStill(fallback);
        api().request('devices.pinFrame', frameIdentity(fallback)).catch(() => {});
      } else {
        setCaptureError(frameError(error, '请确认视频源已连接后点「重拍一帧」。'));
      }
    } finally {
      if (op === snapOp.current) {
        setCapturingStill(false);
        if (autoFocus) {
          window.setTimeout(() => {
            if (autoFocus.roi.w > 0 && autoFocus.roi.h > 0) {
              stage.current?.zoomTo(autoFocus.roi, autoFocus.mode === 'template' ? 0.6 : 0.9);
            } else {
              stage.current?.fit();
            }
          }, 40);
        }
      }
    }
  };

  const openKey = f ? `${f.seq}|${f.configId}|${f.from}` : '';
  useEffect(() => {
    if (!f) return;
    setStill(getState().frame);
    setTplPending(f.mode === 'template');
    void takeSnapshot({ mode: f.mode, roi: f.roi });
  }, [openKey]);

  useEffect(() => {
    if (f && !still && live && videoConnected && !capturingStill) {
      void takeSnapshot({ mode: f.mode, roi: f.roi });
    }
  }, [live, still, videoConnected]);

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
    if (!videoConnected) return { tone: 'warn', text: '等待视频画面。可以先按 Esc 回到配置。' } as const;
    if (overlay.matchScore === undefined) return { tone: 'warn', text: overlay.matchReason ?? '还没有匹配分数。确认 ROI 能完整包住眼睛，且模板已就绪。' } as const;
    const score = overlay.matchScore;
    if (at && coverage(at, f.roi) < 0.999) return { tone: 'warn', text: '最佳匹配贴着 ROI 边缘，眨眼时可能被截断。建议四周各留出半只眼睛的余量。' } as const;
    if (score >= th) {
      const margin = score - th;
      return margin < 0.04
        ? ({ tone: 'warn', text: `能匹配，但分数只比阈值高 ${margin.toFixed(3)}，光线变化时可能丢帧。` } as const)
        : ({ tone: 'ok', text: `匹配稳定，比阈值高 ${margin.toFixed(3)}。` } as const);
    }
    return { tone: 'bad', text: `低于阈值 ${th.toFixed(2)}。可重新截取模板或调低阈值。` } as const;
  }, [f, videoConnected, overlay.matchScore, overlay.matchReason, th, at]);

  if (!f) return null;
  const mode = f.mode;
  const sw = still?.sourceWidth ?? video.sourceWidth ?? live?.sourceWidth ?? 1920;
  const sh = still?.sourceHeight ?? video.sourceHeight ?? live?.sourceHeight ?? 1080;
  const sourceLost = !!still && (!videoConnected || (video.sourceId !== undefined && still.sourceId !== video.sourceId)
    || (video.sourceWidth !== undefined && still.sourceWidth !== video.sourceWidth)
    || (video.sourceHeight !== undefined && still.sourceHeight !== video.sourceHeight));

  const retake = () => {
    if (busy || capturingStill) return;
    if (sourceLost) {
      patchFraming({ tplRect: null });
      setTplPending(false);
    }
    void takeSnapshot(sourceLost ? { mode, roi: f.roi } : undefined);
  };

  const baseTplUrl = f.prevTemplate?.url ?? seedEdit?.cfg.templateUrl;
  const baseTplSize = f.prevTemplate?.rect ?? seedEdit?.cfg.templateSize;

  function cancel() {
    cancelEyeCanvas();
  }

  const capture = async (): Promise<boolean> => {
    const rect = f?.tplRect;
    if (!f || !rect || rect.w < 2 || rect.h < 2 || !still || busy) return false;
    if (!videoConnected || sourceLost) {
      setCaptureError('原始帧已过期。请点「重拍一帧」并重新框选。');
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
      if (op === operation.current) setCaptureError(frameError(e, '请点「重拍一帧」并重新框选。'));
      return false;
    } finally {
      if (op === operation.current) setBusy(false);
    }
  };

  const apply = async () => {
    const needCapture = tplPending || (mode === 'template' && !f.template && !!f.tplRect && f.tplRect.w >= 2 && f.tplRect.h >= 2);
    if (needCapture) {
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
  const setMode = (m: 'roi' | 'template') => {
    if (busy || (m === 'template' && f.locked)) return;
    patchFraming({ mode: m });
    if (m === 'template' && !f.template) setTplPending(true);
  };

  // 框选期间不在画布内绘制遮挡眼睛的大色块标签或实时匹配绿框
  const rects =
    mode === 'roi'
      ? [{ id: 'roi', rect: f.roi, color: '#4fd8c4', editable: true }]
      : [
          { id: 'roi', rect: f.roi, color: 'rgba(79,216,196,0.55)', dashed: true },
          { id: 'tpl', rect: f.tplRect ?? { x: 0, y: 0, w: 0, h: 0 }, color: '#f4c452', editable: true },
        ];

  const activeRect = mode === 'roi' ? f.roi : (f.tplRect ?? { x: 0, y: 0, w: 0, h: 0 });
  const applyDisabled = busy || capturingStill || ((tplPending || mode === 'template') && (!still || sourceLost || !f.tplRect || f.tplRect.w < 2 || f.tplRect.h < 2));

  return (
    <aside className={'mon mon-framing ' + (mode === 'template' ? 'tpl-mode' : 'roi-mode')} aria-label={TITLE[mode]} data-testid="framing" data-mode={mode}>
      <div className="mon-h mon-framing-h">
        <b data-testid="framing-title">{TITLE[mode]} · {f.configId}</b>
        <div className="seg" role="tablist" aria-label="选取内容">
          <button role="tab" aria-selected={mode === 'roi'} className={mode === 'roi' ? 'on' : ''} onClick={() => setMode('roi')} data-testid="mode-roi">眼睛范围</button>
          <button
            role="tab"
            aria-selected={mode === 'template'}
            className={mode === 'template' ? 'on' : ''}
            disabled={f.locked}
            title={f.locked ? '御三家专用配置使用内置眼睛模板，不能替换' : '在静帧上框出单只眼睛作为匹配模板'}
            onClick={() => setMode('template')}
            data-testid="mode-template"
          >
            {f.locked && <I.lock s={11} />}眼睛模板
          </button>
        </div>
        <button className="btn xs" disabled={busy || capturingStill || !videoConnected} onClick={retake} title="重新抓拍当前画面静帧（若刚好拍到眨眼可重拍）" data-testid="framing-retake">
          {capturingStill ? <Spinner s={11} /> : <I.refresh s={12} />}重拍一帧
        </button>
        <span className="sp" />
        <button className="btn ghost xs" onClick={cancel} data-testid="framing-cancel" title="取消修改（Esc）">取消</button>
        <button className="btn primary xs" onClick={apply} disabled={applyDisabled} data-testid="framing-apply">
          {busy ? <Spinner s={11} /> : <I.check s={12} />}应用
        </button>
        {onCollapse && (
          <button className="btn ghost xs" title="收起监看栏" aria-label="收起监看栏" onClick={() => { cancel(); onCollapse(); }} data-testid="mon-collapse">
            <I.chevron s={13} />
          </button>
        )}
      </div>

      <div className="mon-video mon-framing-stage">
        {videoConnected && still ? (
          <VideoStage
            ref={stage}
            frame={still}
            sourceWidth={sw}
            sourceHeight={sh}
            interactive={!busy && !sourceLost}
            rects={rects}
            drawable
            onCursor={setCursor}
            onViewChange={(v) => setZoom(v.scale)}
            ariaLabel={TITLE[mode]}
            onRectChange={(id, r) => (id === 'roi' ? setRoi(r) : setTplRect(r))}
          />
        ) : (
          <div className="stage">
            <div className="no-video">
              <I.video s={28} />
              <span>{videoConnected ? '正在抓拍静帧…' : '视频源未连接'}</span>
              {!videoConnected && <button className="btn sm" onClick={() => setUi({ popover: 'video' })}>连接视频源</button>}
            </div>
          </div>
        )}
        {still && (
          <div className="ovl tl">
            <span className="pill" style={{ fontSize: 11 }}>
              <span className="dim">静帧</span>
              <span className="mono">#{still.frameId}</span>
            </span>
          </div>
        )}
        <div className="zoombar">
          <button className="btn ghost icon sm" title="缩小" onClick={() => stage.current?.zoomBy(1 / 1.5)}><I.zoomout s={14} /></button>
          <span className="num dim" style={{ width: 40, textAlign: 'center', fontSize: 11.5 }}>{Math.round(zoom * 100)}%</span>
          <button className="btn ghost icon sm" title="放大" onClick={() => stage.current?.zoomBy(1.5)}><I.zoomin s={14} /></button>
          <button className="btn ghost xs" title="完整画面（双击画面）" onClick={() => stage.current?.fit()}><I.fit s={12} />全图</button>
          <button className="btn ghost xs" title="放大居中到当前选框" onClick={() => stage.current?.zoomTo(mode === 'template' && f.tplRect ? f.tplRect : f.roi, mode === 'template' ? 1.2 : 0.9)} data-testid="zoom-sel"><I.target s={12} />选框</button>
        </div>
        <div className="coord" data-testid="coord">
          {cursor ? `${Math.floor(cursor.x)}, ${Math.floor(cursor.y)}` : '—'} · {sw}×{sh}
        </div>
      </div>

      <div className="mon-framing-assist">
        {previewError && <div className="callout warn" role="alert">{previewError}</div>}
        {(captureError || sourceLost) && <div className="callout warn" role="alert">{captureError || '视频源已切换或断开，请点「重拍一帧」后重新框选。'}</div>}

        <div className="row" style={{ gap: 8 }}>
          <span className="sec-t" style={{ margin: 0 }}>{mode === 'roi' ? '眼睛范围 ROI' : '眼睛模板选区'}</span>
          <b className="num" style={{ fontSize: 12.5, color: mode === 'roi' ? 'var(--sig)' : 'var(--gold)' }}>{activeRect.w}×{activeRect.h}</b>
          <span className="sp" />
          <span className="dim" style={{ fontSize: 11.5 }}>{mode === 'roi' ? '当前匹配' : '实时匹配'}</span>
          <b className={'num ' + sv.cls} style={{ fontSize: 12.5 }} data-testid="score">{sv.text}</b>
          <span className="dim" style={{ fontSize: 11.5 }}>/ {th.toFixed(2)}</span>
        </div>

        <RectInputs
          r={activeRect}
          sw={sw}
          sh={sh}
          onChange={(r) => (mode === 'roi' ? setRoi(r) : setTplRect(r))}
        />

        {mode === 'roi' ? (
          verdict && (
            <div className={'verdict ' + verdict.tone} data-testid="verdict" style={{ padding: '7px 10px', fontSize: 12 }}>
              {verdict.tone === 'ok' ? <I.check s={14} /> : <I.warn s={14} />}
              <span>{verdict.text}</span>
            </div>
          )
        ) : (
          <div className="tpl-compare">
            <figure>
              {baseTplUrl ? <img src={baseTplUrl} alt="原模板" /> : <span className="dim">无</span>}
              <figcaption>原模板{baseTplSize ? ` ${baseTplSize.w}×${baseTplSize.h}` : ''}</figcaption>
            </figure>
            <I.chevron s={14} className="dim" />
            <figure className="new">
              {still && f.tplRect && f.tplRect.w >= 2 && f.tplRect.h >= 2 ? (
                <TplCropPreview frame={still} rect={f.tplRect} />
              ) : f.template ? (
                <img src={f.template.url} alt="新模板" data-testid="tpl-new" />
              ) : (
                <span className="dim">未框选</span>
              )}
              <figcaption>{f.tplRect ? `新模板 ${f.tplRect.w}×${f.tplRect.h}` : '新模板'}</figcaption>
            </figure>
          </div>
        )}

        <div className="dim" style={{ fontSize: 11, lineHeight: 1.45 }}>
          空白处拖动重画，悬停边角调整；滚轮缩放，右键/空格平移；方向键 1 px（<kbd>Shift</kbd> 10 px，<kbd>Alt</kbd> 改尺寸）；<kbd>Esc</kbd> 取消。
        </div>
      </div>
    </aside>
  );
}

function TplCropPreview({ frame, rect }: { frame: PreviewFrame; rect: Rect }) {
  const ref = useRef<HTMLCanvasElement>(null);
  const imgRef = useRef<{ url: string; img: HTMLImageElement } | null>(null);
  const [loadedUrl, setLoadedUrl] = useState('');

  useEffect(() => {
    if (imgRef.current?.url === frame.url) {
      setLoadedUrl(frame.url);
      return;
    }
    let active = true;
    const img = new Image();
    img.onload = () => {
      if (!active) return;
      imgRef.current = { url: frame.url, img };
      setLoadedUrl(frame.url);
    };
    img.src = frame.url;
    return () => { active = false; img.onload = null; };
  }, [frame.url]);

  useEffect(() => {
    const c = ref.current;
    const entry = imgRef.current;
    if (!c || !entry || entry.url !== loadedUrl) return;
    const { img } = entry;
    const scaleX = img.naturalWidth / Math.max(1, frame.sourceWidth);
    const scaleY = img.naturalHeight / Math.max(1, frame.sourceHeight);
    c.width = Math.max(2, Math.round(rect.w));
    c.height = Math.max(2, Math.round(rect.h));
    const g = c.getContext('2d');
    if (!g) return;
    g.imageSmoothingEnabled = false;
    g.clearRect(0, 0, c.width, c.height);
    g.drawImage(
      img,
      rect.x * scaleX,
      rect.y * scaleY,
      rect.w * scaleX,
      rect.h * scaleY,
      0,
      0,
      c.width,
      c.height,
    );
  }, [loadedUrl, frame.sourceWidth, frame.sourceHeight, rect.x, rect.y, rect.w, rect.h]);

  return <canvas ref={ref} data-testid="tpl-new" style={{ maxWidth: '100%', height: 40, imageRendering: 'pixelated', borderRadius: 3 }} />;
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
      {f('x', Math.max(0, sw - r.w))}
      {f('y', Math.max(0, sh - r.h))}
      {f('w', Math.max(2, sw - r.x))}
      {f('h', Math.max(2, sh - r.y))}
    </div>
  );
}
