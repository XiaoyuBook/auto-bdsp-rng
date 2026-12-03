import { useEffect, useMemo, useRef, useState } from 'react';
import type { Rect, SeedConfig } from '../contract/types';
import { api, closeFraming, getState, setState, toast, useStore, shallow } from '../store';
import { Loupe, VideoStage, type StageHandle } from './VideoStage';
import { I, Spinner } from './icons';
import { NumInput } from './common';
import { coverage } from '../lib/geometry';
import type { Pt } from '../lib/geometry';

type Tool = 'roi' | 'template';

export function FramingWorkspace() {
  const framing = useStore((s) => s.framing);
  const frame = useStore((s) => s.frame);
  const overlay = useStore((s) => s.overlay);
  const { capture, captureResult } = useStore((s) => ({ capture: s.capture, captureResult: s.captureResult }), shallow);
  const stage = useRef<StageHandle>(null);
  const [cfg, setCfg] = useState<SeedConfig | null>(null);
  const [tool, setTool] = useState<Tool>('roi');
  const [tpl, setTpl] = useState<Rect | null>(null);
  const [tplUrl, setTplUrl] = useState<string | null>(null);
  const [cursor, setCursor] = useState<Pt | null>(null);
  const [zoom, setZoom] = useState(1);
  const [testing, setTesting] = useState<number | null>(null);
  const [saving, setSaving] = useState(false);
  const [dirty, setDirty] = useState(false);
  const debounce = useRef(0);
  // 验收脚本用：读取当前视图，把源像素换算到屏幕坐标
  useEffect(() => {
    (window as any).__framingStage = stage;
  });

  useEffect(() => {
    if (!framing) return;
    api().request('config.listSeed', {}).then((l) => setCfg(l.find((c) => c.id === framing.configId) ?? null));
    setDirty(false);
    setTool('roi');
    setTpl(null);
    setTplUrl(null);
    // 打开时把视图缩放到 ROI 附近，方便直接微调
    setTimeout(() => stage.current?.zoomTo(framing.roi, 1.2), 60);
  }, [framing?.configId]);

  useEffect(() => {
    if (!framing) return;
    clearTimeout(debounce.current);
    debounce.current = window.setTimeout(() => {
      api().request('config.previewRoi', { configId: framing.configId, roi: framing.roi, threshold: framing.threshold });
    }, 90);
  }, [framing?.roi, framing?.threshold, framing?.configId]);

  const sw = frame?.sourceWidth ?? 1920;
  const sh = frame?.sourceHeight ?? 1080;
  const locked = framing?.locked ?? false;

  const score = overlay.matchScore;
  const th = framing?.threshold ?? 0.8;
  const at = overlay.matchAt;
  const verdict = useMemo(() => {
    if (!framing) return null;
    if (!frame) return { tone: 'warn', text: '等待视频首帧。可按 Esc 取消。' } as const;
    if (score === undefined) return { tone: 'warn', text: 'ROI 比眼睛模板还小，无法匹配。请把选区拉大到能完整包住眼睛。' } as const;
    if (at && coverage(at, framing.roi) < 0.999) return { tone: 'warn', text: '最佳匹配贴着选区边缘，眨眼时可能被截断。建议四周各留出半个眼睛的余量。' } as const;
    if (score >= th) {
      const margin = score - th;
      return margin < 0.04
        ? ({ tone: 'warn', text: `能匹配，但分数 ${score.toFixed(3)} 只比阈值 ${th.toFixed(2)} 高 ${margin.toFixed(2)}，光线变化时可能丢帧。` } as const)
        : ({ tone: 'ok', text: `匹配稳定：分数 ${score.toFixed(3)}，比阈值 ${th.toFixed(2)} 高 ${margin.toFixed(2)}。绿框就是程序认定的眼睛位置。` } as const);
    }
    return { tone: 'bad', text: `分数 ${score.toFixed(3)} 低于阈值 ${th.toFixed(2)}。确认绿框是否落在眼睛上；若位置正确，可重新截取模板或调低阈值。` } as const;
  }, [framing, frame, score, th, at]);

  useEffect(() => {
    const k = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && getState().framing && !getState().ui.modal) {
        tryClose();
      }
    };
    document.addEventListener('keydown', k);
    return () => document.removeEventListener('keydown', k);
  });

  useEffect(() => {
    if (testing && captureResult && captureResult.at > testing) setTesting(null);
  }, [captureResult, testing]);

  if (!framing) return null;

  const setRoi = (r: Rect) => {
    setState((s) => ({ framing: s.framing && { ...s.framing, roi: r } }));
    setDirty(true);
  };
  const setTh = (t: number) => {
    setState((s) => ({ framing: s.framing && { ...s.framing, threshold: Math.round(t * 100) / 100 } }));
    setDirty(true);
  };
  function tryClose() {
    if (dirty && !confirm('放弃本次框选与阈值修改？')) return;
    closeFraming();
  }
  const save = async () => {
    if (!cfg) return;
    setSaving(true);
    try {
      await api().request('config.saveSeed', { config: { ...cfg, roi: framing.roi, threshold: framing.threshold } });
      toast(`已保存 ${cfg.id}${cfg.usedBy.length > 1 ? `（影响：${cfg.usedBy.join('、')}）` : ''}`, 'good');
      setDirty(false);
      closeFraming();
    } finally {
      setSaving(false);
    }
  };
  const captureTpl = async () => {
    if (!tpl || !frame) return;
    const r = await api().request('config.captureTemplate', { configId: framing.configId, roi: tpl, frameId: frame.frameId });
    setTplUrl(r.templateUrl);
    setTool('roi');
    setDirty(true);
    toast('已从当前画面截取眼睛模板', 'good');
  };
  const test = () => {
    setTesting(Date.now());
    api().request('capture.start', { configId: framing.configId, mode: cfg?.kind === 'tid' ? 'tid' : 'seed' });
  };

  const rects = [
    ...(tool === 'template' && tpl ? [{ id: 'tpl', rect: tpl, color: '#f4c452', label: '新模板', editable: true }] : []),
    { id: 'roi', rect: framing.roi, color: '#4fd8c4', label: `ROI ${framing.roi.w}×${framing.roi.h}`, editable: tool === 'roi', dashed: tool !== 'roi' },
    ...(at && tool === 'roi' ? [{ id: 'match', rect: at, color: score !== undefined && score >= th ? '#63d68e' : '#ff6b6b', label: score !== undefined ? `匹配 ${score.toFixed(3)}` : undefined, thin: true }] : []),
  ];

  const pct = (v: number) => `${Math.max(0, Math.min(100, ((v - 0.5) / 0.5) * 100))}%`;

  return (
    <div className="framing" data-testid="framing">
      <div className="framing-h">
        <button className="btn ghost sm" onClick={tryClose}>
          <I.chevron s={14} style={{ transform: 'rotate(180deg)' }} /> 返回
        </button>
        <h2>眼睛识别区域</h2>
        <span className="tag">{framing.configId}</span>
        {locked && <span className="tag warn"><I.lock s={11} /> 御三家固定配置：只能调整 ROI 和阈值</span>}
        {dirty && <span className="tag link">未保存</span>}
        <span className="sp" />
        <div className="seg">
          <button className={tool === 'roi' ? 'on' : ''} onClick={() => setTool('roi')}>框选 ROI</button>
          <button
            className={tool === 'template' ? 'on' : ''}
            disabled={locked}
            title={locked ? '御三家全自动使用内置眼睛模板' : '在画面上框出眼睛作为匹配模板'}
            style={locked ? { opacity: 0.4, cursor: 'not-allowed' } : undefined}
            onClick={() => {
              if (locked) return;
              setTool('template');
              if (!tpl) setTpl(at ?? { x: framing.roi.x + 20, y: framing.roi.y + 20, w: 120, h: 50 });
            }}
          >
            截取模板
          </button>
        </div>
      </div>

      <div className="framing-stage">
        <VideoStage
          ref={stage}
          frame={frame}
          rects={rects}
          drawable
          onCursor={setCursor}
          onViewChange={(v) => setZoom(v.scale)}
          ariaLabel="框选画面"
          onRectChange={(id, r) => (id === 'roi' ? setRoi(r) : setTpl(r))}
        />
        <div className="zoombar">
          <button className="btn ghost icon sm" title="缩小" onClick={() => stage.current?.zoomBy(1 / 1.5)}><I.zoomout s={15} /></button>
          <span className="num dim" style={{ width: 44, textAlign: 'center', fontSize: 12 }}>{Math.round(zoom * 100)}%</span>
          <button className="btn ghost icon sm" title="放大" onClick={() => stage.current?.zoomBy(1.5)}><I.zoomin s={15} /></button>
          <button className="btn ghost sm" title="适应窗口（双击画面）" onClick={() => stage.current?.fit()}><I.fit s={14} />全图</button>
          <button className="btn ghost sm" title="放大到选区" onClick={() => stage.current?.zoomTo(framing.roi, 1.2)}><I.target s={14} />选区</button>
        </div>
        <div className="coord" data-testid="coord">
          {cursor ? `${Math.floor(cursor.x)}, ${Math.floor(cursor.y)}` : '—'} · 源 {sw}×{sh}
        </div>
      </div>

      <aside className="framing-side">
        <section className="col" style={{ gap: 6 }}>
          <div className="sec-t">匹配反馈</div>
          <div className="row" style={{ alignItems: 'baseline' }}>
            <span style={{ fontSize: 28, fontWeight: 500 }} className={'num ' + (score !== undefined && score >= th ? 'good-t' : 'bad-t')} data-testid="score">
              {score !== undefined ? score.toFixed(3) : '—'}
            </span>
            <span className="dim">/ 阈值 {th.toFixed(2)}</span>
          </div>
          <div className="gauge" style={{ ['--th' as any]: pct(th), ['--me' as any]: pct(score ?? 0.5) }}>
            <div className="g-bar" />
            <div className="g-th" />
            <div className="g-me" style={{ background: score !== undefined && score >= th ? 'var(--good)' : 'var(--bad)' }} />
          </div>
          <div className="row dim" style={{ fontSize: 11, justifyContent: 'space-between' }}>
            <span>0.50</span><span>匹配越高越稳</span><span>1.00</span>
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
            <div className="sec-t" style={{ margin: 0 }}>识别阈值</div>
            <span className="sp" />
            <NumInput value={th} min={0.5} max={0.99} step={0.01} onChange={setTh} className="sm" width={70} />
          </div>
          <input type="range" min={0.5} max={0.99} step={0.01} value={th} onChange={(e) => setTh(+e.target.value)} aria-label="识别阈值" />
        </section>

        <section className="col" style={{ gap: 6 }}>
          <div className="sec-t">{tool === 'roi' ? 'ROI（源画面像素）' : '新模板（源画面像素）'}</div>
          <RectInputs
            r={tool === 'roi' ? framing.roi : tpl ?? { x: 0, y: 0, w: 0, h: 0 }}
            sw={sw}
            sh={sh}
            onChange={(r) => (tool === 'roi' ? setRoi(r) : setTpl(r))}
          />
          <div className="dim" style={{ fontSize: 11.5 }}>
            拖动空白处重画，拖动边或角调整；方向键移动 1 px，<kbd>Shift</kbd> 10 px，<kbd>Alt</kbd> 改尺寸。滚轮缩放，右键或空格拖动平移。
          </div>
        </section>

        <section className="col" style={{ gap: 6 }}>
          <div className="sec-t">放大镜</div>
          <Loupe frame={frame} at={cursor} rect={tool === 'roi' ? framing.roi : tpl ?? undefined} />
        </section>

        {tool === 'template' ? (
          <section className="col" style={{ gap: 8 }}>
            <div className="callout gold"><I.info s={15} /><span>框出单只眼睛（含眼白），尽量贴边。截取后会立即用新模板重新计算匹配分数。</span></div>
            <button className="btn primary" onClick={captureTpl} disabled={!tpl}><I.crop s={14} />截取为眼睛模板</button>
          </section>
        ) : (
          <section className="col" style={{ gap: 8 }}>
            <div className="row">
              <div className="sec-t" style={{ margin: 0 }}>眼睛模板</div>
              <span className="sp" />
              {tplUrl && <span className="tag link">已替换，未保存</span>}
            </div>
            {tplUrl ? <img src={tplUrl} alt="眼睛模板" style={{ width: '100%', imageRendering: 'pixelated', borderRadius: 6, border: '1px solid var(--line-2)' }} /> : <div className="dim" style={{ fontSize: 12 }}>{cfg?.hasTemplate ? '使用配置中已保存的模板' : '尚未截取模板'}</div>}
          </section>
        )}

        <section className="col" style={{ gap: 8, marginTop: 'auto' }}>
          {testing && capture ? (
            <div className="callout"><Spinner />测试捕捉中：眨眼 {capture.done}/{capture.total}</div>
          ) : captureResult && testing === null && captureResult.at > Date.now() - 20000 ? (
            <div className={'callout ' + (captureResult.ok ? '' : 'warn')}>{captureResult.ok ? <I.check s={15} /> : <I.warn s={15} />}<span>{captureResult.message}{captureResult.seed0 && <><br /><span className="mono" style={{ fontSize: 11.5 }}>{captureResult.seed0} {captureResult.seed1}</span></>}</span></div>
          ) : null}
          <div className="row">
            <button className="btn" onClick={test} disabled={!!testing}><I.eye s={14} />测试捕捉</button>
            <span className="sp" />
            <button className="btn ghost" onClick={tryClose}>取消</button>
            <button className="btn primary" onClick={save} disabled={saving || !dirty}>{saving ? <Spinner /> : <I.save s={14} />}保存</button>
          </div>
          {cfg && cfg.usedBy.length > 1 && <div className="dim" style={{ fontSize: 11.5 }}>保存会影响：{cfg.usedBy.join('、')}</div>}
        </section>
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
