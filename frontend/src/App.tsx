import { useEffect, useRef, useState } from 'react';
import { connectBackend, getState, setState, setUi, useStore, shallow, toast } from './store';
import { SampleBackend, type SceneId } from './sample/backend';
import { CommandPalette, GuideModal, KeymapModal, LogModal, Monitor, Rail, ScaleModal, TopBar, UpdateModal, VirtualPad } from './ui/Shell';
import { FramingWorkspace } from './ui/Framing';
import { scoreView } from './ui/MatchScore';
import { I } from './ui/icons';
import { HuntPage } from './pages/Hunt';
import { TidPage } from './pages/Tid';
import { StaticPage } from './pages/Static';
import { RecordsPage } from './pages/Records';
import { CapturePage, IvPage, OcrPage, ScriptPage } from './pages/Tools';
import { useMedia } from './ui/common';
import { VideoStage } from './ui/VideoStage';

const backend = new SampleBackend();
(window as any).__backend = backend;
(window as any).__store = { getState, setState };

export function App() {
  const [booted, setBooted] = useState(false);
  useEffect(() => {
    const off = connectBackend(backend);
    const scene = (new URLSearchParams(location.search).get('scene') as SceneId) || 'setup';
    backend.boot(scene);
    const page = new URLSearchParams(location.search).get('page');
    if (page) setState(() => ({ nav: { page: page as any, seq: 99 } }));
    else if (scene === 'tid' || scene === 'tidDone') setState(() => ({ nav: { page: 'tid', seq: 99 } }));
    setBooted(true);
    return () => {
      off();
    };
  }, []);
  if (location.hash === '#/preview') return <PreviewWindow />;
  if (!booted) return null;
  return <Shell />;
}

function Shell() {
  const { page, modal, framing, videoOpen, toasts } = useStore((s) => ({ page: s.nav.page, modal: s.ui.modal, framing: s.framing, videoOpen: s.ui.videoOpen, toasts: s.toasts }), shallow);
  const wide = useMedia('(min-width: 1180px)');
  // 宽屏：监视栏常驻（可拖动宽度、可收起）；窄屏：抽屉
  const [pinned, setPinned] = useState(true);
  useEffect(() => {
    if (wide) setUi({ videoOpen: pinned });
  }, [wide]);
  useEffect(() => {
    if (wide) setPinned(videoOpen);
  }, [videoOpen]);
  const mon = useMonitorWidth();
  // 大画布（眼睛选取 / OCR 区域）占用时只保留一份同源画面：监看栏收成日志栏
  const canvasBusy = !!framing || page === 'ocr';
  const docked = wide && videoOpen;
  const drawer = !wide && videoOpen && !framing;

  useEffect(() => {
    const k = (e: KeyboardEvent) => {
      if (!e.ctrlKey) return;
      if (e.key === '=' || e.key === '+') { e.preventDefault(); toast('界面缩放将在重启后生效（样例）'); }
      if (e.key === '-') { e.preventDefault(); toast('界面缩放将在重启后生效（样例）'); }
    };
    document.addEventListener('keydown', k);
    return () => document.removeEventListener('keydown', k);
  }, []);

  return (
    <div className="shell">
      <TopBar onScene={(id) => { backend.applyScene(id as SceneId); if (id === 'fresh') { backend.boot('fresh'); } setState(() => ({ nav: { page: id.startsWith('tid') ? 'tid' : 'hunt', seq: Date.now() }, framing: null })); }} />
      <Rail />
      <div className={'body ' + (docked ? 'with-mon' : '')} style={docked ? { gridTemplateColumns: `minmax(0, 1fr) ${canvasBusy ? Math.min(mon.width, 320) : mon.width}px` } : undefined}>
        <div className="main-wrap">
          <main className="main" id="main" aria-hidden={framing ? true : undefined}>
            {page === 'hunt' && <HuntPage />}
            {page === 'tid' && <TidPage />}
            {page === 'static' && <StaticPage />}
            {page === 'capture' && <CapturePage />}
            {page === 'iv' && <IvPage />}
            {page === 'script' && <ScriptPage />}
            {page === 'ocr' && <OcrPage />}
            {page === 'records' && <RecordsPage />}
          </main>
          {framing && <FramingWorkspace />}
        </div>
        {docked && (
          <div className="mon-wrap">
            {!canvasBusy && <MonResizer onDrag={mon.set} onReset={mon.reset} width={mon.width} min={mon.min} max={mon.max} />}
            <Monitor logOnly={canvasBusy} onCollapse={() => setUi({ videoOpen: false })} />
          </div>
        )}
        {wide && !videoOpen && (
          <button className="mon-tab" onClick={() => setUi({ videoOpen: true })} title="展开监看栏（画面与日志）" data-testid="mon-expand">
            <I.video s={15} />
            <span>画面与日志</span>
          </button>
        )}
        {drawer && (
          <>
            <div className="drawer-mask" onClick={() => setUi({ videoOpen: false })} />
            <div className="drawer"><Monitor /></div>
          </>
        )}
      </div>
      {modal === 'log' && <LogModal />}
      {modal === 'update' && <UpdateModal />}
      {modal === 'scale' && <ScaleModal />}
      {modal === 'keymap' && <KeymapModal />}
      {modal === 'guide' && <GuideModal />}
      <VirtualPad />
      <CommandPalette />
      <div className="toasts" aria-live="polite">
        {toasts.map((t) => <div key={t.id} className={'toast ' + t.tone}>{t.text}</div>)}
      </div>
    </div>
  );
}

/** 独立预览窗口：只显示画面与叠加信息，可置顶 */
function PreviewWindow() {
  const [, force] = useState(0);
  useEffect(() => {
    const off = connectBackend(backend);
    backend.boot('setup');
    force(1);
    return () => { off(); };
  }, []);
  const frame = useStore((s) => s.frame);
  const o = useStore((s) => s.overlay);
  const sv = scoreView(o.matchScore, o.threshold, o.matchReason);
  return (
    <div style={{ position: 'fixed', inset: 0 }}>
      <VideoStage frame={frame} rects={o.matchAt ? [{ id: 'm', rect: o.matchAt, color: sv.tone === 'good' ? '#63d68e' : '#ff6b6b', thin: true }] : []} interactive={false}>
        <div className="ovl tl"><span className="pill">Adv <b className="num">{o.adv}</b></span></div>
        <div className="ovl tr"><span className="pill" title={sv.title}><span className={sv.cls}>{sv.text}</span> / {o.threshold !== undefined ? o.threshold.toFixed(2) : '—'}</span> <span className="sample-badge" style={{ height: 20 }}>样例数据</span></div>
      </VideoStage>
    </div>
  );
}

// ───────────── 监看栏宽度：按窗口给默认值，拖动后记在本机 ─────────────
const MON_KEY = 'mon.width';
const RAIL_W = () => parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--rail-w')) || 168;
function monBounds() {
  const vw = window.innerWidth;
  const min = 300;
  // 主区至少保留 560px，监看栏最多 720px
  const max = Math.max(min, Math.min(720, vw - RAIL_W() - 560));
  const def = Math.round(Math.min(max, Math.max(320, Math.min(520, vw * 0.27))));
  return { min, max, def };
}
function useMonitorWidth() {
  const [saved, setSaved] = useState<number | null>(() => {
    const v = Number(localStorage.getItem(MON_KEY));
    return Number.isFinite(v) && v > 0 ? v : null;
  });
  const [, setTick] = useState(0);
  useEffect(() => {
    const h = () => setTick((t) => t + 1);
    window.addEventListener('resize', h);
    return () => window.removeEventListener('resize', h);
  }, []);
  const b = monBounds();
  const width = Math.round(Math.min(b.max, Math.max(b.min, saved ?? b.def)));
  return {
    width,
    min: b.min,
    max: b.max,
    set: (w: number) => {
      const v = Math.round(Math.min(b.max, Math.max(b.min, w)));
      setSaved(v);
      localStorage.setItem(MON_KEY, String(v));
    },
    reset: () => {
      setSaved(null);
      localStorage.removeItem(MON_KEY);
    },
  };
}

function MonResizer({ width, min, max, onDrag, onReset }: { width: number; min: number; max: number; onDrag: (w: number) => void; onReset: () => void }) {
  const start = useRef<{ x: number; w: number } | null>(null);
  return (
    <div
      className="mon-resizer"
      role="separator"
      aria-orientation="vertical"
      aria-label="调整监看栏宽度"
      aria-valuenow={width}
      aria-valuemin={min}
      aria-valuemax={max}
      tabIndex={0}
      title="拖动调整宽度，双击恢复默认"
      data-testid="mon-resizer"
      onPointerDown={(e) => {
        (e.target as HTMLElement).setPointerCapture(e.pointerId);
        start.current = { x: e.clientX, w: width };
        document.body.classList.add('resizing');
      }}
      onPointerMove={(e) => {
        if (!start.current) return;
        onDrag(start.current.w + (start.current.x - e.clientX));
      }}
      onPointerUp={() => {
        start.current = null;
        document.body.classList.remove('resizing');
      }}
      onDoubleClick={onReset}
      onKeyDown={(e) => {
        if (e.key === 'ArrowLeft') onDrag(width + (e.shiftKey ? 40 : 10));
        if (e.key === 'ArrowRight') onDrag(width - (e.shiftKey ? 40 : 10));
      }}
    />
  );
}
