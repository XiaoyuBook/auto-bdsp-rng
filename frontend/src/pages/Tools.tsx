import { useEffect, useMemo, useRef, useState } from 'react';
import type { OcrRegion, PreviewFrame, Rect, ScriptFile } from '../contract/types';
import { api, setUi, takeRecordedLines, toast, useStore, shallow } from '../store';
import { I, Spinner } from '../ui/icons';
import { Modal, NumInput, Seed, Seg } from '../ui/common';
import { VideoStage, type StageHandle } from '../ui/VideoStage';
import { STATS, spName } from '../data/game';
import { SeedConfigField, useSeedConfigs } from '../ui/SeedConfigEditor';
import { SearchSelect, natureOptions, speciesOptions } from '../ui/SearchSelect';
import { scoreView } from '../ui/MatchScore';
import { fmtInt, normSeed, rectText } from '../lib/format';
import { listScripts } from '../ui/ScriptPicker';
import { errorText, frameError, frameIdentity } from '../lib/frames';
import { isDesktop } from '../desktop/backend';

// ════════════════ 测种与校正 ════════════════
export function CapturePage() {
  const { capture, result, devices, overlay } = useStore((s) => ({ capture: s.capture, result: s.captureResult, devices: s.devices, overlay: s.overlay }), shallow);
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
  useEffect(() => {
    if (result?.ok && result.seed0 && result.seed1) {
      setS0(result.seed0);
      setS1(result.seed1);
    }
  }, [result]);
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
  return (
    <div className="page">
      <div className="page-h"><h1>测种与校正</h1><span className="sub">手动捕获 Seed、TID/SID 测种和校正当前位置。捕获的 Seed 可以用于定点数据查询。</span></div>
      {error && <div className="callout warn" role="alert" style={{ marginBottom: 12 }}>{error}</div>}
      {busyTask && <div className="callout warn" style={{ marginBottom: 12 }}><I.warn s={14} />自动任务正在使用视频源与伊机控，手动测种暂不可用。</div>}
      <div style={{ display: 'grid', gridTemplateColumns: 'repeat(auto-fit, minmax(300px, 1fr))', gap: 12 }}>
        <div className="card">
          <div className="card-h"><h3>捕获</h3></div>
          <div className="card-b col" style={{ gap: 12 }}>
            <SeedConfigField scope="capture.seed" label="Seed 配置" value={cfgId} onChange={setCfgId} testId="capture-config" />
            <div className="row" style={{ gap: 14 }}>
              <span className="dim">当前匹配</span>
              {(() => { const v = scoreView(overlay.matchScore, overlay.threshold, overlay.matchReason); return <b className={'num ' + v.cls} title={v.title} data-testid="capture-score">{v.text}</b>; })()}
              <span className="dim">阈值 {overlay.threshold !== undefined ? overlay.threshold.toFixed(2) : '—'}{overlay.matchConfigId ? ` · ${overlay.matchConfigId}` : ''}</span>
            </div>
            {capture ? (
              <div className="col" style={{ gap: 6 }}>
                <div className="row"><Spinner />{capture.mode === 'tid' ? 'TID/SID 测种' : capture.mode === 'correction' ? '校正' : '捕获 Seed'}：眨眼 <b className="num">{capture.done}/{capture.total}</b><span className="sp" /><button className="btn sm danger" disabled={pending} onClick={() => act(() => api().request('capture.stop', {}))}>停止</button></div>
                <div style={{ height: 6, borderRadius: 3, background: 'var(--bg-3)' }}><div style={{ width: `${capture.total ? Math.min(100, capture.done / capture.total * 100) : 0}%`, height: '100%', borderRadius: 3, background: 'var(--sig)', transition: 'width .1s' }} /></div>
              </div>
            ) : (
              <div className="row wrap">
                <button className="btn primary" disabled={startDisabled} onClick={() => act(() => api().request('capture.start', { configId: cfgId, mode: 'seed' }))} data-testid="capture-seed"><I.eye s={14} />捕获 Seed（40 次眨眼）</button>
                <button className="btn" title={tidConfig?.id} disabled={disabled || !tidConfig?.hasTemplate} onClick={() => tidConfig && act(() => api().request('capture.start', { configId: tidConfig.id, mode: 'tid' }))}>TID/SID 测种（64 次）</button>
                {noVideo && <button className="btn fix sm" onClick={() => setUi({ popover: 'video' })}>连接视频源</button>}
              </div>
            )}
            {result && !capture && (
              <div className={'callout ' + (result.ok ? '' : 'warn')}>
                {result.ok ? <I.check s={14} /> : <I.warn s={14} />}
                <div className="col" style={{ gap: 4 }}>
                  <span>{result.message}</span>
                  {result.seeds && <span className="mono" style={{ fontSize: 12 }}>Seed[0-3] {result.seeds.join(' ')}</span>}
                </div>
              </div>
            )}
          </div>
        </div>
        <div className="card">
          <div className="card-h"><h3>校正</h3><span className="dim" style={{ fontSize: 12 }}>普通 7 次 / 1 PK NPC 20 次，搜索 0 – 1 000 000 帧</span></div>
          <div className="card-b col" style={{ gap: 12 }}>
            <div className="field"><label>Seed0</label><input className="inp mono" value={seed0} onChange={(e) => setS0(e.target.value.toUpperCase())} placeholder="16 位十六进制" /></div>
            <div className="field"><label>Seed1</label><input className="inp mono" value={seed1} onChange={(e) => setS1(e.target.value.toUpperCase())} placeholder="16 位十六进制" /></div>
            <div className="field"><label>场景</label><Seg value={npc} onChange={setNpc} options={[{ v: 'normal', l: '普通' }, { v: 'onePkNpc', l: '1 PK NPC（noisy）' }]} /></div>
            <button className="btn" disabled={startDisabled || !validSeeds || !!capture} onClick={() => act(() => api().request('capture.correct', { configId: cfgId, seed0: normSeed(seed0), seed1: normSeed(seed1), maxAdv: 1_000_000, npcMode: npc }))}>开始校正</button>
            {result?.ok && result.adv !== undefined && <div className="callout"><I.check s={14} />当前 Adv <b className="num">{fmtInt(result.adv)}</b></div>}
            {seed0 && <div className="dim" style={{ fontSize: 12 }}>当前 Seed：<Seed v={seed0} label="Seed0" /> <Seed v={seed1} label="Seed1" /></div>}
          </div>
        </div>
      </div>
    </div>
  );
}

// ════════════════ 个体值计算 ════════════════
export function IvPage() {
  const [sp, setSp] = useState(493);
  const [lv, setLv] = useState(80);
  const [nat, setNat] = useState<string>('');
  const [stats, setStats] = useState([386, 268, 271, 289, 270, 280]);
  const [evs] = useState([0, 0, 0, 0, 0, 0]);
  const [res, setRes] = useState<Array<{ nature: string; ranges: Array<[number, number]> }> | null>(null);
  const [calculating, setCalculating] = useState(false);
  const [calcError, setCalcError] = useState('');
  const calc = async () => {
    setCalculating(true);
    setCalcError('');
    setRes(null);
    try {
      setRes(await api().request('iv.calc', { species: sp, level: lv, nature: nat || null, stats, evs }));
    } catch (error) {
      setCalcError(`计算失败：${error instanceof Error ? error.message : String(error)}`);
    } finally {
      setCalculating(false);
    }
  };
  const spOpts = useMemo(() => speciesOptions(), []);
  const natOpts = useMemo(() => natureOptions({ value: '', label: '未知性格', hint: '按全部倍率反算' }), []);
  return (
    <div className="page">
      <div className="page-h"><h1>个体值计算</h1><span className="sub">PokeFinder 公式。性格未知时按所有可能倍率反算。</span></div>
      <div className="card"><div className="card-b col" style={{ gap: 12 }}>
        <div className="fields">
          <div className="field" style={{ width: 210 }}><label>宝可梦</label><SearchSelect value={sp} options={spOpts} onChange={setSp} placeholder="名称片段或图鉴号" testId="iv-species" ariaLabel="宝可梦" /></div>
          <div className="field" style={{ width: 90 }}><label>等级</label><NumInput value={lv} min={1} max={100} onChange={setLv} /></div>
          <div className="field" style={{ width: 170 }}><label>性格</label><SearchSelect value={nat} options={natOpts} onChange={setNat} placeholder="性格片段" testId="iv-nature" ariaLabel="性格" /></div>
        </div>
        <div className="ivgrid">
          <span>能力值</span>
          {STATS.map((n, i) => <label key={n} className="col" style={{ gap: 2, fontSize: 11, color: 'var(--tx-3)' }}>{n}<NumInput value={stats[i]} min={1} max={999} onChange={(v) => setStats(stats.map((x, j) => (j === i ? v : x)))} /></label>)}
        </div>
        <div className="row"><button className="btn primary" disabled={calculating} onClick={calc}>{calculating && <Spinner />}计算</button></div>
        {calcError && <div className="callout warn" role="alert">{calcError}</div>}
        {res && (
          <div className="tbl-wrap"><table className="tbl"><thead><tr><th>性格</th>{STATS.map((n) => <th key={n} className="c">{n}</th>)}</tr></thead><tbody>
            {res.map((r) => <tr key={r.nature}><td>{r.nature}</td>{r.ranges.map(([a, b], i) => <td key={i} className="c num">{a === b ? <b className={a === 31 ? 'iv31' : ''}>{a}</b> : `${a}–${b}`}</td>)}</tr>)}
            {!res.length && <tr><td colSpan={7} className="dim">没有可能的个体值组合，请检查等级与能力值（{spName(sp)}）。</td></tr>}
          </tbody></table></div>
        )}
      </div></div>
    </div>
  );
}

// ════════════════ 脚本 ════════════════
export function ScriptPage() {
  const st = useStore((s) => s.script);
  const recSeq = useStore((s) => s.recordedSeq);
  const easycon = useStore((s) => s.devices.easycon);
  const video = useStore((s) => s.devices.video.status);
  const connected = useStore((s) => s.connected);
  const [files, setFiles] = useState<ScriptFile[]>([]);
  const [path, setPath] = useState(isDesktop ? '' : '我的/按住A连点.txt');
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
  const execLine = st.file === path && executing ? st.line : undefined;
  const needsVideo = /TesserDetect|\.IL|搜图|ImageDetect/i.test(text);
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
    if (!/\.(txt|rng|ecs)$/i.test(next) || next.split('/').some((part) => !part || part === '.' || part === '..' || /[<>:"|?*]/.test(part))) {
      setCreateError('请输入有效的相对脚本路径。');
      return;
    }
    setLoaded(false);
    setNewPath(next);
    setPath(next);
    setCreatePath(null);
  };
  const record = (action: 'start' | 'stop' | 'pause' | 'resume') => act('record', async () => {
    await api().request('scripts.record', { action });
    if (action === 'start' && isDesktop) setUi({ pad: true });
  });
  const canSave = loaded && dirty && !!path && !pending && !running && !stopping && recording === 'off';
  const canRun = loaded && !!path && !!text.trim() && !busy && easycon.status === 'connected' && (!needsVideo || video === 'connected');
  return (
    <div className="page wide" style={{ height: '100%', display: 'flex', flexDirection: 'column', paddingBottom: 12 }}
      onKeyDown={(e) => { if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 's') { e.preventDefault(); if (canSave) save(); } }}>
      <div className="page-h"><h1>脚本</h1><span className="sub">编辑并运行伊机控脚本。纯按键脚本只需要连接伊机控。</span></div>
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
            {loaded && <span className="tag">{needsVideo ? '需要视频源 + 伊机控' : '使用伊机控'}</span>}
            <span className="sp" />
            {recording === 'off' ? <button className="btn sm" disabled={busy || !loaded || easycon.status !== 'connected'} onClick={() => record('start')}><I.rec s={11} className="bad-t" />开始录制</button> : <>
              <span className="tag bad"><I.rec s={9} />{recording === 'on' ? '录制中' : '录制已暂停'}</span>
              <button className="btn sm" disabled={!!pending} onClick={() => record(recording === 'on' ? 'pause' : 'resume')}>{recording === 'on' ? '暂停录制' : '继续录制'}</button>
              <button className="btn sm" disabled={!!pending} onClick={() => record('stop')}>停止录制</button>
              {isDesktop && <button className="btn sm" onClick={() => setUi({ pad: true })}>打开虚拟手柄</button>}
            </>}
            <button className="btn sm" onClick={save} disabled={!canSave}><I.save s={13} />保存</button>
            {!executing && <button className="btn sm primary" disabled={!canRun} onClick={() => act('run', () => api().request('scripts.run', { path, text }))} data-testid="script-run"><I.play s={12} />运行</button>}
            {running && st.canPause !== false && <button className="btn sm" disabled={!!pending || st.status === 'pausing'} onClick={() => act('pause', () => api().request('scripts.pause', {}))}><I.pause s={12} />{st.status === 'pausing' ? '正在暂停…' : '暂停'}</button>}
            {paused && <button className="btn sm primary" disabled={!!pending || st.file !== path} onClick={() => act('resume', async () => {
              setResumeError('');
              const result = await api().request('scripts.resume', { text });
              if (!result.ok) setResumeError(result.reason ?? '无法继续运行');
            })}><I.play s={12} />继续运行</button>}
            {executing && <button className="btn sm danger" disabled={!!pending || stopping} onClick={() => act('stop', () => api().request('scripts.stop', {}))}><I.stop s={11} />{stopping ? '正在停止…' : '停止'}</button>}
            {easycon.status !== 'connected' && <button className="btn sm fix" onClick={() => setUi({ popover: 'easycon' })}>连接伊机控</button>}
            {needsVideo && video !== 'connected' && <button className="btn sm fix" onClick={() => setUi({ popover: 'video' })}>连接视频源</button>}
          </div>
          {running && st.canPause === false && <div className="callout"><I.info s={14} />当前脚本使用完整执行器，运行时可停止。</div>}
          {paused && <div className="callout"><I.info s={14} />已暂停{st.line ? `在第 ${st.line} 行` : ''}。可以编辑尚未执行的代码，再用当前草稿继续运行。游戏中的 RNG 会继续推进。</div>}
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
            {executing ? <>{st.line ? `第 ${st.line} 行 · ` : ''}{st.action}{st.waitLeftMs ? ` · 等待剩余 ${(st.waitLeftMs / 1000).toFixed(1)} 秒` : ''}{st.loop ? ` · 循环 ${st.loop.i}/${st.loop.n}` : ''}{st.caller ? ` · 调用自第 ${st.caller.line} 行` : ''}</> : st.action === '完成' ? '上次运行已完成' : loaded ? '就绪' : '选择脚本后编辑'}
            <span className="sp" /><kbd>Ctrl</kbd>+<kbd>S</kbd> 保存
          </div>
        </div>
      </div>
      {createPath !== null && <Modal title="新建脚本" onClose={() => setCreatePath(null)} footer={<button className="btn primary" onClick={createFile}>创建草稿</button>}>
        <div className="field">
          <label htmlFor="new-script-path">相对路径（.txt、.rng 或 .ecs）</label>
          <input id="new-script-path" className="inp" autoFocus value={createPath} onChange={(event) => setCreatePath(event.target.value)} onKeyDown={(event) => { if (event.key === 'Enter') createFile(); }} />
          {createError && <span className="warn-t" role="alert">{createError}</span>}
        </div>
      </Modal>}
    </div>
  );
}

// ════════════════ OCR ════════════════
export function OcrPage() {
  const frame = useStore((s) => s.frame);
  const connected = useStore((s) => s.connected);
  const video = useStore((s) => s.devices.video);
  const videoConnected = video.status === 'connected';
  const nav = useStore((s) => s.nav);
  const [regions, setRegions] = useState<OcrRegion[]>([]);
  const [sel, setSel] = useState('nature');
  const [group, setGroup] = useState<OcrRegion['group']>('pokemon');
  const [draft, setDraft] = useState<{ id: string; rect: Rect } | null>(null);
  const pin = useRef<Promise<void> | null>(null);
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
    if (region) {
      setSel(region.id);
      setGroup(region.group);
    }
  }, [nav.seq, regions.length]);

  const cur = regions.find((r) => r.id === sel);
  const list = regions.filter((r) => r.group === group);
  const hasArea = (r: Rect) => r.w > 0 && r.h > 0;
  const act = async (id: string, retry: string, run: () => Promise<void>) => {
    if (operation.current) return;
    operation.current = true;
    setBusy(id);
    setError('');
    try { await run(); }
    catch (err) { setError(frameError(err, retry)); }
    finally { operation.current = false; setBusy(null); }
  };
  const commit = (id: string, rect: Rect, origin: PreviewFrame) => {
    setDraft(null);
    return act(id, '请在当前画面重新框选。', async () => {
      await pin.current;
      await api().request('ocr.setRegion', { id, rect, ...frameIdentity(origin) });
      setRegions((rs) => rs.map((x) => x.id === id ? { ...x, rect, isDefault: false, lastResult: undefined } : x));
      setFailed((ids) => ids.filter((failedId) => failedId !== id));
    });
  };
  const test = (ids: string[]) => {
    const origin = stage.current?.displayedFrame();
    if (!origin) { setError('等待当前视频画面显示后再测试。'); return; }
    return act(ids.length === 1 ? ids[0] : '*', '请用当前画面重新测试。', async () => {
      if (ids.length > 1) await api().request('devices.pinFrame', frameIdentity(origin));
      for (const id of ids) {
        const r = await api().request('ocr.test', { id, ...frameIdentity(origin) });
        setRegions((rs) => rs.map((x) => x.id === id ? { ...x, lastResult: r.text } : x));
        setFailed((previous) => r.ok ? previous.filter((p) => p !== id) : previous.includes(id) ? previous : [...previous, id]);
      }
    });
  };
  const rects = list.filter((r) => r.id === sel || hasArea(r.rect)).map((r) => ({
    id: r.id, rect: draft?.id === r.id ? draft.rect : r.rect,
    color: r.id === sel ? '#4fd8c4' : 'rgba(132,189,255,0.6)',
    label: (hasArea(r.rect) || draft?.id === r.id) ? r.label : undefined,
    editable: r.id === sel && !busy, dashed: r.id !== sel,
  }));
  const testable = list.filter((r) => hasArea(r.rect)).map((r) => r.id);
  return (
    <div className="page wide" style={{ height: '100%', display: 'flex', flexDirection: 'column', paddingBottom: 12 }}>
      <div className="page-h"><h1>OCR 区域</h1><span className="sub">在画面上修改识别区域，松开后自动保存。</span><span className="sp" />
        <Seg value={group} onChange={(next) => { setGroup(next); setSel(regions.find((r) => r.group === next)?.id ?? ''); setDraft(null); }} options={[{ v: 'pokemon', l: '宝可梦信息' }, { v: 'shiny', l: '判闪计时' }, { v: 'tid', l: 'TID' }]} />
      </div>
      {error && <div className="callout warn" role="alert" style={{ marginBottom: 8 }}>{error}</div>}
      <div style={{ display: 'grid', gridTemplateColumns: 'minmax(0,1fr) 260px', gap: 12, flex: 1, minHeight: 0 }}>
        <div className="card" style={{ overflow: 'hidden', position: 'relative', minHeight: 220 }}>
          <VideoStage ref={stage} frame={frame} rects={rects} drawable
            onRectStart={(origin) => {
              const pending = api().request('devices.pinFrame', frameIdentity(origin));
              pin.current = pending;
              pending.catch(() => {}); // The save surfaces the error when the edit is committed.
            }}
            onRectCancel={(sourceLost) => {
              setDraft(null);
              if (sourceLost) setError('原始帧已过期。请在当前画面重新框选。');
            }}
            onRectChange={(id, rect, final, origin) => {
              if (final) commit(id, rect, origin);
              else if (!busy) setDraft({ id, rect });
            }} ariaLabel="OCR 框选画面" />
          {!frame && <div className="stage" style={{ position: 'absolute', inset: 0 }}><div className="no-video"><I.video s={24} /><span>{videoConnected ? '正在等待视频帧…' : '视频源未连接'}</span>{!videoConnected && <button className="btn sm" onClick={() => setUi({ popover: 'video' })}>连接视频源</button>}</div></div>}
          <div className="zoombar"><button className="btn ghost sm" onClick={() => stage.current?.fit()}><I.fit s={14} />全图</button>{cur && hasArea(cur.rect) && <button className="btn ghost sm" onClick={() => stage.current?.zoomTo(cur.rect, 0.4)}><I.target s={14} />选区</button>}</div>
        </div>
        <div className="card" style={{ display: 'flex', flexDirection: 'column', minHeight: 0 }}>
          <div className="card-h"><h3>区域</h3><span className="sp" />{group === 'pokemon' && <button className="btn xs" disabled={!frame || !!busy || !testable.length} onClick={() => test(testable)}>{busy === '*' && <Spinner s={11} />}测试全部</button>}</div>
          <div className="list" style={{ overflow: 'auto', padding: 6 }}>
            {list.map((r) => (
              <div key={r.id} className={'list-i ' + (r.id === sel ? 'on' : '')} onClick={() => { if (!busy) setSel(r.id); }} style={{ flexDirection: 'column', alignItems: 'stretch', gap: 3 }}>
                <div className="row"><b style={{ fontWeight: 500 }}>{r.label}</b>{r.isDefault && <span className="tag">默认</span>}<span className="sp" /><button className="btn ghost xs" disabled={!frame || !!busy || !hasArea(r.rect)} onClick={(e) => { e.stopPropagation(); test([r.id]); }}>{busy === r.id ? <Spinner s={11} /> : '识别'}</button></div>
                <div className="row dim" style={{ fontSize: 11.5 }}><span className="mono">{hasArea(r.rect) ? rectText(r.rect) : '未设置'}</span>{r.lastResult !== undefined && <><span className="sp" /><span className={failed.includes(r.id) ? 'warn-t' : 'good-t'}>{r.lastResult ? `「${r.lastResult}」` : '未识别到内容'}</span></>}</div>
              </div>
            ))}
          </div>
        </div>
      </div>
    </div>
  );
}
