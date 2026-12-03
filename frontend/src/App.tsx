import { useEffect, useState } from 'react';
import { connectBackend, getState, setState, setUi, useStore, shallow, toast } from './store';
import { SampleBackend, type SceneId } from './sample/backend';
import { CommandPalette, GuideModal, KeymapModal, LogModal, Monitor, Rail, ScaleModal, TopBar, UpdateModal, VirtualPad } from './ui/Shell';
import { FramingWorkspace } from './ui/Framing';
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
  // 宽屏：监视栏常驻（可手动关闭）；窄屏：抽屉
  const [pinned, setPinned] = useState(true);
  useEffect(() => {
    if (wide) setUi({ videoOpen: pinned });
  }, [wide]);
  useEffect(() => {
    if (wide) setPinned(videoOpen);
  }, [videoOpen]);
  const docked = wide && videoOpen && !framing;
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
      <div className={'body ' + (docked ? 'with-mon' : '')}>
        <main className="main" id="main">
          {page === 'hunt' && <HuntPage />}
          {page === 'tid' && <TidPage />}
          {page === 'static' && <StaticPage />}
          {page === 'capture' && <CapturePage />}
          {page === 'iv' && <IvPage />}
          {page === 'script' && <ScriptPage />}
          {page === 'ocr' && <OcrPage />}
          {page === 'records' && <RecordsPage />}
          {framing && <FramingWorkspace />}
        </main>
        {docked && <Monitor />}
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
  return (
    <div style={{ position: 'fixed', inset: 0 }}>
      <VideoStage frame={frame} rects={o.matchAt ? [{ id: 'm', rect: o.matchAt, color: '#63d68e', thin: true }] : []} interactive={false}>
        <div className="ovl tl"><span className="pill">Adv <b className="num">{o.adv}</b></span></div>
        <div className="ovl tr"><span className="pill">{o.matchScore?.toFixed(3)} / {o.threshold?.toFixed(2)}</span> <span className="sample-badge" style={{ height: 20 }}>样例数据</span></div>
      </VideoStage>
    </div>
  );
}
