import { useEffect, useRef, useState } from 'react';
import type { Commands, OcrRegion, PreviewFrame, Rect, ScriptFile } from '../contract/types';
import { isStarter } from '../data/game';
import { gameById } from '../data/games';
import { api, controllerOccupied, getState, navigate, openVirtualPad, setState, showRecordingPad, setUi, takeRecordedLines, toast, usePreviewFrame, useStore, shallow } from '../store';
import { I, Spinner } from '../ui/icons';
import { Modal, Seed, Seg } from '../ui/common';
import { VideoStage, type StageHandle } from '../ui/VideoStage';
import { SeedConfigField, useSeedConfigs } from '../ui/SeedConfigEditor';
import { scoreView } from '../ui/MatchScore';
import { fmtInt, normSeed, rectText } from '../lib/format';
import { listScripts } from '../ui/ScriptPicker';
import { errorText, frameError, frameIdentity } from '../lib/frames';
import { holdFrame } from '../lib/frame-edit';
import { isTauri } from '../desktop/backend';
import { PALETTE } from '../ui/palette';

// ════════════════ 测种与校正 ════════════════
export function CapturePage() {
  const { capture, result, accepted, recent, warning, live, devices, overlay } = useStore((s) => ({
    capture: s.capture, result: s.captureResult, accepted: s.acceptedCapture,
    recent: s.lastSuccessfulSeed, warning: s.captureWarning, live: s.captureLive, devices: s.devices, overlay: s.overlay,
  }), shallow);
  const task = useStore((s) => s.task);
  const cfgs = useSeedConfigs();
  const [cfgId, setCfgId] = useState('config_cave.json');
  const [pending, setPending] = useState(false);
  const [error, setError] = useState('');
  const act = async (run: () => Promise<void>) => {
    setPending(true);
    setError('');
    try { await run(); } catch (err) { setError(errorText(err)); } finally { setPending(false); }
  };
  const [seed0, setS0] = useState('');
  const [seed1, setS1] = useState('');
  const [npc, setNpc] = useState<'normal' | 'onePkNpc'>('normal');
  // SPEC-15: 共用回填值适用于手动校正；实时活帧继续使用独立测量锚点。
  const fillRecent = () => {
    if (recent) {
      setS0(recent.seed0);
      setS1(recent.seed1);
    }
  };
  const cfg = cfgs.find((c) => c.id === cfgId);
  useEffect(() => {
    if (!cfg && cfgs.length) setCfgId(cfgs.find((c) => c.kind === 'normal')?.id ?? cfgs[0].id);
  }, [cfg, cfgs]);
  // 校正场景默认跟随配置中的「1 PK NPC 校正」
  useEffect(() => {
    if (cfg) setNpc(cfg.onePkNpc ? 'onePkNpc' : 'normal');
  }, [cfg?.id, cfg?.onePkNpc]);
  const busyTask = task && task.status !== 'stopped';
  const noVideo = devices.video.status !== 'connected';
  const disabled = !!busyTask || noVideo || pending;
  const startDisabled = disabled || !cfg?.hasTemplate;
  const tidConfig = cfg?.kind === 'tid' ? cfg : cfgs.find((config) => config.kind === 'tid');
  const validSeeds = [seed0, seed1].every((seed) => /^(?:0x)?[0-9a-f]{1,16}$/i.test(seed.trim()));
  // 配置编辑器试测（test: true）在编辑器内自带进度条，不顶替页面上的手动按钮。
  const activeCapture = capture && !capture.test ? capture : null;
  const renderProgress = (c: NonNullable<typeof activeCapture>) => (
    <div className="col" style={{ gap: 6 }}>
      {/* SPEC-15：手动停止在 IPC 排队期间即使切到配置试测，也只允许停止手动捕获。 */}
      <div className="row"><Spinner />{c.mode === 'tid' ? 'TID/SID 测种' : c.mode === 'correction' ? '校正' : '捕获 Seed'}：眨眼 <b className="num">{c.done}/{c.total}</b><span className="sp" /><button className="btn sm danger" disabled={pending} onClick={() => act(() => api().request('capture.stop', { test: false }))}>停止</button></div>
      <div style={{ height: 6, borderRadius: 3, background: 'var(--bg-3)' }}><div style={{ width: `${c.total ? Math.min(100, c.done / c.total * 100) : 0}%`, height: '100%', borderRadius: 3, background: 'var(--sig)', transition: 'width calc(0.1s * var(--motion-scale))' }} /></div>
    </div>
  );
  const renderResult = (r: NonNullable<typeof result>) => (
    <div className={'callout ' + (r.ok ? '' : 'warn')}>
      {r.ok ? <I.check s={14} /> : <I.warn s={14} />}
      <div className="col" style={{ gap: 4 }}>
        <span>{r.message}</span>
        {r.seeds && <span className="mono" style={{ fontSize: 12 }}>Seed[0-3] {r.seeds.join(' ')}</span>}
      </div>
    </div>
  );
  return (
    <div className="page">
      <div className="page-h"><h1>测种与校正</h1><span className="sub">手动捕获 Seed、TID/SID 测种和校正当前位置。捕获的 Seed 可以用于定点数据查询。</span></div>
      {error && <div className="callout warn" role="alert" style={{ marginBottom: 12 }}>{error}</div>}
      {warning && !warning.test && <div className="callout warn" role="status" style={{ marginBottom: 12 }}>{warning.message}</div>}
      {busyTask && <div className="callout warn" style={{ marginBottom: 12 }}><I.warn s={14} />自动任务正在使用视频源与伊机控，手动测种暂不可用。</div>}
      <div className="capture-stack">
        <div className="card">
          <div className="card-h"><h3>捕获</h3></div>
          <div className="card-b col" style={{ gap: 12 }}>
            <SeedConfigField scope="capture.seed" label="Seed 配置" value={cfgId} onChange={setCfgId} testId="capture-config" />
            <div className="row" style={{ gap: 14 }}>
              <span className="dim">当前匹配</span>
              {(() => { const v = scoreView(overlay.matchScore, overlay.threshold, overlay.matchReason); return <b className={'num ' + v.cls} title={v.title} data-testid="capture-score">{v.text}</b>; })()}
              <span className="dim">阈值 {overlay.threshold !== undefined ? overlay.threshold.toFixed(2) : '—'}{overlay.matchConfigId ? ` · ${overlay.matchConfigId}` : ''}</span>
            </div>
            {activeCapture && activeCapture.mode !== 'correction' ? renderProgress(activeCapture) : (
              <div className="row wrap">
                <button className="btn primary" disabled={startDisabled || !!capture} onClick={() => act(() => api().request('capture.start', { configId: cfgId, mode: 'seed' }))} data-testid="capture-seed"><I.eye s={14} />捕获 Seed（40 次眨眼）</button>
                <button className="btn" title={tidConfig?.id} disabled={disabled || !tidConfig?.hasTemplate || !!capture} onClick={() => tidConfig && act(() => api().request('capture.start', { configId: tidConfig.id, mode: 'tid' }))}>TID/SID 测种（64 次）</button>
                {noVideo && <button className="btn fix sm" onClick={() => setUi({ popover: 'video' })}>连接视频源</button>}
              </div>
            )}
            {result && !activeCapture && result.mode !== 'correction' && renderResult(result)}
          </div>
        </div>
        <div className="card">
          <div className="card-h"><h3>校正</h3><span className="dim" style={{ fontSize: 12 }}>普通 7 次 / 1 PK NPC 20 次，搜索 0 – 1 000 000 帧</span></div>
          <div className="card-b col" style={{ gap: 12 }}>
            <div className="field"><label>Seed0</label><input className="inp mono" value={seed0} onChange={(e) => setS0(e.target.value.toUpperCase())} placeholder="16 位十六进制" /></div>
            <div className="field"><label>Seed1</label><input className="inp mono" value={seed1} onChange={(e) => setS1(e.target.value.toUpperCase())} placeholder="16 位十六进制" /></div>
            <div className="field"><label>场景</label><Seg value={npc} onChange={setNpc} options={[{ v: 'normal', l: '普通' }, { v: 'onePkNpc', l: '1 PK NPC（noisy）' }]} /></div>
            {/* SPEC-25: 无提示手动校正固定覆盖 0～1,000,000，范围由网关决定。 */}
            {activeCapture?.mode === 'correction' ? renderProgress(activeCapture) : (
              <div className="row wrap">
                <button className="btn" disabled={!recent || !!capture || pending} onClick={fillRecent}>回填最近成功 Seed</button>
                <button className="btn" disabled={startDisabled || !validSeeds || !!capture} onClick={() => act(() => api().request('capture.correct', { configId: cfgId, seed0: normSeed(seed0), seed1: normSeed(seed1), npcMode: npc }))}>开始校正</button>
              </div>
            )}
            {result && !activeCapture && result.mode === 'correction' && renderResult(result)}
            {seed0 && <div className="dim" style={{ fontSize: 12 }}>当前 Seed：<Seed v={seed0} label="Seed0" /> <Seed v={seed1} label="Seed1" /></div>}
          </div>
        </div>
        <div className="capture-status-grid">
          <div className="card">
            <div className="card-h"><h3>最近成功 Seed</h3></div>
            <div className="card-b col" style={{ gap: 8 }}>
              {recent ? <div className="row wrap"><Seed v={recent.seed0} label="Seed0" /><Seed v={recent.seed1} label="Seed1" /><span className="tag">{({ probe: '配置试测', manual: '手动测种', hunt: '自动定点', starter: '御三家托管', tid: '自动 TID' })[recent.source]}</span></div> : <span className="dim">暂无成功 Seed</span>}
            </div>
          </div>
          <div className="card">
            <div className="card-h"><h3>手动走表锚点</h3></div>
            <div className="card-b col" style={{ gap: 8 }}>
              {accepted ? <>
                <div className="row wrap"><b>Adv {fmtInt(accepted.adv)}</b><Seed v={accepted.seed0} label="Seed0" /><Seed v={accepted.seed1} label="Seed1" /></div>
                {accepted.mode === 'tid' && <button className="btn" onClick={() => navigate('tid', { view: 'id-table', seed0: accepted.seed0, seed1: accepted.seed1, adv: accepted.adv, measuredAt: accepted.measuredAt })}>打开 ID 表</button>}
              </> : <span className="dim">暂无成功结果</span>}
            </div>
          </div>
          <div className="card">
            <div className="card-h"><h3>实时活帧</h3><span className={'tag ' + (live?.active ? 'good' : '')}>{live?.active ? '推进中' : '已停止'}</span></div>
            <div className="card-b col" style={{ gap: 8 }}>
              {live && <div className="row wrap" data-testid="capture-live-values"><b>Adv {fmtInt(live.adv)}</b><Seed v={live.seed0} label="Seed0" /><Seed v={live.seed1} label="Seed1" /></div>}
              <button className="btn" disabled={pending || !!capture || !accepted || (!live?.active && disabled)} onClick={() => act(() => api().request(live?.active ? 'capture.liveStop' : 'capture.liveStart', {}))}>{live?.active ? '停止活帧' : '开启活帧'}</button>
            </div>
          </div>
        </div>
      </div>
    </div>
  );
}

// ════════════════ 脚本 ════════════════
export function ScriptPage() {
  const st = useStore((s) => s.script);
  const recSeq = useStore((s) => s.recordedSeq);
  const easycon = useStore((s) => s.devices.easycon);
  // 搜图标签页只在导航里有它的游戏（珍钻复刻）提供入口，火红叶绿不跳到别的游戏的页面。
  const hasLabels = useStore((s) => gameById(s.ui.game).nav.some((group) => group.items.some((item) => item.p === 'label')));
  // SPEC-LOCK/29：准备和收尾可能只有活动广播，倒计时也可能没有动作租约。
  // 占用期间禁用开始和继续录制，保留暂停、停止入口以结算已有按键。
  const recordBlocked = useStore((s) => controllerOccupied(s) || s.devices.easycon.status !== 'connected'
    || s.activity.blockers.some((b) => b.kind === 'prepare' || b.kind === 'run'));
  const connected = useStore((s) => s.connected);
  const [files, setFiles] = useState<ScriptFile[]>([]);
  const [path, setPath] = useState(isTauri ? '' : '我的/按住A连点.txt');
  const [text, setText] = useState('');
  const [saved, setSaved] = useState('');
  const [query, setQuery] = useState('');
  const [newPath, setNewPath] = useState<string | null>(null);
  const [createPath, setCreatePath] = useState<string | null>(null);
  const [createError, setCreateError] = useState('');
  const [loaded, setLoaded] = useState(false);
  const [pending, setPending] = useState('');
  const [error, setError] = useState('');
  const operation = useRef(false);
  const [resumeError, setResumeError] = useState('');

  useEffect(() => {
    if (!connected) return;
    let active = true;
    listScripts(true).then((list) => {
      if (!active) return;
      setFiles(list);
      setPath((current) => current || st.file || list[0]?.path || '我的/新脚本.txt');
    }).catch((err: unknown) => { if (active) setError(errorText(err)); });
    return () => { active = false; };
  }, [connected]);
  useEffect(() => {
    if (!connected || !path) return;
    let active = true;
    setError('');
    setText('');
    setSaved('');
    if (newPath === path) {
      setLoaded(true);
      return;
    }
    setLoaded(false);
    api().request('scripts.read', { path }).then((result) => {
      if (!active) return;
      const source = result.text.replace(/\r\n/g, '\n');
      setText(source);
      setSaved(source);
      setLoaded(true);
    }).catch((err: unknown) => { if (active) setError(errorText(err)); });
    return () => { active = false; };
  }, [connected, path, newPath]);
  useEffect(() => {
    if (!loaded) return;
    const lines = takeRecordedLines();
    if (lines.length) setText((current) => `${current ? current.replace(/\n*$/, '\n') : ''}${lines.join('\n')}\n`);
  }, [loaded, recSeq]);

  const lines = text.split('\n');
  const dirty = text !== saved || (newPath === path && !files.some((file) => file.path === path));
  const running = st.status === 'running' || st.status === 'pausing';
  const paused = st.status === 'paused';
  const stopping = st.status === 'stopping';
  const executing = running || paused || stopping;
  const recording = st.recording ?? 'off';
  const busy = executing || recording !== 'off' || !!pending;
  const sourceInEditor = !st.source || st.source === path;
  const execLine = st.file === path && executing ? (sourceInEditor ? st.line : st.caller?.source === path ? st.caller.line : undefined) : undefined;
  const location = st.line !== undefined ? `${st.source && st.source !== path ? `${st.source} · ` : ''}第 ${st.line} 行` : st.source;
  const callerLocation = st.caller ? `${st.caller.source ?? st.file ?? ''} 第 ${st.caller.line} 行`.trim() : undefined;
  const waitTime = st.waitLeftMs !== undefined ? `等待剩余 ${(st.waitLeftMs / 1000).toFixed(3).replace(/\.?0+$/, '')} 秒` : undefined;
  const shown = files.filter((file) => file.path.toLowerCase().includes(query.toLowerCase()));

  const act = async (action: string, run: () => Promise<void>) => {
    if (operation.current) return;
    operation.current = true;
    setPending(action);
    setError('');
    try { await run(); }
    catch (err) { setError(errorText(err)); }
    finally { operation.current = false; setPending(''); }
  };
  const save = () => act('save', async () => {
    await api().request('scripts.save', { path, text });
    setSaved(text);
    toast('已保存 ' + path, 'good');
    listScripts(true).then(setFiles).catch((err: unknown) => setError(errorText(err)));
  });
  const selectFile = (next: string) => {
    if (busy || next === path || (dirty && !confirm('放弃未保存的修改？'))) return;
    setLoaded(false);
    setNewPath(null);
    setPath(next);
  };
  const createFile = () => {
    if (busy) return;
    const next = (createPath ?? '').trim().replace(/\\/g, '/');
    if (files.some((file) => file.path.toLowerCase() === next.toLowerCase())) {
      setCreateError('已有同名脚本，请填写其他名称。');
      return;
    }
    if (!/\.(txt|rng|ecs|il)$/i.test(next) || next.split('/').some((part) => !part || part === '.' || part === '..' || /[<>:"|?*]/.test(part))) {
      setCreateError('请输入有效的相对脚本路径。');
      return;
    }
    setLoaded(false);
    setNewPath(next);
    setPath(next);
    setCreatePath(null);
  };
  const record = (action: 'start' | 'stop' | 'pause' | 'resume') => act('record', async () => {
    if (action === 'start' && isTauri) await showRecordingPad();
    await api().request('scripts.record', { action });
  });
  const canSave = loaded && dirty && !!path && !pending && !running && !stopping && recording === 'off';
  const canRun = loaded && !!path && !!text.trim() && !busy && easycon.status === 'connected';
  return (
    <div className="page wide" style={{ height: '100%', display: 'flex', flexDirection: 'column', paddingBottom: 12 }}
      onKeyDown={(e) => { if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 's') { e.preventDefault(); if (canSave) save(); } }}>
      <div className="page-h"><h1>脚本</h1><span className="sub">编辑并运行伊机控脚本。纯按键脚本只需要连接伊机控。</span><span className="sp" />{hasLabels && <button className="btn sm" data-testid="script-labels" onClick={() => navigate('label')} title="管理脚本中 @名称 引用的搜图标签（.IL）"><I.label s={14} />搜图标签</button>}</div>
      <div className="split" style={{ flex: 1, minHeight: 0, gridTemplateColumns: '220px minmax(0,1fr)' }}>
        <div className="card" style={{ display: 'flex', flexDirection: 'column', minHeight: 0 }}>
          <div className="row" style={{ padding: 8, borderBottom: '1px solid var(--line)' }}>
            <input className="inp sm grow" style={{ minWidth: 0 }} placeholder="搜索脚本" value={query} onChange={(e) => setQuery(e.target.value)} />
            <button className="btn icon sm" title="新建脚本" aria-label="新建脚本" disabled={busy} onClick={() => {
              if (dirty && !confirm('放弃未保存的修改？')) return;
              setCreateError('');
              setCreatePath('我的/新脚本.txt');
            }}><I.plus s={14} /></button>
          </div>
          <div className="list" style={{ overflow: 'auto', padding: 6 }}>
            {shown.map((file) => (
              <button key={file.path} type="button" className={'list-i script-file ' + (file.path === path ? 'on' : '')} disabled={busy} onClick={() => selectFile(file.path)}>
                <I.code s={14} className="dim" /><span className="ellipsis" style={{ fontSize: 12.5 }}>{file.path}</span>
              </button>
            ))}
            {!shown.length && <div className="empty">没有脚本</div>}
          </div>
        </div>
        <div className="col" style={{ minHeight: 0 }}>
          <div className="row wrap">
            <b className="mono">{path || '选择脚本'}</b>{dirty && <span className="tag link">未保存</span>}
            <span className="sp" />
            {recording === 'off' ? <button className="btn sm" disabled={busy || !loaded || recordBlocked} onClick={() => record('start')}><I.rec s={11} className="bad-t" />开始录制</button> : <>
              <span className="tag bad"><I.rec s={9} />{recording === 'on' ? '录制中' : '录制已暂停'}</span>
              <button className="btn sm" disabled={!!pending || (recording === 'paused' && recordBlocked)} onClick={() => record(recording === 'on' ? 'pause' : 'resume')}>{recording === 'on' ? '暂停录制' : '继续录制'}</button>
              <button className="btn sm" disabled={!!pending} onClick={() => record('stop')}>停止录制</button>
              {isTauri && <button className="btn sm" onClick={openVirtualPad}>打开虚拟手柄</button>}
            </>}
            <button className="btn sm" onClick={save} disabled={!canSave}><I.save s={13} />保存</button>
            {!executing && <button className="btn sm primary" disabled={!canRun} onClick={() => act('run', () => api().request('scripts.run', { path, text }))} data-testid="script-run"><I.play s={12} />运行</button>}
            {running && st.canPause === true && <button className="btn sm" disabled={!!pending || st.status === 'pausing'} onClick={() => act('pause', () => api().request('scripts.pause', {}))}><I.pause s={12} />{st.status === 'pausing' ? '正在暂停…' : '暂停'}</button>}
            {paused && <button className="btn sm primary" disabled={!!pending || st.file !== path} onClick={() => act('resume', async () => {
              setResumeError('');
              const result = await api().request('scripts.resume', { text });
              if (!result.ok) setResumeError(result.reason ?? '无法继续运行');
            })}><I.play s={12} />继续运行</button>}
            {executing && <button className="btn sm danger" disabled={!!pending || stopping} onClick={() => act('stop', () => api().request('scripts.stop', {}))}><I.stop s={11} />{stopping ? '正在停止…' : '停止'}</button>}
            {easycon.status !== 'connected' && <button className="btn sm fix" onClick={() => setUi({ popover: 'easycon' })}>连接伊机控</button>}
          </div>
          {running && st.canPause === false && <div className="callout"><I.info s={14} />当前脚本使用完整执行器，运行时可停止。</div>}
          {paused && <div className="callout" role="status"><I.info s={14} />
            已暂停{location ? ` · ${location}` : ''}{waitTime ? ` · ${waitTime}（已冻结）` : ''}。可以编辑尚未执行的代码，再用当前草稿继续运行。游戏中的 RNG 会继续推进。
          </div>}
          {(error || (paused && resumeError) || st.error) && <div className="callout warn" role="alert"><I.warn s={14} />{error || (paused && resumeError) || (st.error && `${st.error.file}${st.error.line ? `（第 ${st.error.line} 行）` : ''}：${st.error.message}`)}</div>}
          <div className="editor" style={{ flex: 1 }}>
            <div className="gutter">
              {lines.map((_, index) => <div key={index} className={execLine === index + 1 ? 'exec' : paused && execLine && index + 1 < execLine ? 'locked' : st.error?.file === path && st.error.line === index + 1 ? 'err' : ''}>{index + 1}</div>)}
            </div>
            <div className="code">
              {paused && execLine && <div className="lock-band" style={{ height: (execLine - 1) * 20 }} />}
              {execLine && <div className="hl-line" style={{ top: 8 + (execLine - 1) * 20 }} />}
              <textarea spellCheck={false} value={text} readOnly={!loaded || running || stopping || !!pending} onChange={(e) => setText(e.target.value)} style={{ height: lines.length * 20 + 16 }} data-testid="script-editor" aria-label="脚本编辑器" />
            </div>
          </div>
          <div className="row dim" style={{ fontSize: 12 }}>
            {executing ? [!paused && location, st.action, !paused && waitTime, st.loop && `循环 ${st.loop.i}${st.loop.n ? `/${st.loop.n}` : ''}`, callerLocation && `调用自 ${callerLocation}`].filter(Boolean).join(' · ') : st.action === '完成' ? '上次运行已完成' : loaded ? '就绪' : '选择脚本后编辑'}
            <span className="sp" /><kbd>Ctrl</kbd>+<kbd>S</kbd> 保存
          </div>
        </div>
      </div>
      {createPath !== null && <Modal title="新建脚本" onClose={() => setCreatePath(null)} footer={<button className="btn primary" onClick={createFile}>创建草稿</button>}>
        <div className="field">
          <label htmlFor="new-script-path">相对路径（.txt、.rng、.ecs 或 .IL）</label>
          <input id="new-script-path" className="inp" autoFocus value={createPath} onChange={(event) => setCreatePath(event.target.value)} onKeyDown={(event) => { if (event.key === 'Enter') createFile(); }} />
          {createError && <span className="warn-t" role="alert">{createError}</span>}
        </div>
      </Modal>}
    </div>
  );
}

// ════════════════ OCR ════════════════
export function OcrPage() {
  const frame = usePreviewFrame();
  const connected = useStore((s) => s.connected);
  const video = useStore((s) => s.devices.video);
  const videoConnected = video.status === 'connected';
  const controller = useStore((s) => s.devices.easycon.status);
  const [starterShiny, setStarterShiny] = useState<boolean | null>(null);
  const [calibration, setCalibration] = useState<Commands['ocr.calibrateShiny']['res'] | null>(null);
  const nav = useStore((s) => s.nav);
  const [regions, setRegions] = useState<OcrRegion[]>([]);
  const [sel, setSel] = useState('nature');
  const [group, setGroup] = useState<'pokemon' | 'shiny'>('pokemon');
  const [draft, setDraft] = useState<{ id: string; rect: Rect } | null>(null);
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState('');
  const [failed, setFailed] = useState<string[]>([]);
  const stage = useRef<StageHandle>(null);
  const operation = useRef(false);

  useEffect(() => {
    if (!connected) return;
    let active = true;
    api().request('ocr.regions', {}).then((list) => { if (active) setRegions(list); })
      .catch((err: unknown) => { if (active) setError(errorText(err)); });
    return () => { active = false; };
  }, [connected, videoConnected, video.sourceId, video.sourceWidth, video.sourceHeight]);
  useEffect(() => {
    const region = regions.find((item) => item.id === nav.params?.region);
    if (region?.group === 'pokemon' || region?.group === 'shiny') {
      setSel(region.id);
      setGroup(region.group);
    }
  }, [nav.seq, regions.length]);
  useEffect(() => {
    if (!connected || group !== 'shiny') return;
    let active = true;
    setStarterShiny(null);
    setCalibration(null);
    // SPEC-26: 打开校准时按已保存物种判断默认模式，迟到的配置不能覆盖手动选择。
    api().request('hunt.getConfig', {}).then(({ target }) => {
      if (active) setStarterShiny((current) => current ?? isStarter(target.species));
    }).catch((err: unknown) => {
      if (active) {
        setStarterShiny((current) => current ?? false);
        setError(errorText(err));
      }
    });
    return () => { active = false; };
  }, [connected, group]);

  const cur = regions.find((r) => r.id === sel);
  const list = regions.filter((r) => r.group === group);
  const hasArea = (r: Rect) => r.w > 0 && r.h > 0;
  const act = async (id: string, retry: string, run: () => Promise<void>, origin?: PreviewFrame) => {
    if (operation.current) return;
    // SPEC-26/27：首帧取实际画面，业务立即发出；取消和翻页仍由原 OCR 流程处理。
    const release = holdFrame(origin);
    operation.current = true;
    setBusy(id);
    setError('');
    try { await run(); }
    catch (err) { setError(frameError(err, retry)); }
    finally { release?.(); operation.current = false; setBusy(null); }
  };
  const commit = (id: string, rect: Rect, origin: PreviewFrame) => {
    setDraft(null);
    return act(id, '请在当前画面重新框选。', async () => {
      await api().request('ocr.setRegion', { id, rect, ...frameIdentity(origin) });
      setRegions((rs) => rs.map((x) => x.id === id ? { ...x, rect, isDefault: false, lastResult: undefined } : x));
      setFailed((ids) => ids.filter((failedId) => failedId !== id));
    }, origin);
  };
  const applyResults = (results: Record<string, { text: string; ok: boolean }>) => {
    setRegions((previous) => previous.map((region) => results[region.id] ? { ...region, lastResult: results[region.id].text } : region));
    setFailed((previous) => [...previous.filter((id) => !(id in results)), ...Object.keys(results).filter((id) => !results[id].ok)]);
  };
  const test = (id: string) => {
    const origin = stage.current?.displayedFrame();
    if (!origin) { setError('等待当前视频画面显示后再测试。'); return; }
    return act(id, '请用当前画面重新测试。', async () => {
      if (id === '*') {
        const { results } = await api().request('ocr.testAll', frameIdentity(origin));
        applyResults(results);
      } else {
        applyResults({ [id]: await api().request('ocr.test', { id, ...frameIdentity(origin) }) });
      }
    }, origin);
  };
  const reset = (id: string) => act(id, '请刷新后重试。', async () => {
    await api().request('ocr.resetRegion', { id });
    setRegions(await api().request('ocr.regions', {}));
    setFailed((previous) => previous.filter((item) => item !== id));
  });
  const calibrate = () => {
    const origin = stage.current?.displayedFrame();
    if (!origin) { setError('等待当前视频画面显示后再校准。'); return; }
    if (starterShiny === null) return;
    return act('shiny-interval', '请重新校准。', async () => {
      setCalibration(null);
      setCalibration(await api().request('ocr.calibrateShiny', { ...frameIdentity(origin), starter: starterShiny }));
    }, origin);
  };
  const applyCalibration = () => {
    if (!calibration) return;
    return act('shiny-apply', '请重新应用建议阈值。', async () => {
      // SPEC-26: 自定义御三家脚本读取普通阈值。按应用时的托管开关保存原精度秒数，校准关键词只用于识别。
      const draft = getState().huntDraft;
      // SPEC-26/9C：应用时只发送建议秒数，由网关在写入锁内选择字段，不能覆盖同时保存的配置。
      const saved = await api().request('hunt.saveConfig', { calibrationThresholdSec: calibration.suggestedThresholdSec });
      const key = saved.starterAuto ? 'starterShinyThresholdSec' : 'shinyThresholdSec';
      // SPEC-26/9C：再次应用同一数值也明确取代较早的阈值草稿。只更新应用时那份草稿，失败或迟到不能覆盖后续编辑。
      if (draft && getState().huntDraft === draft) {
        setState(() => ({ huntDraft: { ...draft, cfg: { ...draft.cfg, [key]: saved[key] } } }));
      }
      setCalibration(null);
      toast(saved.starterAuto ? '已更新御三家托管判闪阈值' : '已更新普通定点判闪阈值', 'good');
    });
  };
  const cancel = () => api().request('ocr.cancel', {}).catch((err: unknown) => setError(errorText(err)));
  const rects = list.filter((r) => r.id === sel || hasArea(r.rect)).map((r) => ({
    id: r.id, rect: draft?.id === r.id ? draft.rect : r.rect,
    color: r.id === sel ? PALETTE.sig : PALETTE.linkSoft,
    label: (hasArea(r.rect) || draft?.id === r.id) ? r.label : undefined,
    editable: r.id === sel && !busy, dashed: r.id !== sel,
  }));
  // SPEC-27: 默认框仅供参考。单独识别笔记不需要伊机控，只有已保存的能力框需要翻页。
  const savedRegions = list.filter((region) => !region.isDefault && hasArea(region.rect));
  const needsTurn = savedRegions.some(({ id }) => id !== 'nature' && id !== 'characteristic');
  const canTestAll = savedRegions.length > 0 && (!needsTurn || controller === 'connected');
  const testAllHint = !savedRegions.length ? '请先框选并保存至少 1 个区域' : needsTurn
    ? controller === 'connected' ? '从笔记页开始，翻页后识别已保存的能力框' : '自动翻到能力页需要连接伊机控'
    : '识别已保存的笔记框';
  return (
    <div className="page wide" style={{ height: '100%', display: 'flex', flexDirection: 'column', paddingBottom: 12 }}>
      <div className="page-h"><h1>OCR 区域</h1><span className="sub">在画面上修改识别区域，松开后自动保存。</span><span className="sp" />
        <Seg<'pokemon' | 'shiny'> value={group} onChange={(next) => { setGroup(next); setSel(regions.find((r) => r.group === next)?.id ?? ''); setDraft(null); }} options={[{ v: 'pokemon', l: '宝可梦信息' }, { v: 'shiny', l: '判闪计时' }]} />
      </div>
      {error && <div className="callout warn" role="alert" style={{ marginBottom: 8 }}>{error}</div>}
      <div className="ocr-workspace">
        <div className="card" style={{ overflow: 'hidden', position: 'relative', minHeight: 220 }}>
          <VideoStage ref={stage} frame={frame} sourceWidth={video.sourceWidth} sourceHeight={video.sourceHeight} rects={rects} drawable
            onRectCancel={(sourceLost) => {
              setDraft(null);
              if (sourceLost) setError('原始帧已过期。请在当前画面重新框选。');
            }}
            onRectChange={(id, rect, final, origin) => {
              if (final) return commit(id, rect, origin);
              else if (!busy) setDraft({ id, rect });
            }} ariaLabel="OCR 框选画面" />
          {!frame && <div className="stage" style={{ position: 'absolute', inset: 0 }}><div className="no-video"><I.video s={24} /><span>{videoConnected ? '正在等待视频帧…' : '视频源未连接'}</span>{!videoConnected && <button className="btn sm" onClick={() => setUi({ popover: 'video' })}>连接视频源</button>}</div></div>}
          <div className="zoombar"><button className="btn ghost sm" onClick={() => stage.current?.fit()}><I.fit s={14} />全图</button>{cur && hasArea(cur.rect) && <button className="btn ghost sm" onClick={() => stage.current?.zoomTo(cur.rect, 0.4)}><I.target s={14} />选区</button>}</div>
        </div>
        <div className="card" style={{ display: 'flex', flexDirection: 'column', minHeight: 0 }}>
          <div className="card-h row wrap"><h3>区域</h3><span className="sp" />
            {group === 'pokemon' && <button className="btn xs" disabled={!frame || !!busy || !canTestAll} title={testAllHint} onClick={() => test('*')}>{busy === '*' && <Spinner s={11} />}测试全部</button>}
            {group === 'shiny' && <button className="btn xs" disabled={!frame || !!busy || starterShiny === null} onClick={calibrate}>{busy === 'shiny-interval' && <Spinner s={11} />}校准闪光间隔</button>}
            {(busy === '*' || busy === 'shiny-interval') && <button className="btn xs danger" onClick={cancel}>取消识别</button>}
          </div>
          {group === 'shiny' && <label className="chk" style={{ padding: '8px 10px' }}><input type="checkbox" checked={starterShiny === true} disabled={!!busy} onChange={(event) => { setStarterShiny(event.target.checked); setCalibration(null); }} />校准御三家闪光间隔</label>}
          {group === 'shiny' && calibration && <div className="callout row wrap" role="status">
            <span>实测闪光间隔 {(calibration.intervalMs / 1000).toFixed(3)} 秒 · 建议判闪阈值 {calibration.suggestedThresholdSec.toFixed(3)} 秒</span>
            <span>应用时按定点页已保存的托管开关写入。上方勾选只改变识别关键词。</span>
            <button className="btn xs" disabled={!!busy} onClick={applyCalibration}>应用建议阈值</button>
          </div>}
          <div className="list" style={{ overflow: 'auto', padding: 6 }}>
            {list.map((r) => (
              <div key={r.id} className={'list-i ' + (r.id === sel ? 'on' : '')} onClick={() => { if (!busy) setSel(r.id); }} style={{ flexDirection: 'column', alignItems: 'stretch', gap: 3 }}>
                <div className="row wrap"><b style={{ fontWeight: 500 }}>{r.label}</b>{r.isDefault && <span className="tag">默认</span>}<span className="sp" /><button className="btn ghost xs" disabled={!!busy || r.isDefault} aria-label={`重置${r.label}`} onClick={(e) => { e.stopPropagation(); reset(r.id); }}>重置</button><button className="btn ghost xs" disabled={!frame || !!busy || !hasArea(r.rect)} onClick={(e) => { e.stopPropagation(); test(r.id); }}>{busy === r.id ? <Spinner s={11} /> : '识别'}</button></div>
                <div className="row dim" style={{ fontSize: 11.5 }}><span className="mono">{hasArea(r.rect) ? rectText(r.rect) : '未设置'}</span>{r.lastResult !== undefined && <><span className="sp" /><span className={failed.includes(r.id) ? 'warn-t' : 'good-t'}>{r.lastResult ? `「${r.lastResult}」` : '未识别到内容'}</span></>}</div>
              </div>
            ))}
          </div>
        </div>
      </div>
    </div>
  );
}
