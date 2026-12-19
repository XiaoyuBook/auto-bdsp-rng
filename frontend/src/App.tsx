import { useEffect, useLayoutEffect, useMemo, useRef, useState, type MutableRefObject, type RefObject } from 'react';
import { api, cancelEyeCanvas, connectBackend, controllerOccupied, savePreferences, getState, refreshCaptureState, setState, setUi, syncControllerKeyboard, usePreviewFrame, useStore, shallow, toast } from './store';
type SampleBackend = import('./sample/backend').SampleBackend;
type SceneId = import('./sample/backend').SceneId;
import { createDesktopBackend, isTauri, cancelTauriInput } from './desktop/backend';
import { usePadGestures } from './lib/pad-gestures';
import { mainPreviewSurface, useTauriPreview } from './desktop/live-preview';
import { CommandPalette, GuideModal, KeymapModal, Monitor, Rail, ScaleModal, TopBar, UpdateModal, VirtualPad } from './ui/Shell';
import { JoyConPad } from './ui/JoyConPad';
import { LogModal } from './ui/FullLogModal';
import { SavesModal } from './ui/Saves';
import { buildEyeOverlayRects, scoreView } from './ui/MatchScore';
import { I } from './ui/icons';
import { ControllerNeutralInfo } from './ui/run';
import { HuntPage } from './pages/Hunt';
import { TidPage } from './pages/Tid';
import { StaticPage } from './pages/Static';
import { RecordsPage } from './pages/Records';
import { CapturePage, OcrPage, ScriptPage } from './pages/Tools';
import { LabelPage } from './pages/LabelEditor';
import { IvPage } from './pages/IvTool';
import { FrlgPage } from './pages/Frlg';
import { Modal, useMedia } from './ui/common';
import { VideoStage } from './ui/VideoStage';
import type { PreviewPreferences } from './contract/types';
import { errorText } from './lib/frames';
import { clampMonitorWidth, createZoomCoalescer, monitorWidthBounds, type ZoomShortcutKey } from './lib/workspace-layout';

const desktopBackend = createDesktopBackend();
function openPreview() {
  if (desktopBackend) {
    desktopBackend.openPreview().catch((error: unknown) =>
      toast(`无法打开独立预览：${error instanceof Error ? error.message : String(error)}`, 'error'),
    );
  } else {
    window.open(location.href.split('#')[0] + '#/preview', 'preview', 'width=800,height=480');
  }
}

export function App() {
  const [booted, setBooted] = useState(false);
  // 场景切换先卸载旧页面和后端，新页面从独立快照启动，不继承上一任务的终态。
  const [selected, setSelected] = useState<{ id: SceneId }>();
  const [preferencesLoaded, setPreferencesLoaded] = useState(false);
  const snapshotVersion = useStore((s) => s.connected && !s.sample ? s.version : '');
  const readinessSent = useRef(false);
  const preview = location.hash === '#/preview';
  const padOverlay = location.hash === '#/pad';
  const secondary = preview || padOverlay;
  useEffect(() => {
    let active = true;
    let unsubscribe: (() => void) | undefined;
    if (desktopBackend) {
      if (!secondary) setState((s) => ({ nav: { page: s.ui.game === 'frlg' ? 'frlg' : 'static', seq: 0 } }));
      try {
        unsubscribe = connectBackend(desktopBackend, { mainTauriWindow: !secondary && isTauri });
      } catch (error) {
        setState(() => ({ runtimeError: error instanceof Error ? error.message : String(error) }));
      }
      setBooted(true);
      return () => { active = false; unsubscribe?.(); };
    }
    if (!import.meta.env.DEV) {
      // 生产浏览器没有桌面 IPC 时只显示入口空壳，不初始化开发样例后端。
      setBooted(true);
      return () => { active = false; };
    }
    let sample: SampleBackend | undefined;
    // 异步加载完成后才会建立样例订阅，清理函数必须覆盖这段竞态。
    void import('./sample/backend').then(({ SampleBackend }) => {
      if (!active) return;
      sample = new SampleBackend();
      (window as any).__backend = sample;
      (window as any).__store = { getState, setState };
      unsubscribe = connectBackend(sample);
      const params = new URLSearchParams(location.search);
      const scene = secondary ? 'setup' : selected?.id ?? ((params.get('scene') as SceneId) || 'setup');
      setState((s) => ({ nav: { page: s.ui.game === 'frlg' ? 'frlg' : 'hunt', seq: 0 } }));
      sample.boot(scene);
      if (!secondary) {
        const page = selected ? null : params.get('page');
        if (page) setState(() => ({ nav: { page: page as any, seq: 99 } }));
        else if (scene === 'tid' || scene === 'tidDone') setState(() => ({ nav: { page: 'tid', seq: 99 } }));
      }
      setBooted(true);
    }).catch((error: unknown) => {
      if (active) {
        setState(() => ({ runtimeError: error instanceof Error ? error.message : String(error) }));
        setBooted(true);
      }
    });
    return () => {
      active = false;
      unsubscribe?.();
      unsubscribe = undefined;
      sample?.dispose();
      // StrictMode 的旧清理只释放归自己所有的调试入口，保留后来挂载的新实例。
      if (sample && (window as any).__backend === sample) {
        delete (window as any).__backend;
        delete (window as any).__store;
      }
    };
  }, [secondary, selected]);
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
    if (!isTauri || secondary || !booted || !preferencesLoaded || !snapshotVersion || readinessSent.current) return;
    readinessSent.current = true;
    void api().request('app.rendererReady', { version: snapshotVersion }).catch(() => {});
  }, [booted, secondary, preferencesLoaded, snapshotVersion]);
  if (!booted) return null;
  if (padOverlay) return <PadOverlayWindow />;
  return preview ? <PreviewWindow /> : <Shell onScene={import.meta.env.DEV && !desktopBackend ? (id) => {
    setBooted(false);
    setSelected({ id: id as SceneId });
  } : undefined} />;
}

function RuntimeStatus() {
  const { connected, error } = useStore((s) => ({ connected: s.connected, error: s.runtimeError }), shallow);
  if (!isTauri || (connected && !error)) return null;
  return (
    <div className={`callout${error ? ' warn' : ''}`} role={error ? 'alert' : 'status'} style={{ margin: '12px 12px 0', flexShrink: 0 }}>
      <I.info s={15} />
      {error ? <span>运行时不可用：{error}</span> : <span>正在连接桌面服务…</span>}
    </div>
  );
}

function Shell({ onScene }: { onScene?: (id: string) => void }) {
  const activity = useStore((s) => s.activity);
  const connected = useStore((s) => s.connected);
  const deviceFault = useStore((s) => s.deviceFault);
  useEffect(() => {
    if (!connected) return;
    let active = true;
    refreshCaptureState(() => active).catch((error: unknown) => { if (active) toast(errorText(error), 'warn'); });
    return () => { active = false; };
  }, [connected]);
  const { page, modal, framing, videoOpen } = useStore((s) => ({ page: s.nav.page, modal: s.ui.modal, framing: s.framing, videoOpen: s.ui.videoOpen }), shallow);
  const wide = useMedia('(min-width: 1180px)');
  const collapsed = useStore((s) => s.preferences?.monitorCollapsed ?? false);
  const savedMonitorWidth = useStore((s) => s.preferences?.monitorWidth);
  const monitorOpen = wide ? (!collapsed || !!framing) : (videoOpen || !!framing);
  const toggleMonitor = (open: boolean) => {
    if (wide) void savePreferences({ monitorCollapsed: !open });
    else setUi({ videoOpen: open });
  };
  const bodyRef = useRef<HTMLDivElement>(null);
  const monWrapRef = useRef<HTMLDivElement>(null);
  const monOverrideRef = useRef(false);
  const [scriptVisited, setScriptVisited] = useState(false);
  useEffect(() => {
    if (page === 'script') setScriptVisited(true);
  }, [page]);
  // OCR / 搜图标签大画布占用时只保留一份同源画面：监看栏收成日志栏；眼睛框选直接在右侧监看栏视频区进行
  const surface = mainPreviewSurface(page, monitorOpen);
  const canvasBusy = surface === 'ocr' || surface === 'label';
  const docked = wide && monitorOpen;
  const drawer = !wide && monitorOpen && !canvasBusy;
  // 监看栏收起时，仅有 OCR / 搜图标签页仍显示实时画布。
  useTauriPreview(surface);

  // 仅在偏好变化且未处于本地拖动/待保存态时同步 CSS 变量，窗口尺寸变化由 CSS 自动计算。
  useLayoutEffect(() => {
    const body = bodyRef.current;
    if (!body || monOverrideRef.current) return;
    if (savedMonitorWidth != null) body.style.setProperty('--mon-w-target', `${savedMonitorWidth}px`);
    else body.style.removeProperty('--mon-w-target');
  }, [savedMonitorWidth, docked]);

  useEffect(() => {
    const zoom = createZoomCoalescer({
      getCurrent: () => getState().preferences?.zoomFactor,
      commit: (zoomFactor) => savePreferences({ zoomFactor }),
    });
    const k = (e: KeyboardEvent) => {
      if (!e.ctrlKey || e.altKey || e.metaKey) return;
      if (e.key !== '=' && e.key !== '+' && e.key !== '-' && e.key !== '0') return;
      e.preventDefault();
      zoom.step(e.key as ZoomShortcutKey);
    };
    document.addEventListener('keydown', k);
    return () => {
      zoom.dispose();
      document.removeEventListener('keydown', k);
    };
  }, []);

  return (
    <div className={'shell' + (isTauri ? ' tauri-shell' : '')}>
      <Rail onScene={onScene} onPreview={openPreview} />
      <TopBar onPreview={openPreview} monitorOpen={monitorOpen} onToggleMonitor={() => toggleMonitor(!monitorOpen)} />
      <div ref={bodyRef} className={'body' + (docked ? ' with-mon' : '') + (docked && canvasBusy ? ' canvas-busy' : '')}>
        <div className="main-wrap">
          <main className="main" id="main">
            <div className="main-layout">
              {activity.mode === 'shuttingDown' && <div className="callout" role="status" style={{ margin: '12px 12px 0', flexShrink: 0 }}>
                正在关闭程序{activity.blockers.length > 0 && `，等待${activity.blockers.map((item) => item.stage === 'saving' ? `${item.label}保存完成` : item.label).join('、')}`}
              </div>}
              {isTauri && <RuntimeStatus />}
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
                {page === 'frlg' && <FrlgPage />}
              </div>
            </div>
          </main>
        </div>
        {docked && (
          <div ref={monWrapRef} className="mon-wrap">
            <MonResizer bodyRef={bodyRef} monWrapRef={monWrapRef} overrideRef={monOverrideRef} savedWidth={savedMonitorWidth} canvasBusy={canvasBusy} />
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
      {modal === 'saves' && <SavesModal />}
      {deviceFault && <Modal title="设备故障，自动化已停止" onClose={() => setState(() => ({ deviceFault: null }))}>
        {/* SPEC-06: 保留网关故障及 HOME 清理原文，归中状态以回执为准。 */}
        <p role="alert" className="bad-t" style={{ whiteSpace: 'pre-wrap' }}>{deviceFault.detail}</p>
        <ControllerNeutralInfo receipt={deviceFault.controllerNeutral} />
      </Modal>}
      <VirtualPad />
      <CommandPalette />
      <div className="toasts" aria-live="polite"><Toasts /></div>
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
  useEffect(() => {
    document.documentElement.classList.add('pad-window-root');
    const prevBodyBg = document.body.style.background;
    document.body.style.background = 'transparent';
    return () => {
      document.documentElement.classList.remove('pad-window-root');
      document.body.style.background = prevBodyBg;
    };
  }, []);

  const running = useStore((s) => s.script.status === 'running' || s.task?.status === 'running');
  const gestures = usePadGestures({
    point: (event) => ({ x: event.screenX, y: event.screenY }),
    move: (dx, dy, dragId) => api().request('pad.move', { dx, dy, dragId }),
    reset: () => api().request('pad.resetPosition', {}),
    toggle: () => {
      const state = getState();
      if (state.devices.easycon.status === 'connected' && state.controllerKeyboard?.available && !controllerOccupied(state)) {
        void syncControllerKeyboard('toggle').catch(() => {});
      }
    },
    close: () => { void api().request('controller.closeGamepad', {}).catch(() => {}); },
    lostCapture: cancelTauriInput,
  });

  return (
    <main
      className={`pad-overlay-host ${active ? 'active' : 'standby'}`}
      role="application"
      aria-label="虚拟手柄悬浮窗"
      data-testid="pad-overlay"
      data-active={active}
      data-occupied={occupied}
      title={`${active ? '全局键盘控制已启用' : '键盘控制待机'}。左键切换，右键拖动或单击复位，中键关闭。控制时按 Esc 关闭。`}
      {...gestures}
    >
      <JoyConPad output={connected ? output : null} running={connected && running} active={active} />
    </main>
  );
}

/** 独立预览窗口：只显示画面与叠加信息，可置顶 */
function PreviewWindow() {
  useTauriPreview('preview');
  const sample = useStore((s) => s.sample);
  const record = useStore((s) => s.ui.record);
  const frame = usePreviewFrame();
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
  const showOverlay = preferences?.showOverlay ?? false;
  const matchRects = useMemo(() => {
    if (!showOverlay) return [];
    return buildEyeOverlayRects(o);
  }, [showOverlay, o.matchRoi, o.matchAt, o.matchScore, o.threshold, o.blinking]);
  return (
    <div style={{ position: 'fixed', inset: 0 }}>
      <VideoStage frame={frame} sourceWidth={video.sourceWidth} sourceHeight={video.sourceHeight} rects={matchRects} interactive={false}>
        <div className="ovl tl"><span className="pill">Adv <b className="num">{live?.adv ?? o.adv ?? '—'}</b></span></div>
        <div className="ovl tr"><span className="pill" title={sv.title}><span className={sv.cls}>{sv.text}</span> / {o.threshold !== undefined ? o.threshold.toFixed(2) : '—'}</span> {sample && !isTauri && !record && <span className="sample-badge" style={{ height: 20 }}>样例数据</span>}</div>
      </VideoStage>
      <div className="preview-controls row wrap">
        <button className="btn sm" disabled={!preferences || saving} aria-pressed={preferences?.alwaysOnTop ?? false} onClick={() => void togglePreference('alwaysOnTop')}>置顶</button>
        <button className="btn sm" disabled={!preferences || saving} aria-pressed={preferences?.showOverlay ?? false} onClick={() => void togglePreference('showOverlay')}>显示识别框</button>
      </div>
      {isTauri && <div style={{ position: 'absolute', top: 32, left: 0, right: 0 }}><RuntimeStatus /></div>}
      <div className="toasts" aria-live="polite"><Toasts /></div>
    </div>
  );
}

// ───────────── 通知与监看栏拖动（直接驱动 CSS 变量，避免拖动或缩放触发整页重渲染） ─────────────
function Toasts() {
  return useStore((state) => state.toasts).map((item) => <div key={item.id} className={'toast ' + item.tone}>{item.text}</div>);
}

function MonResizer({
  bodyRef,
  monWrapRef,
  overrideRef,
  savedWidth,
  canvasBusy = false,
}: {
  bodyRef: RefObject<HTMLDivElement>;
  monWrapRef: RefObject<HTMLDivElement>;
  overrideRef: MutableRefObject<boolean>;
  savedWidth: number | null | undefined;
  canvasBusy?: boolean;
}) {
  const resizerRef = useRef<HTMLDivElement>(null);
  const start = useRef<{ pointerId: number; x: number; w: number; min: number; max: number; last: number; moved: boolean } | null>(null);
  const pendingWidth = useRef<number | null>(null);
  const raf = useRef<number | null>(null);
  const saveTimer = useRef<number | undefined>(undefined);
  const editSeq = useRef(0);
  const localWidth = useRef<number | null>(null);
  const layoutOpts = useMemo(() => ({ canvasBusy }), [canvasBusy]);

  const syncAria = (width: number, min: number, max: number) => {
    const el = resizerRef.current;
    if (!el) return;
    el.setAttribute('aria-valuenow', String(width));
    el.setAttribute('aria-valuemin', String(min));
    el.setAttribute('aria-valuemax', String(max));
  };

  const applyCssWidth = (width: number | null, bounds = monitorWidthBounds(window.innerWidth, layoutOpts)) => {
    const body = bodyRef.current;
    if (body) {
      if (width != null) body.style.setProperty('--mon-w-target', `${width}px`);
      else body.style.removeProperty('--mon-w-target');
    }
    localWidth.current = width;
    syncAria(clampMonitorWidth(width, window.innerWidth, layoutOpts), bounds.min, bounds.max);
  };

  const commitWidth = (width: number | null) => {
    const seq = ++editSeq.current;
    overrideRef.current = true;
    void savePreferences({ monitorWidth: width }).then((ok) => {
      if (editSeq.current !== seq) return;
      overrideRef.current = false;
      localWidth.current = null;
      if (!ok) {
        const persisted = getState().preferences?.monitorWidth ?? null;
        applyCssWidth(persisted);
      }
    });
  };

  const flushFrame = () => {
    raf.current = null;
    const width = pendingWidth.current;
    pendingWidth.current = null;
    if (width == null) return;
    const cur = start.current;
    applyCssWidth(width, cur ? { min: cur.min, max: cur.max, def: width } : monitorWidthBounds(window.innerWidth, layoutOpts));
  };

  const finishDrag = (commit: boolean) => {
    const cur = start.current;
    if (!cur) return;
    start.current = null;
    if (raf.current !== null) {
      cancelAnimationFrame(raf.current);
      raf.current = null;
    }
    document.body.classList.remove('resizing');
    const el = resizerRef.current;
    if (el?.hasPointerCapture(cur.pointerId)) {
      el.releasePointerCapture(cur.pointerId);
    }
    if (pendingWidth.current != null && commit) {
      applyCssWidth(pendingWidth.current, { min: cur.min, max: cur.max, def: cur.last });
    }
    pendingWidth.current = null;
    if (commit && cur.moved) {
      commitWidth(cur.last);
    } else if (!cur.moved) {
      overrideRef.current = false;
    } else {
      // pointercancel 放弃本次拖动，恢复到已保存宽度。
      overrideRef.current = false;
      applyCssWidth(getState().preferences?.monitorWidth ?? null);
    }
  };

  useEffect(() => () => {
    if (raf.current !== null) cancelAnimationFrame(raf.current);
    window.clearTimeout(saveTimer.current);
    document.body.classList.remove('resizing');
    overrideRef.current = false;
  }, [overrideRef]);

  const initialBounds = monitorWidthBounds(window.innerWidth, layoutOpts);
  const initialWidth = clampMonitorWidth(savedWidth, window.innerWidth, layoutOpts);

  return (
    <div
      ref={resizerRef}
      className="mon-resizer"
      role="separator"
      aria-orientation="vertical"
      aria-label="调整监看栏宽度"
      aria-valuenow={initialWidth}
      aria-valuemin={initialBounds.min}
      aria-valuemax={initialBounds.max}
      tabIndex={0}
      title="拖动调整宽度，双击恢复默认"
      data-testid="mon-resizer"
      onFocus={() => {
        const bounds = monitorWidthBounds(window.innerWidth, layoutOpts);
        const shown = monWrapRef.current ? Math.round(monWrapRef.current.getBoundingClientRect().width) : clampMonitorWidth(localWidth.current ?? savedWidth, window.innerWidth, layoutOpts);
        syncAria(shown, bounds.min, bounds.max);
      }}
      onPointerDown={(e) => {
        if (e.button !== 0) return;
        window.clearTimeout(saveTimer.current);
        const bounds = monitorWidthBounds(window.innerWidth, layoutOpts);
        const currentWidth = monWrapRef.current
          ? Math.round(monWrapRef.current.getBoundingClientRect().width)
          : clampMonitorWidth(localWidth.current ?? savedWidth, window.innerWidth, layoutOpts);
        e.currentTarget.setPointerCapture(e.pointerId);
        overrideRef.current = true;
        start.current = { pointerId: e.pointerId, x: e.clientX, w: currentWidth, min: bounds.min, max: bounds.max, last: currentWidth, moved: false };
        document.body.classList.add('resizing');
      }}
      onPointerMove={(e) => {
        const cur = start.current;
        if (!cur || e.pointerId !== cur.pointerId) return;
        const next = Math.round(Math.min(cur.max, Math.max(cur.min, cur.w + (cur.x - e.clientX))));
        if (next === cur.last) return;
        cur.last = next;
        cur.moved = true;
        pendingWidth.current = next;
        if (raf.current === null) raf.current = requestAnimationFrame(flushFrame);
      }}
      onPointerUp={(e) => {
        if (start.current?.pointerId === e.pointerId) finishDrag(true);
      }}
      onPointerCancel={() => finishDrag(false)}
      onLostPointerCapture={() => {
        if (start.current) finishDrag(true);
      }}
      onDoubleClick={() => {
        window.clearTimeout(saveTimer.current);
        applyCssWidth(null);
        commitWidth(null);
      }}
      onKeyDown={(e) => {
        if (e.key !== 'ArrowLeft' && e.key !== 'ArrowRight') return;
        e.preventDefault();
        const bounds = monitorWidthBounds(window.innerWidth, layoutOpts);
        const current = localWidth.current ?? (monWrapRef.current ? Math.round(monWrapRef.current.getBoundingClientRect().width) : clampMonitorWidth(savedWidth, window.innerWidth, layoutOpts));
        const delta = (e.key === 'ArrowLeft' ? 1 : -1) * (e.shiftKey ? 40 : 10);
        const next = Math.round(Math.min(bounds.max, Math.max(bounds.min, current + delta)));
        overrideRef.current = true;
        applyCssWidth(next, bounds);
        window.clearTimeout(saveTimer.current);
        saveTimer.current = window.setTimeout(() => commitWidth(next), 150);
      }}
    />
  );
}
