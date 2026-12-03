import { useEffect, useMemo, useRef, useState } from 'react';
import type { OcrRegion, Rect, ScriptFile, SeedConfig } from '../contract/types';
import { api, openFraming, setUi, toast, useStore, shallow } from '../store';
import { I, Spinner } from '../ui/icons';
import { NumInput, Seed, Seg } from '../ui/common';
import { VideoStage, type StageHandle } from '../ui/VideoStage';
import { NATURES, SPECIES, STATS, spName } from '../data/game';
import { fmtInt, normSeed, rectText } from '../lib/format';
import { listScripts } from '../ui/ScriptPicker';

// ════════════════ 测种与校正 ════════════════
export function CapturePage() {
  const { capture, result, devices, overlay } = useStore((s) => ({ capture: s.capture, result: s.captureResult, devices: s.devices, overlay: s.overlay }), shallow);
  const task = useStore((s) => s.task);
  const [cfgs, setCfgs] = useState<SeedConfig[]>([]);
  const [cfgId, setCfgId] = useState('config_cave.json');
  const [seed0, setS0] = useState('');
  const [seed1, setS1] = useState('');
  const [npc, setNpc] = useState<'normal' | 'onePkNpc'>('normal');
  const framing = useStore((s) => s.framing);
  useEffect(() => {
    api().request('config.listSeed', {}).then(setCfgs);
  }, [framing]);
  useEffect(() => {
    if (result?.ok && result.seed0) {
      setS0(result.seed0);
      setS1(result.seed1!);
    }
  }, [result]);
  const cfg = cfgs.find((c) => c.id === cfgId);
  const busyTask = task && task.status !== 'stopped';
  const noVideo = devices.video.status !== 'connected';
  return (
    <div className="page">
      <div className="page-h"><h1>测种与校正</h1><span className="sub">手动捕获 Seed、TID/SID 测种和校正当前位置。结果可以直接用于定点数据或从校正开始的任务。</span></div>
      {busyTask && <div className="callout warn" style={{ marginBottom: 12 }}><I.warn s={14} />自动任务正在使用视频源与伊机控，手动测种暂不可用。</div>}
      <div style={{ display: 'grid', gridTemplateColumns: 'repeat(auto-fit, minmax(300px, 1fr))', gap: 12 }}>
        <div className="card">
          <div className="card-h"><h3>捕获</h3></div>
          <div className="card-b col" style={{ gap: 12 }}>
            <div className="field"><label>Seed 配置</label>
              <div className="row"><select className="sel grow" value={cfgId} onChange={(e) => setCfgId(e.target.value)}>{cfgs.map((c) => <option key={c.id} value={c.id}>{c.id}{c.kind === 'tid' ? '（TID）' : c.kind === 'starter' ? '（御三家）' : c.kind === 'transition' ? '（过场）' : ''}</option>)}</select>
                <button className="btn" onClick={() => openFraming(cfgId)}><I.crop s={14} />框选与测试</button></div>
              {cfg && <span className="hint">ROI {rectText(cfg.roi)} · 阈值 {cfg.threshold.toFixed(2)} · NPC {cfg.npc}</span>}
            </div>
            <div className="row" style={{ gap: 14 }}>
              <span className="dim">当前匹配</span>
              <b className={'num ' + ((overlay.matchScore ?? 0) >= (overlay.threshold ?? 1) ? 'good-t' : 'bad-t')}>{overlay.matchScore?.toFixed(3) ?? '—'}</b>
              <span className="dim">阈值 {overlay.threshold?.toFixed(2)}</span>
            </div>
            {capture ? (
              <div className="col" style={{ gap: 6 }}>
                <div className="row"><Spinner />{capture.mode === 'tid' ? 'TID/SID 测种' : capture.mode === 'correction' ? '校正' : '捕获 Seed'}：眨眼 <b className="num">{capture.done}/{capture.total}</b><span className="sp" /><button className="btn sm danger" onClick={() => api().request('capture.stop', {})}>停止</button></div>
                <div style={{ height: 6, borderRadius: 3, background: 'var(--bg-3)' }}><div style={{ width: `${(capture.done / capture.total) * 100}%`, height: '100%', borderRadius: 3, background: 'var(--sig)', transition: 'width .1s' }} /></div>
              </div>
            ) : (
              <div className="row wrap">
                <button className="btn primary" disabled={!!busyTask || noVideo} onClick={() => api().request('capture.start', { configId: cfgId, mode: 'seed' })} data-testid="capture-seed"><I.eye s={14} />捕获 Seed（40 次眨眼）</button>
                <button className="btn" disabled={!!busyTask || noVideo} onClick={() => api().request('capture.start', { configId: cfgId, mode: 'tid' })}>TID/SID 测种（64 次）</button>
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
          <div className="card-h"><h3>校正</h3><span className="dim" style={{ fontSize: 12 }}>采集 20 次玩家眨眼，搜索 0 – 1 000 000 帧</span></div>
          <div className="card-b col" style={{ gap: 12 }}>
            <div className="field"><label>Seed0</label><input className="inp mono" value={seed0} onChange={(e) => setS0(e.target.value.toUpperCase())} placeholder="16 位十六进制" /></div>
            <div className="field"><label>Seed1</label><input className="inp mono" value={seed1} onChange={(e) => setS1(e.target.value.toUpperCase())} placeholder="16 位十六进制" /></div>
            <div className="field"><label>场景</label><Seg value={npc} onChange={setNpc} options={[{ v: 'normal', l: '普通' }, { v: 'onePkNpc', l: '1 PK NPC（noisy）' }]} /></div>
            <button className="btn" disabled={!seed0 || !seed1 || !!capture || !!busyTask} onClick={() => api().request('capture.correct', { configId: cfgId, seed0: normSeed(seed0), seed1: normSeed(seed1), maxAdv: 1_000_000, npcMode: npc })}>开始校正</button>
            {result?.ok && result.adv !== undefined && result.adv > 0 && <div className="callout"><I.check s={14} />当前 Adv <b className="num">{fmtInt(result.adv)}</b></div>}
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
  const calc = async () => setRes(await api().request('iv.calc', { species: sp, level: lv, nature: nat || null, stats, evs }));
  return (
    <div className="page">
      <div className="page-h"><h1>个体值计算</h1><span className="sub">PokeFinder 公式。性格未知时按所有可能倍率反算。</span></div>
      <div className="card"><div className="card-b col" style={{ gap: 12 }}>
        <div className="row wrap" style={{ alignItems: 'flex-end' }}>
          <div className="field" style={{ width: 180 }}><label>宝可梦</label><select className="sel" value={sp} onChange={(e) => setSp(+e.target.value)}>{SPECIES.map((s) => <option key={s.id} value={s.id}>{s.name}</option>)}</select></div>
          <div className="field" style={{ width: 90 }}><label>等级</label><NumInput value={lv} min={1} max={100} onChange={setLv} /></div>
          <div className="field" style={{ width: 120 }}><label>性格</label><select className="sel" value={nat} onChange={(e) => setNat(e.target.value)}><option value="">未知</option>{NATURES.map((n) => <option key={n}>{n}</option>)}</select></div>
        </div>
        <div className="ivgrid">
          <span>能力值</span>
          {STATS.map((n, i) => <label key={n} className="col" style={{ gap: 2, fontSize: 11, color: 'var(--tx-3)' }}>{n}<NumInput value={stats[i]} min={1} max={999} onChange={(v) => setStats(stats.map((x, j) => (j === i ? v : x)))} /></label>)}
        </div>
        <div className="row"><button className="btn primary" onClick={calc}>计算</button></div>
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
  const recorded = useStore((s) => s.recorded);
  const easycon = useStore((s) => s.devices.easycon);
  const video = useStore((s) => s.devices.video.status);
  const [files, setFiles] = useState<ScriptFile[]>([]);
  const [path, setPath] = useState('我的/按住A连点.txt');
  const [text, setText] = useState('');
  const [saved, setSaved] = useState('');
  const [q, setQ] = useState('');
  const [resumeErr, setResumeErr] = useState<string | null>(null);
  const ta = useRef<HTMLTextAreaElement>(null);
  useEffect(() => {
    listScripts(true).then(setFiles);
  }, []);
  useEffect(() => {
    api().request('scripts.read', { path }).then((r) => {
      setText(r.text);
      setSaved(r.text);
    });
  }, [path]);
  useEffect(() => {
    if (recSeq && recorded.length) setText((t) => t.replace(/\n*$/, '\n') + recorded.join('\n') + '\n');
  }, [recSeq]);
  const lines = text.split('\n');
  const dirty = text !== saved;
  const running = st.status === 'running' || st.status === 'pausing';
  const paused = st.status === 'paused';
  const execLine = st.file === path && (running || paused) ? st.line : undefined;
  const needsVideo = /TesserDetect|\.IL|搜图/i.test(text);
  const needsPad = /^\s*(A|B|X|Y|L|R|ZL|ZR|UP|DOWN|LEFT|RIGHT|LS|RS|HOME|PLUS|MINUS)\b/im.test(text);
  const shown = files.filter((f) => !q || f.path.toLowerCase().includes(q.toLowerCase()));
  const save = async () => {
    await api().request('scripts.save', { path, text });
    setSaved(text);
    toast('已保存 ' + path, 'good');
  };
  return (
    <div className="page wide" style={{ height: '100%', display: 'flex', flexDirection: 'column', paddingBottom: 12 }}
      onKeyDown={(e) => { if (e.ctrlKey && e.key === 's') { e.preventDefault(); save(); } }}>
      <div className="page-h">
        <h1>脚本</h1>
        <span className="sub">编辑并运行伊机控脚本。纯按键脚本只需要连接伊机控。</span>
      </div>
      <div className="split" style={{ flex: 1, minHeight: 0, gridTemplateColumns: '220px minmax(0,1fr)' }}>
        <div className="card" style={{ display: 'flex', flexDirection: 'column', minHeight: 0 }}>
          <div style={{ padding: 8, borderBottom: '1px solid var(--line)' }}><input className="inp sm" style={{ width: '100%' }} placeholder="搜索脚本" value={q} onChange={(e) => setQ(e.target.value)} /></div>
          <div className="list" style={{ overflow: 'auto', padding: 6 }}>
            {shown.map((f) => (
              <div key={f.path} className={'list-i ' + (f.path === path ? 'on' : '')} onClick={() => { if (dirty && !confirm('放弃未保存的修改？')) return; setPath(f.path); }}>
                <I.code s={14} className="dim" /><span className="ellipsis" style={{ fontSize: 12.5 }}>{f.path}</span>
              </div>
            ))}
          </div>
        </div>
        <div className="col" style={{ minHeight: 0 }}>
          <div className="row wrap">
            <b className="mono">{path}</b>{dirty && <span className="tag link">未保存</span>}
            <span className="tag">{needsVideo ? '需要视频源 + 伊机控' : needsPad ? '只需要伊机控' : '无需设备'}</span>
            <span className="sp" />
            {st.recording === 'off' ? (
              <button className="btn sm" disabled={easycon.status !== 'connected' || running} onClick={() => api().request('scripts.record', { action: 'start' })}><I.rec s={11} className="bad-t" />开始录制</button>
            ) : (
              <>
                <span className="tag bad"><I.rec s={9} />{st.recording === 'on' ? '录制中' : '录制已暂停'}</span>
                <button className="btn sm" onClick={() => api().request('scripts.record', { action: st.recording === 'on' ? 'pause' : 'resume' })}>{st.recording === 'on' ? '暂停录制' : '继续录制'}</button>
                <button className="btn sm" onClick={() => api().request('scripts.record', { action: 'stop' })}>停止录制</button>
              </>
            )}
            <button className="btn sm" onClick={save} disabled={!dirty}><I.save s={13} />保存</button>
            {!running && !paused && (
              <button className="btn sm primary" disabled={easycon.status !== 'connected' || (needsVideo && video !== 'connected')} onClick={() => api().request('scripts.run', { path, text })} title={easycon.status !== 'connected' ? '先连接伊机控' : undefined} data-testid="script-run"><I.play s={12} />运行</button>
            )}
            {running && <button className="btn sm" onClick={() => api().request('scripts.pause', {})}><I.pause s={12} />暂停</button>}
            {paused && <button className="btn sm primary" onClick={async () => { const r = await api().request('scripts.resume', { text }); setResumeErr(r.ok ? null : r.reason ?? '无法继续'); }}><I.play s={12} />继续运行</button>}
            {(running || paused) && <button className="btn sm danger" onClick={() => api().request('scripts.stop', {})}><I.stop s={11} />停止</button>}
            {easycon.status !== 'connected' && <button className="btn sm fix" onClick={() => setUi({ popover: 'easycon' })}>连接伊机控</button>}
          </div>
          {paused && <div className="callout"><I.info s={14} />已暂停在第 {st.line} 行。可以修改第 {(st.line ?? 1) + 1} 行之后的代码，点「继续运行」直接使用当前草稿。暂停脚本不会暂停游戏或 RNG。</div>}
          {resumeErr && paused && <div className="callout warn"><I.warn s={14} />{resumeErr}</div>}
          <div className="editor" style={{ flex: 1 }}>
            <div className="gutter">
              {lines.map((_, i) => <div key={i} className={execLine === i + 1 ? 'exec' : paused && execLine && i + 1 < execLine ? 'locked' : st.error?.line === i + 1 ? 'err' : ''}>{i + 1}</div>)}
            </div>
            <div className="code">
              {paused && execLine && <div className="lock-band" style={{ height: (execLine - 1) * 20 }} />}
              {execLine && <div className="hl-line" style={{ top: 8 + (execLine - 1) * 20 }} />}
              <textarea ref={ta} spellCheck={false} value={text} onChange={(e) => setText(e.target.value)} style={{ height: lines.length * 20 + 16 }} data-testid="script-editor" />
            </div>
          </div>
          <div className="row dim" style={{ fontSize: 12 }}>
            {running || paused ? <>第 {st.line} 行 · {st.action}{st.waitLeftMs ? ` · 等待剩余 ${(st.waitLeftMs / 1000).toFixed(1)} 秒` : ''}{st.loop ? ` · 循环 ${st.loop.i}/${st.loop.n}` : ''}</> : st.action === '完成' ? '上次运行已完成' : '就绪'}
            <span className="sp" /><kbd>Ctrl</kbd>+<kbd>S</kbd> 保存
          </div>
        </div>
      </div>
    </div>
  );
}

// ════════════════ OCR ════════════════
export function OcrPage() {
  const frame = useStore((s) => s.frame);
  const nav = useStore((s) => s.nav);
  const [regions, setRegions] = useState<OcrRegion[]>([]);
  const [sel, setSel] = useState<string>('nature');
  const [group, setGroup] = useState<'pokemon' | 'shiny' | 'tid'>('pokemon');
  const [draft, setDraft] = useState<Rect | null>(null);
  const [testing, setTesting] = useState<string | null>(null);
  const stage = useRef<StageHandle>(null);
  useEffect(() => {
    api().request('ocr.regions', {}).then(setRegions);
  }, []);
  useEffect(() => {
    const r = nav.params?.region;
    if (r) {
      setSel(r);
      const g = regions.find((x) => x.id === r)?.group;
      if (g) setGroup(g);
    }
  }, [nav.seq, regions.length]);
  const cur = regions.find((r) => r.id === sel);
  const list = regions.filter((r) => r.group === group);
  const commit = async (r: Rect) => {
    await api().request('ocr.setRegion', { id: sel, rect: r });
    setRegions((rs) => rs.map((x) => (x.id === sel ? { ...x, rect: r, isDefault: false } : x)));
    setDraft(null);
  };
  const test = async (id: string) => {
    setTesting(id);
    const r = await api().request('ocr.test', { id });
    setRegions((rs) => rs.map((x) => (x.id === id ? { ...x, lastResult: r.text } : x)));
    setTesting(null);
  };
  const testAll = async () => {
    for (const r of list) await test(r.id);
  };
  const rects = useMemo(() => list.map((r) => ({ id: r.id, rect: r.id === sel && draft ? draft : r.rect, color: r.id === sel ? '#4fd8c4' : 'rgba(132,189,255,0.6)', label: r.label, editable: r.id === sel, dashed: r.id !== sel })), [list, sel, draft]);
  return (
    <div className="page wide" style={{ height: '100%', display: 'flex', flexDirection: 'column', paddingBottom: 12 }}>
      <div className="page-h"><h1>OCR 区域</h1><span className="sub">直接在画面上框选识别区域并测试。修改后自动保存。</span><span className="sp" />
        <Seg value={group} onChange={(g) => { setGroup(g); setSel(regions.find((r) => r.group === g)?.id ?? ''); }} options={[{ v: 'pokemon', l: '宝可梦信息' }, { v: 'shiny', l: '判闪计时' }, { v: 'tid', l: 'TID' }]} />
      </div>
      <div style={{ display: 'grid', gridTemplateColumns: 'minmax(0,1fr) 260px', gap: 12, flex: 1, minHeight: 0 }}>
        <div className="card" style={{ overflow: 'hidden', position: 'relative', minHeight: 220 }}>
          <VideoStage ref={stage} frame={frame} rects={rects} drawable onRectChange={(id, r, final) => (final ? commit(r) : setDraft(r))} ariaLabel="OCR 框选画面" />
          <div className="zoombar"><button className="btn ghost sm" onClick={() => stage.current?.fit()}><I.fit s={14} />全图</button>{cur && <button className="btn ghost sm" onClick={() => stage.current?.zoomTo(cur.rect, 0.4)}><I.target s={14} />选区</button>}</div>
        </div>
        <div className="card" style={{ display: 'flex', flexDirection: 'column', minHeight: 0 }}>
          <div className="card-h"><h3>区域</h3><span className="sp" />{group === 'pokemon' && <button className="btn xs" onClick={testAll}>测试全部</button>}</div>
          <div className="list" style={{ overflow: 'auto', padding: 6 }}>
            {list.map((r) => (
              <div key={r.id} className={'list-i ' + (r.id === sel ? 'on' : '')} onClick={() => setSel(r.id)} style={{ flexDirection: 'column', alignItems: 'stretch', gap: 3 }}>
                <div className="row"><b style={{ fontWeight: 500 }}>{r.label}</b>{r.isDefault && <span className="tag">默认</span>}<span className="sp" /><button className="btn ghost xs" onClick={(e) => { e.stopPropagation(); test(r.id); }}>{testing === r.id ? <Spinner s={11} /> : '识别'}</button></div>
                <div className="row dim" style={{ fontSize: 11.5 }}><span className="mono">{rectText(r.rect)}</span>{r.lastResult !== undefined && <><span className="sp" /><span className="good-t">「{r.lastResult}」</span></>}</div>
              </div>
            ))}
          </div>
          {group === 'shiny' && <div className="callout" style={{ margin: 8 }}><I.info s={14} />判闪计时区域需单独识别，或在定点任务中用闪光判定校准。</div>}
        </div>
      </div>
    </div>
  );
}
