import { scoreView } from './MatchScore';
import { useEffect, useMemo, useRef, useState } from 'react';
import type { LogEntry, LogSource } from '../contract/types';
import { api, etaNow, navigate, openLog, setUi, shallow, toast, useStore, getState, setState, type Page } from '../store';
import { I, Spinner } from './icons';
import { Popover, Seed, useNow, Modal, Seg } from './common';
import { VideoStage } from './VideoStage';
import { fmtClock, fmtDuration, fmtInt, copyText, downloadText, tid6 } from '../lib/format';
import { phaseLabel } from '../sample/backend';
import { spName } from '../data/game';

const SRC_LABEL: Record<LogSource, string> = { app: '应用', hunt: '定点', tid: 'TID', capture: '捕捉', ocr: 'OCR', easycon: '伊机控', script: '脚本' };

// ───────────────────────── 左侧导航 ─────────────────────────
const NAV: Array<{ g: string; items: Array<{ p: Page; l: string; ic: keyof typeof I }> }> = [
  { g: '自动任务', items: [{ p: 'hunt', l: '定点乱数', ic: 'hunt' }, { p: 'tid', l: 'TID 乱数', ic: 'tid' }] },
  { g: '单项工具', items: [
    { p: 'static', l: '定点数据', ic: 'table' },
    { p: 'capture', l: '测种与校正', ic: 'eye' },
    { p: 'iv', l: '个体值计算', ic: 'calc' },
    { p: 'script', l: '脚本', ic: 'code' },
    { p: 'ocr', l: 'OCR 区域', ic: 'ocr' },
  ] },
  { g: '记录', items: [{ p: 'records', l: '轮次记录', ic: 'history' }] },
];

export function Rail() {
  const page = useStore((s) => s.nav.page);
  const task = useStore((s) => (s.task ? { kind: s.task.kind, status: s.task.status, code: s.task.report?.code } : null), (a, b) => JSON.stringify(a) === JSON.stringify(b));
  const scriptBusy = useStore((s) => s.script.status === 'running' || s.script.status === 'paused');
  return (
    <nav className="rail" aria-label="主导航">
      {NAV.map((g) => (
        <div key={g.g} style={{ display: 'contents' }}>
          <h6>{g.g}</h6>
          {g.items.map((it) => {
            const Ic = I[it.ic];
            const live = task && ((it.p === 'hunt' && task.kind !== 'tid') || (it.p === 'tid' && task.kind === 'tid'));
            return (
              <button key={it.p} className={'nav ' + (page === it.p ? 'on' : '')} onClick={() => navigate(it.p)} title={it.l} data-nav={it.p}>
                <Ic s={17} />
                <span className="lbl-t">{it.l}</span>
                {live && <i className={'live ' + (task!.status === 'stopped' ? (task!.code === 'user' || task!.code === 'completed' ? 'stopped' : 'bad') : '')} />}
                {it.p === 'script' && scriptBusy && <i className="live" />}
              </button>
            );
          })}
        </div>
      ))}
      <div className="rail-foot">
        <div>键盘：<kbd>Ctrl</kbd>+<kbd>K</kbd> 跳转</div>
      </div>
    </nav>
  );
}

// ───────────────────────── 顶部 ─────────────────────────
export function TopBar({ onScene }: { onScene: (id: string) => void }) {
  const { sample, version, devices, popover, unseenWarn, notify, monitorOpen } = useStore(
    (s) => ({ sample: s.sample, version: s.version, devices: s.devices, popover: s.ui.popover, unseenWarn: s.unseenWarn, notify: s.notify, monitorOpen: s.ui.videoOpen }),
    shallow,
  );
  const vRef = useRef<HTMLButtonElement>(null);
  const eRef = useRef<HTMLButtonElement>(null);
  const nRef = useRef<HTMLButtonElement>(null);
  const hRef = useRef<HTMLButtonElement>(null);
  const sRef = useRef<HTMLButtonElement>(null);
  const close = () => setUi({ popover: null });
  const v = devices.video;
  const e = devices.easycon;
  const dot = (st: string) => (st === 'connected' ? 'ok' : st === 'connecting' ? 'busy' : st === 'error' ? 'bad' : '');
  return (
    <header className="top">
      <div className="brand">
        <img src="./icon.png" alt="" />
        <span className="t">珍钻复刻自动乱数</span>
        <small>{version.split('-')[0]}</small>
      </div>
      {sample && (
        <button ref={sRef} className="sample-badge" onClick={() => setUi({ popover: popover === 'sample' ? null : 'sample' })} title="当前为开发预览：所有数据来自本地样例与事件回放" data-testid="sample-badge">
          样例数据
        </button>
      )}
      <Popover open={popover === 'sample'} onClose={close} anchorRef={sRef} style={{ top: 44, left: 170, width: 320 }}>
        <div className="pop-h">开发预览 · 场景回放</div>
        <div className="menu">
          {[
            ['setup', '配置任务：缺一个撞闪脚本'],
            ['waiting', '定点：等待触发帧（第 4 轮）'],
            ['guard', '定点：反查保护停机'],
            ['starter', '御三家全自动：对话推进中'],
            ['tid', 'TID：等待取名触发帧'],
            ['tidDone', 'TID：取名脚本已执行'],
            ['fresh', '首次使用：设备未连接'],
          ].map(([id, l]) => (
            <button key={id} onClick={() => { close(); onScene(id); }} data-scene={id}>{l}</button>
          ))}
        </div>
        <div className="pop-b dim" style={{ fontSize: 11.5, borderTop: '1px solid var(--line)' }}>真实后端接入后此标记与菜单消失；业务结果以实际事件为准。</div>
      </Popover>

      <RunBeacon />
      <span className="sp" />

      <button ref={vRef} className={'chip ' + (v.status !== 'connected' ? 'alert' : '')} onClick={() => setUi({ popover: popover === 'video' ? null : 'video' })} data-testid="chip-video">
        <I.video s={15} />
        <span className="hide-sm">视频源</span>
        <span className={'dot ' + dot(v.status)} />
        <b className="hide-xs">{v.status === 'connected' ? `${v.sourceHeight}p` : v.status === 'connecting' ? '连接中' : '未连接'}</b>
      </button>
      <button ref={eRef} className={'chip ' + (e.status !== 'connected' ? 'alert' : '')} onClick={() => setUi({ popover: popover === 'easycon' ? null : 'easycon' })} data-testid="chip-easycon">
        <I.pad s={15} />
        <span className="hide-sm">伊机控</span>
        <span className={'dot ' + dot(e.status)} />
        <b className="hide-xs">{e.status === 'connected' ? e.port : e.status === 'connecting' ? '连接中' : '未连接'}</b>
      </button>
      <button className={'btn icon ' + (monitorOpen ? 'on' : 'ghost')} title="视频与日志（监视栏）" onClick={() => setUi({ videoOpen: !getState().ui.videoOpen })} data-testid="toggle-monitor">
        <I.layout s={16} />
      </button>
      <button ref={nRef} className="btn ghost icon" title="通知" onClick={() => setUi({ popover: popover === 'notify' ? null : 'notify' })} style={{ position: 'relative' }}>
        <I.bell s={16} />
        {notify.enabled && <span className="dot ok" style={{ position: 'absolute', top: 6, right: 6, width: 6, height: 6 }} />}
      </button>
      <button ref={hRef} className="btn ghost icon" title="帮助、日志与更新" onClick={() => setUi({ popover: popover === 'help' ? null : 'help' })} style={{ position: 'relative' }}>
        <I.help s={16} />
        {unseenWarn > 0 && <span className="tag warn" style={{ position: 'absolute', top: -2, right: -6, height: 16, padding: '0 5px', fontSize: 10 }}>{unseenWarn}</span>}
      </button>

      <Popover open={popover === 'video'} onClose={close} anchorRef={vRef} style={{ top: 44, right: 150, width: 340 }}>
        <VideoPanel />
      </Popover>
      <Popover open={popover === 'easycon'} onClose={close} anchorRef={eRef} style={{ top: 44, right: 100, width: 320 }}>
        <EasyConPanel />
      </Popover>
      <Popover open={popover === 'notify'} onClose={close} anchorRef={nRef} style={{ top: 44, right: 44, width: 320 }}>
        <NotifyPanel />
      </Popover>
      <Popover open={popover === 'help'} onClose={close} anchorRef={hRef} style={{ top: 44, right: 8, width: 260 }}>
        <HelpMenu />
      </Popover>
    </header>
  );
}

/** 顶部运行信标：任意页面都能看到本轮在等什么、还剩多久 */
function RunBeacon() {
  const task = useStore((s) => s.task);
  const now = useNow(200, !!task?.progress);
  if (!task) return null;
  const p = task.progress;
  const eta = etaNow(p, now);
  const pageOfTask = task.kind === 'tid' ? 'tid' : 'hunt';
  const total = p ? Math.max(1, p.triggerAdv - p.waitStartAdv) : 1;
  const done = p ? Math.min(1, Math.max(0, (p.currentAdv - p.waitStartAdv) / total)) : 0;
  const cls = task.status === 'stopping' ? 'stopping' : task.status === 'stopped' ? 'stopped' : '';
  const label = task.status === 'stopping' ? '正在停止…' : task.status === 'stopped' ? task.report?.title ?? '已停止' : `第 ${task.round} 轮 · ${task.phaseLabel}`;
  return (
    <button className={'beacon ' + cls} onClick={() => navigate(pageOfTask)} title="回到任务" data-testid="beacon">
      {task.status === 'running' ? <span className="dot sig" style={{ animation: 'blink 1.4s infinite' }} /> : task.status === 'stopping' ? <Spinner s={12} /> : <I.warn s={14} className="gold" />}
      <span className="ph-t">{task.kind === 'tid' ? 'TID' : task.kind === 'starter' ? '御三家' : '定点'} · {label}</span>
      {p && task.status === 'running' && <span className="cd mono">{fmtDuration(eta)}</span>}
      {task.status === 'running' && task.capture && task.phase === 'capture' && <span className="cd mono">{task.capture.done}/{task.capture.total}</span>}
      <I.chevron s={14} className="dim" />
      {p && <span className="bfill" style={{ width: `${done * 100}%` }} />}
    </button>
  );
}

function VideoPanel() {
  const d = useStore((s) => s.devices);
  const [dev, setDev] = useState(d.video.device ?? d.cameras[0] ?? '');
  const [apiSel, setApi] = useState<'mf' | 'dshow' | 'auto' | 'obs'>(d.video.api ?? 'mf');
  const v = d.video;
  return (
    <>
      <div className="pop-h"><I.video s={15} />视频源<span className="sp" /><span className={'tag ' + (v.status === 'connected' ? 'good' : '')}>{v.status === 'connected' ? '已连接' : v.status === 'connecting' ? '连接中' : '未连接'}</span></div>
      <div className="pop-b col" style={{ gap: 10 }}>
        {v.status === 'connected' && <div className="dim" style={{ fontSize: 12 }}>{v.device} · {v.sourceWidth}×{v.sourceHeight} · {v.fps}fps</div>}
        <div className="field"><label>采集设备</label>
          <select className="sel" value={dev} onChange={(e) => setDev(e.target.value)}>{(d.cameras.length ? d.cameras : ['USB3.0 HD Video Capture', 'OBS Virtual Camera']).map((c) => <option key={c}>{c}</option>)}</select>
        </div>
        <div className="field"><label>采集方式</label>
          <Seg value={apiSel} onChange={setApi} options={[{ v: 'mf', l: 'Media Foundation' }, { v: 'dshow', l: 'DirectShow' }, { v: 'auto', l: '自动' }]} />
          <span className="hint">优先 Media Foundation；设备不兼容时再试 DirectShow。</span>
        </div>
        <div className="row">
          {v.status === 'connected' ? (
            <button className="btn danger" onClick={() => api().request('devices.disconnectVideo', {})}>断开</button>
          ) : (
            <button className="btn primary" disabled={v.status === 'connecting'} onClick={() => api().request('devices.connectVideo', { device: dev || 'USB3.0 HD Video Capture', api: apiSel })}>{v.status === 'connecting' ? <Spinner /> : null}连接</button>
          )}
          <span className="sp" />
          <button className="btn ghost sm" onClick={() => { setUi({ popover: null }); window.open(location.href.split('#')[0] + '#/preview', 'preview', 'width=800,height=480'); }}>
            独立预览 <I.ext s={13} />
          </button>
        </div>
      </div>
    </>
  );
}

function EasyConPanel() {
  const d = useStore((s) => s.devices);
  const pad = useStore((s) => s.ui.pad);
  const rec = useStore((s) => s.script.recording);
  const [port, setPort] = useState(d.easycon.port ?? d.ports[0] ?? 'COM3');
  const e = d.easycon;
  return (
    <>
      <div className="pop-h"><I.pad s={15} />伊机控<span className="sp" /><span className={'tag ' + (e.status === 'connected' ? 'good' : '')}>{e.status === 'connected' ? '已连接' : e.status === 'connecting' ? '连接中' : '未连接'}</span></div>
      <div className="pop-b col" style={{ gap: 10 }}>
        <div className="row">
          <select className="sel grow" value={port} onChange={(ev) => setPort(ev.target.value)}>{(d.ports.length ? d.ports : ['COM3']).map((p) => <option key={p}>{p}</option>)}</select>
          {e.status === 'connected' ? (
            <button className="btn danger" onClick={() => api().request('devices.disconnectEasyCon', {})}>断开</button>
          ) : (
            <button className="btn primary" disabled={e.status === 'connecting'} onClick={() => api().request('devices.connectEasyCon', { port })}>{e.status === 'connecting' && <Spinner />}连接</button>
          )}
        </div>
        {e.busyBy && <div className="callout"><I.info s={14} />正在运行{e.busyBy === 'editor' ? '脚本页的脚本' : e.busyBy === 'hunt' ? '定点任务脚本' : '任务脚本'}</div>}
      </div>
      <div className="menu" style={{ borderTop: '1px solid var(--line)' }}>
        <button disabled={e.status !== 'connected'} onClick={() => setUi({ pad: !pad, popover: null })}><I.pad s={15} />{pad ? '关闭虚拟手柄' : '打开虚拟手柄'}<small>Esc 切换</small></button>
        <button onClick={() => setUi({ modal: 'keymap', popover: null })}><I.sliders s={15} />按键映射</button>
        {rec !== 'off' && <button onClick={() => api().request('scripts.record', { action: 'stop' })}><I.rec s={12} className="bad-t" />停止录制</button>}
        <button onClick={() => { setUi({ popover: null }); navigate('script'); }}><I.code s={15} />打开脚本</button>
      </div>
    </>
  );
}

function NotifyPanel() {
  const n = useStore((s) => s.notify);
  const [qq, setQq] = useState(n.qq ?? '');
  const [testing, setTesting] = useState(false);
  return (
    <>
      <div className="pop-h"><I.bell s={15} />通知</div>
      <div className="pop-b col" style={{ gap: 10 }}>
        <label className="chk"><input type="checkbox" checked={n.enabled} onChange={(e) => setState((s) => ({ notify: { ...s.notify, enabled: e.target.checked } }))} />出闪、停机和取名完成时发送 QQ 通知</label>
        <div className="field"><label>接收 QQ</label><input className="inp" value={qq} placeholder="绑定后填写" onChange={(e) => setQq(e.target.value)} onBlur={() => setState((s) => ({ notify: { ...s.notify, qq } }))} /></div>
        <div className="row">
          <button className="btn sm" disabled={testing} onClick={async () => { setTesting(true); const r = await api().request('notify.test', {}); setTesting(false); toast(r.ok ? '测试通知已发送' : '发送失败', r.ok ? 'good' : 'error'); }}>{testing && <Spinner />}发送测试</button>
          <span className="sp" />
          <button className="btn link sm" onClick={() => setUi({ modal: 'guide', popover: null })}>注册与绑定教程</button>
        </div>
      </div>
    </>
  );
}

function HelpMenu() {
  const auto = useStore((s) => s.autoUpdate);
  const unseen = useStore((s) => s.unseenWarn);
  return (
    <div className="menu">
      <button onClick={() => openLog()}><I.log s={15} />完整日志{unseen > 0 && <span className="tag warn" style={{ marginLeft: 'auto' }}>{unseen} 条警告</span>}</button>
      <button onClick={() => { toast('样例：将打开 logs/ 目录'); setUi({ popover: null }); }}><I.folder s={15} />打开日志目录</button>
      <hr />
      <button onClick={() => setUi({ modal: 'update', popover: null })}><I.update s={15} />检查更新…</button>
      <button onClick={() => setState((s) => ({ autoUpdate: !s.autoUpdate }))}><I.check s={15} style={{ opacity: auto ? 1 : 0 }} />启动时自动检查更新</button>
      <button onClick={() => setUi({ modal: 'scale', popover: null })}><I.fit s={15} />界面缩放<small>Ctrl ± / 0</small></button>
      <hr />
      <button onClick={() => { window.open('https://github.com/XiaoyuBook/auto-bdsp-rng/blob/main/docs/USAGE.md', '_blank'); }}><I.help s={15} />使用指南<I.ext s={12} style={{ marginLeft: 'auto' }} /></button>
      <button onClick={() => setUi({ modal: 'guide', popover: null })}><I.bell s={15} />QQ 通知教程</button>
    </div>
  );
}

// ───────────────────────── 监视栏：视频 + 日志 ─────────────────────────
export function Monitor({ logOnly, onCollapse }: { logOnly?: boolean; onCollapse?: () => void }) {
  const collapse = onCollapse && (
    <button className="btn ghost xs" title="收起监看栏（右侧边缘可再展开）" aria-label="收起监看栏" onClick={onCollapse} data-testid="mon-collapse">
      <I.chevron s={13} />
    </button>
  );
  const { frame, overlay, devices, showBoxes, task } = useStore((s) => ({ frame: s.frame, overlay: s.overlay, devices: s.devices, showBoxes: s.ui.showBoxes, task: s.task }), shallow);
  const connected = devices.video.status === 'connected';
  const stoppedPreserved = task?.status === 'stopped' && task.report?.framePreserved;
  const sv = scoreView(overlay.matchScore, overlay.threshold, overlay.matchReason);
  const rects = showBoxes && connected
    ? [
        ...(overlay.matchRoi ? [{ id: 'roi', rect: overlay.matchRoi, color: 'rgba(79,216,196,0.7)', dashed: true }] : []),
        ...(overlay.matchAt ? [{ id: 'm', rect: overlay.matchAt, color: sv.tone === 'good' ? '#63d68e' : '#ff6b6b', thin: true }] : []),
      ]
    : [];
  if (logOnly) {
    return (
      <aside className="mon log-only" aria-label="日志" data-testid="mon-log-only">
        <div className="mon-h">
          <I.video s={15} className="dim" />
          <b>画面</b>
          <span className="dim" style={{ fontSize: 12 }}>正在主区大画布中显示</span>
          <span className="sp" />
          {collapse}
        </div>
        <LiveLog />
      </aside>
    );
  }
  return (
    <aside className="mon" aria-label="视频与日志" data-testid="monitor">
      <div className="mon-h">
        <I.video s={15} className="dim" />
        <b>画面</b>
        {connected && <span className="dim num" style={{ fontSize: 11.5 }}>{devices.video.sourceWidth}×{devices.video.sourceHeight}</span>}
        {stoppedPreserved && <span className="tag gold">已保留停机画面</span>}
        <span className="sp" />
        <label className="chk" style={{ fontSize: 12 }}><input type="checkbox" checked={showBoxes} onChange={(e) => setUi({ showBoxes: e.target.checked })} />识别框</label>
        <button className="btn ghost xs" title="独立预览窗口" onClick={() => window.open(location.href.split('#')[0] + '#/preview', 'preview', 'width=800,height=480')}><I.ext s={13} /></button>
        {collapse}
      </div>
      <div className="mon-video" style={{ aspectRatio: '16 / 9' }}>
        {connected ? (
          <VideoStage frame={frame} rects={rects} interactive={false}>
            <div className="ovl tl">
              <span className="pill"><span className="dim">Adv</span> <b className="num">{fmtInt(overlay.adv)}</b></span>
              {overlay.seed0 && !(task?.phase === 'capture') && (
                <div style={{ marginTop: 4 }}><span className="pill" style={{ fontSize: 11 }}><Seed v={overlay.seed0} label="Seed0" /></span><br /><span className="pill" style={{ fontSize: 11, marginTop: 2 }}><Seed v={overlay.seed1} label="Seed1" /></span></div>
              )}
            </div>
            <div className="ovl tr">
              {task?.phase === 'capture' && task.capture ? (
                <span className="pill">眨眼 <b className="num">{task.capture.done}/{task.capture.total}</b></span>
              ) : (
                <span className="pill" title={sv.title} data-testid="mon-score"><span className={sv.cls}>{sv.text}</span><span className="dim">/ {overlay.threshold !== undefined ? overlay.threshold.toFixed(2) : '—'}</span></span>
              )}
            </div>
          </VideoStage>
        ) : (
          <div className="stage"><div className="no-video"><I.video s={28} /><span>视频源未连接</span><button className="btn sm" onClick={() => setUi({ popover: 'video' })}>连接视频源</button></div></div>
        )}
      </div>
      <LiveLog />
    </aside>
  );
}

function LiveLog() {
  const logs = useStore((s) => s.logs);
  const task = useStore((s) => (s.task ? { runId: s.task.runId, round: s.task.round } : null), (a, b) => a?.runId === b?.runId && a?.round === b?.round);
  const [src, setSrc] = useState<'all' | LogSource>('all');
  const [follow, setFollow] = useState(true);
  const list = useRef<HTMLDivElement>(null);
  const shown = useMemo(() => (src === 'all' ? logs : logs.filter((l) => l.source === src)).slice(-300), [logs, src]);
  useEffect(() => {
    if (follow && list.current) list.current.scrollTop = list.current.scrollHeight;
  }, [shown, follow]);
  return (
    <div className="mon-log">
      <div className="mon-h" style={{ borderTop: '1px solid var(--line)' }}>
        <I.log s={15} className="dim" />
        <b>实时日志</b>
        <select className="sel sm" value={src} onChange={(e) => setSrc(e.target.value as any)} style={{ width: 92 }}>
          <option value="all">全部来源</option>
          {Object.entries(SRC_LABEL).map(([k, v]) => <option key={k} value={k}>{v}</option>)}
        </select>
        <span className="sp" />
        <label className="chk" style={{ fontSize: 12 }}><input type="checkbox" checked={follow} onChange={(e) => setFollow(e.target.checked)} />跟随</label>
        <button className="btn ghost xs" onClick={() => openLog(task ? { runId: task.runId, round: task.round } : src !== 'all' ? { source: src } : undefined)} title={task ? '查看本轮完整日志' : '查看完整日志'}>完整 <I.ext s={12} /></button>
      </div>
      <div className="log-list" ref={list} onScroll={(e) => {
        const el = e.currentTarget;
        const atBottom = el.scrollHeight - el.scrollTop - el.clientHeight < 12;
        if (!atBottom && follow) setFollow(false);
      }}>
        {shown.map((l) => <LogLine key={l.id} l={l} />)}
        {!shown.length && <div className="empty">暂无日志</div>}
      </div>
    </div>
  );
}

export function LogLine({ l, withRound }: { l: LogEntry; withRound?: boolean }) {
  return (
    <div className={'log-li ' + l.level}>
      <time>{fmtClock(l.ts)}</time>
      <span className="src">{SRC_LABEL[l.source]}{withRound && l.round ? ` #${l.round}` : ''}</span>
      <span className="txt">{l.text}</span>
    </div>
  );
}

// ───────────────────────── 弹窗 ─────────────────────────
export function LogModal() {
  const ctx = useStore((s) => s.ui.logContext);
  const live = useStore((s) => s.logs);
  const [rows, setRows] = useState<LogEntry[]>([]);
  const [q, setQ] = useState('');
  const [lv, setLv] = useState<'all' | 'warn'>('all');
  const [scope, setScope] = useState<'round' | 'all'>(ctx?.runId ? 'round' : 'all');
  useEffect(() => {
    api().request('logs.query', { runId: scope === 'round' ? ctx?.runId : undefined, round: scope === 'round' ? ctx?.round : undefined, sources: ctx?.source ? [ctx.source as LogSource] : undefined, q: q || undefined, limit: 10000 }).then(setRows);
  }, [ctx, q, scope, live.length]);
  const shown = lv === 'warn' ? rows.filter((r) => r.level === 'warn' || r.level === 'error') : rows;
  const text = () => shown.map((l) => `${fmtClock(l.ts)} [${SRC_LABEL[l.source]}]${l.round ? ` #${l.round}` : ''} ${l.text}`).join('\n');
  return (
    <Modal title={<>完整日志 {scope === 'round' && ctx?.runId && <span className="tag sig" style={{ marginLeft: 8 }}>运行 {ctx.runId} · 第 {ctx.round} 轮</span>}</>} onClose={() => setUi({ modal: null })} width={860} height="82vh"
      footer={<><span className="dim" style={{ marginRight: 'auto', fontSize: 12 }}>{shown.length} 条 · 关闭窗口不会停止日志采集</span><button className="btn sm" onClick={() => copyText(text()).then(() => toast('已复制', 'good'))}><I.copy s={13} />复制</button><button className="btn sm" onClick={() => downloadText(`日志_${ctx?.runId ?? 'session'}.txt`, text(), 'text/plain;charset=utf-8')}><I.download s={13} />导出</button></>}>
      <div className="col" style={{ height: '100%' }}>
        <div className="row wrap">
          {ctx?.runId && <Seg value={scope} onChange={setScope} options={[{ v: 'round', l: '本轮' }, { v: 'all', l: '整个会话' }]} />}
          <Seg value={lv} onChange={setLv} options={[{ v: 'all', l: '全部级别' }, { v: 'warn', l: '仅警告/错误' }]} />
          <div className="row grow" style={{ position: 'relative' }}><I.search s={14} className="dim" style={{ position: 'absolute', left: 9 }} /><input className="inp grow" style={{ paddingLeft: 28 }} placeholder="搜索关键词" value={q} onChange={(e) => setQ(e.target.value)} /></div>
        </div>
        <div className="tbl-wrap" style={{ flex: 1, padding: '4px 0' }} data-testid="log-modal-list">
          {shown.map((l) => <LogLine key={l.id} l={l} withRound />)}
          {!shown.length && <div className="empty">没有符合条件的日志</div>}
        </div>
      </div>
    </Modal>
  );
}

export function UpdateModal() {
  const [st, setSt] = useState<null | { latest: string; current: string; hasUpdate: boolean; notes: string }>(null);
  useEffect(() => {
    api().request('app.checkUpdate', {}).then(setSt);
  }, []);
  return (
    <Modal title="检查更新" onClose={() => setUi({ modal: null })} width={440}
      footer={st?.hasUpdate ? <><button className="btn ghost" onClick={() => setUi({ modal: null })}>稍后</button><button className="btn primary" onClick={() => { toast('样例：将下载增量包并在退出后由升级器替换'); setUi({ modal: null }); }}>下载并在退出时安装</button></> : undefined}>
      {!st ? <div className="row"><Spinner />正在检查…</div> : (
        <div className="col">
          <div>当前 <b className="mono">{st.current}</b> · 最新 <b className="mono">{st.latest}</b></div>
          <pre className="callout" style={{ margin: 0, whiteSpace: 'pre-wrap', fontFamily: 'inherit' }}>{st.notes}</pre>
          <div className="dim" style={{ fontSize: 12 }}>增量包校验 SHA-256；你修改过的脚本、日志、配置和眼图不会被覆盖。</div>
        </div>
      )}
    </Modal>
  );
}

export function ScaleModal() {
  const v = useStore((s) => s.uiScale);
  return (
    <Modal title="界面缩放" onClose={() => setUi({ modal: null })} width={420}>
      <div className="col">
        <Seg value={String(v)} onChange={(x) => setState(() => ({ uiScale: x === 'auto' ? 'auto' : +x }))} options={[{ v: 'auto', l: '自动' }, ...[0.8, 0.9, 1, 1.1, 1.25].map((n) => ({ v: String(n), l: `${Math.round(n * 100)}%` }))]} />
        <div className="dim" style={{ fontSize: 12 }}>自动模式按所有显示器中最受限的工作区计算。<kbd>Ctrl</kbd>+<kbd>-</kbd>/<kbd>+</kbd> 以 5% 调整，<kbd>Ctrl</kbd>+<kbd>0</kbd> 恢复 100%。</div>
      </div>
    </Modal>
  );
}

export function KeymapModal() {
  const keys: Array<[string, string]> = [['A', 'L'], ['B', 'K'], ['X', 'I'], ['Y', 'J'], ['L', 'Q'], ['R', 'E'], ['ZL', '1'], ['ZR', '3'], ['十字 ↑', '↑'], ['十字 ↓', '↓'], ['十字 ←', '←'], ['十字 →', '→'], ['左摇杆', 'W A S D'], ['HOME', 'H'], ['+', 'Enter'], ['−', 'Backspace'], ['截图', 'C']];
  return (
    <Modal title="按键映射" onClose={() => setUi({ modal: null })} width={460}>
      <div style={{ display: 'grid', gridTemplateColumns: '1fr 1fr', gap: '6px 18px' }}>
        {keys.map(([a, b]) => <div key={a} className="row" style={{ borderBottom: '1px dashed var(--line)', padding: '4px 0' }}><span className="grow">{a}</span><kbd>{b}</kbd></div>)}
      </div>
      <div className="dim" style={{ fontSize: 12, marginTop: 10 }}>右键某行可删除映射。<kbd>Esc</kbd> 在启用与待机间切换，<kbd>Ctrl</kbd>+<kbd>Esc</kbd> 彻底关闭手柄。</div>
    </Modal>
  );
}

export function GuideModal() {
  return (
    <Modal title="QQ 通知：注册与绑定" onClose={() => setUi({ modal: null })} width={520}>
      <ol style={{ margin: 0, paddingLeft: 18, lineHeight: 1.9 }}>
        <li>在 QQ 开放平台注册机器人并获取 AppID 与 Token。</li>
        <li>把机器人加为好友，向它发送绑定码。</li>
        <li>回到「通知」，填写接收 QQ 并发送测试。</li>
      </ol>
      <div className="dim" style={{ fontSize: 12, marginTop: 10 }}>完整图文教程沿用现有版本内容，由后端提供页面资源。</div>
    </Modal>
  );
}

/** 虚拟手柄浮窗：显示实际发送的按键 */
export function VirtualPad() {
  const on = useStore((s) => s.ui.pad);
  const [active, setActive] = useState(true);
  const [pressed, setPressed] = useState<string | null>(null);
  const [pos, setPos] = useState({ x: window.innerWidth - 220, y: window.innerHeight - 260 });
  const drag = useRef<{ x: number; y: number } | null>(null);
  useEffect(() => {
    if (!on) return;
    const k = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && e.ctrlKey) return setUi({ pad: false });
      if (e.key === 'Escape' && !getState().ui.modal && !getState().framing) setActive((a) => !a);
    };
    document.addEventListener('keydown', k);
    return () => document.removeEventListener('keydown', k);
  }, [on]);
  if (!on) return null;
  const b = (l: string) => <button className={pressed === l ? 'on' : ''} onPointerDown={() => setPressed(l)} onPointerUp={() => setPressed(null)}>{l}</button>;
  return (
    <div className="vpad" style={{ left: pos.x, top: pos.y }}
      onPointerDown={(e) => { if (e.button === 2) { drag.current = { x: e.clientX - pos.x, y: e.clientY - pos.y }; (e.target as HTMLElement).setPointerCapture(e.pointerId); } }}
      onPointerMove={(e) => drag.current && setPos({ x: e.clientX - drag.current.x, y: e.clientY - drag.current.y })}
      onPointerUp={() => (drag.current = null)}
      onContextMenu={(e) => e.preventDefault()}>
      <div className="row" style={{ marginBottom: 8, fontSize: 12 }}>
        <span className={'dot ' + (active ? 'sig' : '')} />{active ? '键盘控制中' : '待机（按键透传）'}<span className="sp" />
        <button className="btn ghost xs" style={{ height: 20 }} onClick={() => setUi({ pad: false })}><I.x s={12} /></button>
      </div>
      <div className="vpad-g">{b('ZL')}{b('')}{b('ZR')}{b('L')}{b('HOME')}{b('R')}</div>
      <div className="vpad-g" style={{ marginTop: 6 }}>{b('↑')}{b('X')}{b('')}{b('←')}{b('Y')}{b('A')}{b('↓')}{b('B')}{b('→')}</div>
      <div className="dim" style={{ fontSize: 10.5, marginTop: 6 }}>Esc 启用/待机 · 右键拖动 · Ctrl+Esc 关闭</div>
    </div>
  );
}

/** Ctrl+K 快速跳转 */
export function CommandPalette() {
  const [open, setOpen] = useState(false);
  const [q, setQ] = useState('');
  const [i, setI] = useState(0);
  useEffect(() => {
    const k = (e: KeyboardEvent) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'k') {
        e.preventDefault();
        setOpen((o) => !o);
        setQ('');
        setI(0);
      }
    };
    document.addEventListener('keydown', k);
    return () => document.removeEventListener('keydown', k);
  }, []);
  const items: Array<{ l: string; k: string; go: () => void }> = [
    ...NAV.flatMap((g) => g.items.map((it) => ({ l: it.l, k: g.g, go: () => navigate(it.p) }))),
    { l: '连接视频源', k: '设备', go: () => setUi({ popover: 'video' }) },
    { l: '连接伊机控', k: '设备', go: () => setUi({ popover: 'easycon' }) },
    { l: '虚拟手柄', k: '设备', go: () => setUi({ pad: !getState().ui.pad }) },
    { l: '完整日志', k: '帮助', go: () => openLog() },
    { l: '检查更新', k: '帮助', go: () => setUi({ modal: 'update' }) },
    { l: '通知设置', k: '帮助', go: () => setUi({ popover: 'notify' }) },
  ];
  const shown = items.filter((x) => !q || x.l.includes(q) || x.k.includes(q));
  if (!open) return null;
  return (
    <div className="modal-mask" style={{ alignItems: 'flex-start', paddingTop: '12vh' }} onMouseDown={(e) => e.target === e.currentTarget && setOpen(false)}>
      <div className="modal" style={{ width: 440 }}>
        <input autoFocus className="inp" style={{ border: 0, height: 44, borderBottom: '1px solid var(--line)', borderRadius: '12px 12px 0 0', background: 'transparent', fontSize: 14, boxShadow: 'none' }} placeholder="跳转到…" value={q}
          onChange={(e) => { setQ(e.target.value); setI(0); }}
          onKeyDown={(e) => {
            if (e.key === 'Escape') setOpen(false);
            if (e.key === 'ArrowDown') setI((n) => Math.min(shown.length - 1, n + 1));
            if (e.key === 'ArrowUp') setI((n) => Math.max(0, n - 1));
            if (e.key === 'Enter' && shown[i]) { shown[i].go(); setOpen(false); }
          }} />
        <div className="menu" style={{ maxHeight: 340, overflow: 'auto' }}>
          {shown.map((x, n) => (
            <button key={x.l} style={n === i ? { background: 'var(--bg-3)' } : undefined} onMouseEnter={() => setI(n)} onClick={() => { x.go(); setOpen(false); }}>{x.l}<small>{x.k}</small></button>
          ))}
        </div>
      </div>
    </div>
  );
}

export { SRC_LABEL, phaseLabel, spName, tid6 };
