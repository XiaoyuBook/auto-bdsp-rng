import { useEffect, useRef, useState } from 'react';
import { api, cancelEyeCanvas, connectBackend, controllerOccupied, savePreferences, getState, setState, setUi, useStore, shallow, toast } from './store';
import { SampleBackend, type SceneId } from './sample/backend';
import { createDesktopBackend, isDesktop, isTauri, cancelTauriInput } from './desktop/backend';
import { useTauriPreview } from './desktop/live-preview';
import { CommandPalette, GuideModal, KeymapModal, Monitor, Rail, ScaleModal, TopBar, UpdateModal, VirtualPad } from './ui/Shell';
import { JoyConPad } from './ui/JoyConPad';
import { LogModal } from './ui/FullLogModal';
import { scoreView } from './ui/MatchScore';
import { I } from './ui/icons';
import { HuntPage } from './pages/Hunt';
import { TidPage } from './pages/Tid';
import { StaticPage } from './pages/Static';
import { RecordsPage } from './pages/Records';
import { CapturePage, OcrPage, ScriptPage } from './pages/Tools';
import { LabelPage } from './pages/LabelEditor';
import { IvPage } from './pages/IvTool';
import { useMedia } from './ui/common';
import { VideoStage } from './ui/VideoStage';
import type { PreviewPreferences } from './contract/types';
import { errorText } from './lib/frames';

const desktopBackend = createDesktopBackend();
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
  const [preferencesLoaded, setPreferencesLoaded] = useState(false);
  const snapshotVersion = useStore((s) => s.connected && !s.sample ? s.version : '');
  const readinessSent = useRef(false);
  const preview = location.hash === '#/preview';
  const padOverlay = location.hash === '#/pad';
  const secondary = preview || padOverlay;
  useTauriPreview(booted && !padOverlay);
  useEffect(() => {
    if (desktopBackend) {
      if (!secondary) setState(() => ({ nav: { page: 'static', seq: 0 } }));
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
    const scene = secondary ? 'setup' : (params.get('scene') as SceneId) || 'setup';
    sampleBackend.boot(scene);
    if (!secondary) {
      const page = params.get('page');
      if (page) setState(() => ({ nav: { page: page as any, seq: 99 } }));
      else if (scene === 'tid' || scene === 'tidDone') setState(() => ({ nav: { page: 'tid', seq: 99 } }));
    }
    setBooted(true);
    return off;
  }, [secondary]);
  useEffect(() => {
    if (!booted || secondary) return;
    let active = true;
    const original = getState().preferences;
    api().request('prefs.get', {}).then((preferences) => {
      if (active) {
        setState((state) => state.preferences === original ? { preferences } : {});
        setPreferencesLoaded(true);
      }
    }).catch((error: unknown) => { if (active) toast(`无法读取窗口偏好：${error instanceof Error ? error.message : String(error)}`, 'error'); });
    return () => { active = false; };
  }, [booted, secondary]);
  useEffect(() => {
    if (!isDesktop || secondary || !booted || !preferencesLoaded || !snapshotVersion || readinessSent.current) return;
    readinessSent.current = true;
    void api().request('app.rendererReady', { version: snapshotVersion }).catch(() => {});
  }, [booted, secondary, preferencesLoaded, snapshotVersion]);
  if (!booted) return null;
  if (padOverlay) return <PadOverlayWindow />;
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
  const activity = useStore((s) => s.activity);
  const { page, modal, framing, videoOpen, toasts } = useStore((s) => ({ page: s.nav.page, modal: s.ui.modal, framing: s.framing, videoOpen: s.ui.videoOpen, toasts: s.toasts }), shallow);
  const wide = useMedia('(min-width: 1180px)');
  const collapsed = useStore((s) => s.preferences?.monitorCollapsed ?? false);
  const monitorOpen = wide ? (!collapsed || !!framing) : (videoOpen || !!framing);
  const toggleMonitor = (open: boolean) => {
    if (wide) void savePreferences({ monitorCollapsed: !open });
    else setUi({ videoOpen: open });
  };
  const mon = useMonitorWidth();
  const [scriptVisited, setScriptVisited] = useState(false);
  useEffect(() => {
    if (page === 'script') setScriptVisited(true);
  }, [page]);
  // OCR / 搜图标签大画布占用时只保留一份同源画面：监看栏收成日志栏；眼睛框选直接在右侧监看栏视频区进行
  const canvasBusy = page === 'ocr' || page === 'label';
  const docked = wide && monitorOpen;
  const drawer = !wide && monitorOpen && !canvasBusy;

  useEffect(() => {
    const k = (e: KeyboardEvent) => {
      if (!e.ctrlKey || !['=', '+', '-', '0'].includes(e.key)) return;
      e.preventDefault();
      const current = getState().preferences?.zoomFactor || 1;
      const zoomFactor = e.key === '0' ? 1 : Math.max(0.5, Math.min(1.25, Math.round((current + (e.key === '-' ? -0.05 : 0.05)) * 100) / 100));
      void savePreferences({ zoomFactor });
    };
    document.addEventListener('keydown', k);
    return () => document.removeEventListener('keydown', k);
  }, []);

  return (
    <div className={'shell' + (isDesktop ? ' desktop-shell' : '') + (isTauri ? ' tauri-shell' : '')}>
      <Rail onScene={sampleBackend ? applyScene : undefined} onPreview={openPreview} />
      <TopBar onPreview={openPreview} monitorOpen={monitorOpen} onToggleMonitor={() => toggleMonitor(!monitorOpen)} />
      <div className={'body ' + (docked ? 'with-mon' : '')} style={docked ? { gridTemplateColumns: `minmax(0, 1fr) ${canvasBusy ? Math.min(mon.width, 320) : mon.width}px` } : undefined}>
        <div className="main-wrap">
          <main className="main" id="main">
            <div className="main-layout">
              {activity.mode === 'shuttingDown' && <div className="callout" role="status" style={{ margin: '12px 12px 0', flexShrink: 0 }}>
                正在关闭程序{activity.blockers.length > 0 && `，等待${activity.blockers.map((item) => item.stage === 'saving' ? `${item.label}保存完成` : item.label).join('、')}`}
              </div>}
              {isDesktop && <RuntimeStatus />}
              <div className="main-content">
                {page === 'hunt' && <HuntPage />}
                {page === 'tid' && <TidPage />}
                {page === 'static' && <StaticPage />}
                {page === 'capture' && <CapturePage />}
                {page === 'iv' && <IvPage />}
                {(scriptVisited || page === 'script') && <div style={{ height: '100%' }} hidden={page !== 'script'}><ScriptPage /></div>}
                {page === 'ocr' && <OcrPage />}
                {page === 'label' && <LabelPage />}
                {page === 'records' && <RecordsPage />}
              </div>
            </div>
          </main>
        </div>
        {docked && (
          <div className="mon-wrap">
            {!canvasBusy && <MonResizer onDrag={mon.set} onReset={mon.reset} width={mon.width} min={mon.min} max={mon.max} />}
            <Monitor onPreview={openPreview} logOnly={canvasBusy} onCollapse={() => toggleMonitor(false)} />
          </div>
        )}
        {wide && !monitorOpen && (
          <button className="mon-tab" onClick={() => toggleMonitor(true)} title="展开监看栏（画面与日志）" data-testid="mon-expand">
            <I.video s={15} />
            <span>画面与日志</span>
          </button>
        )}
        {drawer && (
          <>
            <div className="drawer-mask" onClick={() => { if (framing) cancelEyeCanvas(); setUi({ videoOpen: false }); }} />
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

/** 独立透明置顶虚拟手柄窗口（100×100 Joy-Con 状态浮窗） */
function PadOverlayWindow() {
  const connected = useStore((s) => s.devices.easycon.status === 'connected');
  const output = useStore((s) => s.controllerOutput);
  const keyboard = useStore((s) => s.controllerKeyboard);
  const occupied = useStore(controllerOccupied);
  const active = keyboard?.enabled === true && !occupied;

  const drag = useRef<{ id: string; pointerId: number; button: number; x: number; y: number; sentX: number; sentY: number; moved: boolean } | null>(null);
  const movement = useRef<{ dx: number; dy: number; id: string } | null>(null);
  const raf = useRef<number | null>(null);
  const middlePressed = useRef(false);

  const flushMove = () => {
    if (raf.current !== null) cancelAnimationFrame(raf.current);
    raf.current = null;
    const pending = movement.current;
    movement.current = null;
    const current = drag.current;
    if (!pending || current?.id !== pending.id) return;
    if (pending.dx === current.sentX && pending.dy === current.sentY) return;
    current.sentX = pending.dx;
    current.sentY = pending.dy;
    void api().request('pad.move', { dx: pending.dx, dy: pending.dy, dragId: pending.id }).catch(() => {});
  };

  const cancelDrag = () => {
    middlePressed.current = false;
    drag.current = null;
    movement.current = null;
    if (raf.current !== null) cancelAnimationFrame(raf.current);
    raf.current = null;
  };

  useEffect(() => {
    document.documentElement.classList.add('pad-window-root');
    const prevBodyBg = document.body.style.background;
    document.body.style.background = 'transparent';
    window.addEventListener('blur', cancelDrag);
    return () => {
      document.documentElement.classList.remove('pad-window-root');
      document.body.style.background = prevBodyBg;
      window.removeEventListener('blur', cancelDrag);
      cancelDrag();
    };
  }, []);

  const onPointerDown = (event: React.PointerEvent<HTMLElement>) => {
    if (event.button !== 0 && event.button !== 2) return;
    event.preventDefault();
    cancelDrag();
    drag.current = {
      id: `${Date.now()}-${Math.random().toString(36).slice(2)}`,
      pointerId: event.pointerId,
      button: event.button,
      x: event.screenX,
      y: event.screenY,
      sentX: 0,
      sentY: 0,
      moved: false,
    };
    event.currentTarget.setPointerCapture(event.pointerId);
  };

  const onPointerMove = (event: React.PointerEvent<HTMLElement>) => {
    const current = drag.current;
    if (!current || event.pointerId !== current.pointerId) return;
    if (!(event.buttons & (current.button === 0 ? 1 : 2))) { cancelDrag(); return; }
    const dx = event.screenX - current.x;
    const dy = event.screenY - current.y;
    if (!current.moved && Math.hypot(dx, dy) < 4) return;
    current.moved = true;
    movement.current = { dx, dy, id: current.id };
    if (raf.current === null) raf.current = requestAnimationFrame(flushMove);
  };

  const onPointerUp = (event: React.PointerEvent<HTMLElement>) => {
    const current = drag.current;
    if (!current || event.pointerId !== current.pointerId || event.button !== current.button) return;
    const dx = event.screenX - current.x;
    const dy = event.screenY - current.y;
    if (current.moved || Math.hypot(dx, dy) >= 4) {
      current.moved = true;
      movement.current = { dx, dy, id: current.id };
    }
    flushMove();
    drag.current = null;
    if (event.currentTarget.hasPointerCapture(event.pointerId)) {
      event.currentTarget.releasePointerCapture(event.pointerId);
    }
    if (!current.moved) {
      if (current.button === 0) {
        if (connected && !occupied && keyboard?.available) {
          void api().request('controller.toggleKeyboard', {}).catch(() => {});
        }
      } else if (current.button === 2) {
        void api().request('pad.resetPosition', {}).catch(() => {});
      }
    }
  };

  return (
    <main
      className={`pad-overlay-host ${active ? 'active' : 'standby'}`}
      role="application"
      aria-label="虚拟手柄悬浮窗"
      data-testid="pad-overlay"
      data-active={active}
      data-occupied={occupied}
      title="左键：控制 / 待机；右键拖动，单击复位；中键或 Ctrl+Esc 关闭；Esc 切换控制 / 待机"
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
      onPointerUp={onPointerUp}
      onPointerCancel={cancelDrag}
      onLostPointerCapture={() => {
        // pointerup 已清空拖拽。异常丢失捕获则取消宿主里的旧拖动和手柄输入。
        if (drag.current) cancelTauriInput();
        cancelDrag();
      }}
      onMouseDown={(event) => {
        if (event.button === 1) {
          event.preventDefault();
          cancelDrag();
          middlePressed.current = true;
        }
      }}
      onMouseUp={(event) => {
        if (event.button === 1 && middlePressed.current) {
          event.preventDefault();
          cancelDrag();
          void api().request('controller.closeGamepad', {}).catch(() => {});
        }
      }}
      onContextMenu={(event) => event.preventDefault()}
    >
      <JoyConPad output={connected ? output : null} running={connected && occupied} active={active} />
    </main>
  );
}

/** 独立预览窗口：只显示画面与叠加信息，可置顶 */
function PreviewWindow() {
  const sample = useStore((s) => s.sample);
  const frame = useStore((s) => s.frame);
  const video = useStore((s) => s.devices.video);
  const o = useStore((s) => s.overlay);
  const live = useStore((s) => s.task?.status !== 'running' && s.captureLive?.active ? s.captureLive : null);
  const connected = useStore((s) => s.connected);
  const [preferences, setPreferences] = useState<PreviewPreferences | null>(null);
  const [saving, setSaving] = useState(false);
  const savingRef = useRef(false);
  useEffect(() => {
    if (!connected) return;
    let active = true;
    api().request('preview.prefs.get', {}).then((value) => {
      if (active) setPreferences(value);
    }).catch((error: unknown) => {
      if (active) toast(`无法读取预览偏好：${errorText(error)}`, 'error');
    });
    return () => { active = false; };
  }, [connected]);
  const togglePreference = async (key: keyof PreviewPreferences) => {
    if (!preferences || savingRef.current) return;
    savingRef.current = true;
    setSaving(true);
    try {
      setPreferences(await api().request('preview.prefs.set', { [key]: !preferences[key] }));
    } catch (error) {
      toast(`无法保存预览偏好：${errorText(error)}`, 'error');
    } finally {
      savingRef.current = false;
      setSaving(false);
    }
  };
  const sv = scoreView(o.matchScore, o.threshold, o.matchReason);
  const matchRects = [];
  if (preferences?.showOverlay) {
    if (o.matchRoi) matchRects.push({ id: 'roi', rect: o.matchRoi, color: '#4fd8c4', label: '眼睛 ROI', dashed: true });
    if (o.matchAt) matchRects.push({ id: 'match', rect: o.matchAt, color: sv.tone === 'good' ? '#63d68e' : '#ff6b6b', thin: true });
  }
  return (
    <div style={{ position: 'fixed', inset: 0 }}>
      <VideoStage frame={frame} streamUrl={video.status === 'connected' ? video.previewUrl : undefined} sourceWidth={video.sourceWidth} sourceHeight={video.sourceHeight} rects={matchRects} interactive={false}>
        <div className="ovl tl"><span className="pill">Adv <b className="num">{live?.adv ?? o.adv ?? '—'}</b></span></div>
        <div className="ovl tr"><span className="pill" title={sv.title}><span className={sv.cls}>{sv.text}</span> / {o.threshold !== undefined ? o.threshold.toFixed(2) : '—'}</span> {sample && !isDesktop && <span className="sample-badge" style={{ height: 20 }}>样例数据</span>}</div>
      </VideoStage>
      <div className="preview-controls row wrap">
        <button className="btn sm" disabled={!preferences || saving} aria-pressed={preferences?.alwaysOnTop ?? false} onClick={() => void togglePreference('alwaysOnTop')}>置顶</button>
        <button className="btn sm" disabled={!preferences || saving} aria-pressed={preferences?.showOverlay ?? false} onClick={() => void togglePreference('showOverlay')}>显示识别框</button>
      </div>
      {isDesktop && <div style={{ position: 'absolute', top: 32, left: 0, right: 0 }}><RuntimeStatus /></div>}
      <div className="toasts" aria-live="polite"><PreviewToasts /></div>
    </div>
  );
}

// ───────────── 监看栏宽度：按窗口给默认值，拖动后记在本机 ─────────────
function PreviewToasts() {
  return useStore((state) => state.toasts).map((toast) => <div key={toast.id} className={'toast ' + toast.tone}>{toast.text}</div>);
}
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
  const saved = useStore((s) => s.preferences?.monitorWidth);
  const [draft, setDraft] = useState<number | null>(null);
  const save = useRef<number | undefined>(undefined);
  useEffect(() => () => window.clearTimeout(save.current), []);
  const [, setTick] = useState(0);
  useEffect(() => {
    const h = () => setTick((t) => t + 1);
    window.addEventListener('resize', h);
    return () => window.removeEventListener('resize', h);
  }, []);
  const b = monBounds();
  const width = Math.round(Math.min(b.max, Math.max(b.min, draft ?? saved ?? b.def)));
  return {
    width,
    min: b.min,
    max: b.max,
    set: (w: number) => {
      const v = Math.round(Math.min(b.max, Math.max(b.min, w)));
      setDraft(v);
      window.clearTimeout(save.current);
      save.current = window.setTimeout(() => { void savePreferences({ monitorWidth: v }).finally(() => setDraft((current) => current === v ? null : current)); }, 150);
    },
    reset: () => {
      window.clearTimeout(save.current);
      setDraft(b.def);
      void savePreferences({ monitorWidth: null }).finally(() => setDraft((current) => current === b.def ? null : current));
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
