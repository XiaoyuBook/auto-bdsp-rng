import { useEffect, useRef, useState } from 'react';
import { connectBackend, getState, setState, setUi, useStore, shallow, toast } from './store';
import { SampleBackend, type SceneId } from './sample/backend';
import { DesktopBackend, isDesktop } from './desktop/backend';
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

const desktopBackend = isDesktop ? new DesktopBackend() : null;
const sampleBackend = isDesktop ? null : new SampleBackend();
if (sampleBackend) {
  (window as any).__backend = sampleBackend;
  (window as any).__store = { getState, setState };
}

function openPreview() {
  if (desktopBackend) {
    desktopBackend.openPreview().catch((error: unknown) =>
      toast(`无法打开独立预览：${error instanceof Error ? error.message : String(error)}`, 'error'),
    );
  } else {
    window.open(location.href.split('#')[0] + '#/preview', 'preview', 'width=800,height=480');
  }
}

function applyScene(id: string) {
  if (!sampleBackend) return;
  sampleBackend.applyScene(id as SceneId);
  if (id === 'fresh') sampleBackend.boot('fresh');
  setState(() => ({ nav: { page: id.startsWith('tid') ? 'tid' : 'hunt', seq: Date.now() }, framing: null }));
}

export function App() {
  const [booted, setBooted] = useState(false);
  const preview = location.hash === '#/preview';
  useEffect(() => {
    if (desktopBackend) {
      if (!preview) setState(() => ({ nav: { page: 'static', seq: 0 } }));
      let off: (() => void) | undefined;
      try {
        off = connectBackend(desktopBackend);
      } catch (error) {
        setState(() => ({ runtimeError: error instanceof Error ? error.message : String(error) }));
      }
      setBooted(true);
      return off;
    }
    if (!sampleBackend) return;
    const off = connectBackend(sampleBackend);
    const params = new URLSearchParams(location.search);
    const scene = preview ? 'setup' : (params.get('scene') as SceneId) || 'setup';
    sampleBackend.boot(scene);
    if (!preview) {
      const page = params.get('page');
      if (page) setState(() => ({ nav: { page: page as any, seq: 99 } }));
      else if (scene === 'tid' || scene === 'tidDone') setState(() => ({ nav: { page: 'tid', seq: 99 } }));
    }
    setBooted(true);
    return off;
  }, [preview]);
  if (!booted) return null;
  return preview ? <PreviewWindow /> : <Shell />;
}

function RuntimeStatus() {
  const { connected, error } = useStore((s) => ({ connected: s.connected, error: s.runtimeError }), shallow);
  if (!isDesktop || (connected && !error)) return null;
  return (
    <div className={`callout${error ? ' warn' : ''}`} role={error ? 'alert' : 'status'} style={{ margin: '12px 12px 0', flexShrink: 0 }}>
      <I.info s={15} />
      {error ? <span>运行时不可用：{error}</span> : <span>正在连接桌面服务…</span>}
    </div>
  );
}

function Shell() {
  const { page, modal, framing, videoOpen, toasts } = useStore((s) => ({ page: s.nav.page, modal: s.ui.modal, framing: s.framing, videoOpen: s.ui.videoOpen, toasts: s.toasts }), shallow);
  const wide = useMedia('(min-width: 1180px)');
  // 宽屏：监视栏常驻（可拖动宽度、可收起）；窄屏：抽屉
  const [pinned, setPinned] = useState(!isDesktop);
  useEffect(() => {
    if (wide) setUi({ videoOpen: pinned });
  }, [wide]);
  useEffect(() => {
    if (wide) setPinned(videoOpen);
  }, [videoOpen]);
  const mon = useMonitorWidth();
  const [scriptVisited, setScriptVisited] = useState(false);
  useEffect(() => {
    if (page === 'script') setScriptVisited(true);
  }, [page]);
  // 大画布（眼睛选取 / OCR 区域）占用时只保留一份同源画面：监看栏收成日志栏
  const canvasBusy = !!framing || page === 'ocr';
  const docked = wide && videoOpen;
  const drawer = !wide && videoOpen && !canvasBusy;

  useEffect(() => {
    if (isDesktop) return;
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
      <TopBar onScene={sampleBackend ? applyScene : undefined} onPreview={openPreview} />
      <Rail />
      <div className={'body ' + (docked ? 'with-mon' : '')} style={docked ? { gridTemplateColumns: `minmax(0, 1fr) ${canvasBusy ? Math.min(mon.width, 320) : mon.width}px` } : undefined}>
        <div className="main-wrap">
          <main className="main" id="main" aria-hidden={framing ? true : undefined}>
            <div className="main-layout">
              {isDesktop && <RuntimeStatus />}
              <div className="main-content">
                {page === 'hunt' && <HuntPage />}
                {page === 'tid' && <TidPage />}
                {page === 'static' && <StaticPage />}
                {page === 'capture' && <CapturePage />}
                {page === 'iv' && <IvPage />}
                {(scriptVisited || page === 'script') && <div style={{ height: '100%' }} hidden={page !== 'script'}><ScriptPage /></div>}
                {page === 'ocr' && <OcrPage />}
                {page === 'records' && <RecordsPage />}
              </div>
            </div>
          </main>
          {framing && <FramingWorkspace />}
        </div>
        {docked && (
          <div className="mon-wrap">
            {!canvasBusy && <MonResizer onDrag={mon.set} onReset={mon.reset} width={mon.width} min={mon.min} max={mon.max} />}
            <Monitor onPreview={openPreview} logOnly={canvasBusy} onCollapse={() => setUi({ videoOpen: false })} />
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
            <div className="drawer"><Monitor onPreview={openPreview} /></div>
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
  const sample = useStore((s) => s.sample);
  const frame = useStore((s) => s.frame);
  const o = useStore((s) => s.overlay);
  const sv = scoreView(o.matchScore, o.threshold, o.matchReason);
  return (
    <div style={{ position: 'fixed', inset: 0 }}>
      <VideoStage frame={frame} rects={o.matchAt ? [{ id: 'm', rect: o.matchAt, color: sv.tone === 'good' ? '#63d68e' : '#ff6b6b', thin: true }] : []} interactive={false}>
        <div className="ovl tl"><span className="pill">Adv <b className="num">{o.adv}</b></span></div>
        <div className="ovl tr"><span className="pill" title={sv.title}><span className={sv.cls}>{sv.text}</span> / {o.threshold !== undefined ? o.threshold.toFixed(2) : '—'}</span> {sample && !isDesktop && <span className="sample-badge" style={{ height: 20 }}>样例数据</span>}</div>
      </VideoStage>
      {isDesktop && <div style={{ position: 'absolute', top: 32, left: 0, right: 0 }}><RuntimeStatus /></div>}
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
