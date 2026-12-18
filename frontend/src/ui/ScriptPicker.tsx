import { useEffect, useMemo, useRef, useState } from 'react';
import type { ScriptFile } from '../contract/types';
import { api, useStore } from '../store';
import { I } from './icons';
import { Popover } from './common';

const CAT: Record<string, string> = { seed: '测种', advance: '过帧', transition: '过场', shiny: '撞闪', reverse: '捕捉反查', escape: '逃跑', record: '录像', naming: '取名', misc: '其他' };

let cache: ScriptFile[] | null = null;

export const POP_W = 300;
const POP_H = 360;
export const POP_GAP = 4;
export type Place = { end: boolean; up: boolean; maxH: number };
type Rect = { left: number; right: number; top: number; bottom: number };
const DOWN: Place = { end: false, up: false, maxH: POP_H };

/**
 * 浮层只能显示在可见区域 box 内（页面滚动区、底部操作栏之上）。默认在按钮下方左对齐；
 * 右侧放不下时与按钮右缘对齐向左展开，下方放不下且上方更宽时向上展开，高度不超过所在一侧的空间。
 */
export function placePopover(r: Rect, box: Rect): Place {
  const below = box.bottom - r.bottom - POP_GAP;
  const above = r.top - box.top - POP_GAP;
  const up = below < 240 && above > below;
  return { end: r.left + Math.max(r.right - r.left, POP_W) > box.right, up, maxH: Math.max(160, Math.min(POP_H, up ? above : below)) };
}

function placement(el: HTMLElement | null): Place {
  if (!el) return DOWN;
  const box = { left: 0, top: 0, right: window.innerWidth, bottom: window.innerHeight };
  for (let p = el.parentElement; p; p = p.parentElement) {
    if (getComputedStyle(p).overflowY === 'visible') continue;
    const b = p.getBoundingClientRect();
    Object.assign(box, { left: Math.max(box.left, b.left), top: Math.max(box.top, b.top), right: Math.min(box.right, b.right), bottom: Math.min(box.bottom, b.bottom) });
  }
  const bar = el.closest('.page')?.querySelector(':scope > .actionbar');
  if (bar) box.bottom = Math.min(box.bottom, bar.getBoundingClientRect().top);
  return placePopover(el.getBoundingClientRect(), box);
}
export async function listScripts(force = false) {
  if (!cache || force) cache = await api().request('scripts.list', {});
  return cache;
}

/**
 * 可搜索的脚本选择器。推荐同类脚本置顶，其余脚本仍可选（玩家常有自定义命名）。
 */
export function ScriptPicker({ value, onChange, category, placeholder = '选择脚本', autoOpen, testId, missing }: { value?: string | null; onChange: (v: string | null) => void; category: ScriptFile['category']; placeholder?: string; autoOpen?: number; testId?: string; missing?: boolean }) {
  const [open, setOpen] = useState(false);
  const [list, setList] = useState<ScriptFile[]>([]);
  const [q, setQ] = useState('');
  const [act, setAct] = useState(0);
  const [place, setPlace] = useState<Place>(DOWN);
  const btn = useRef<HTMLButtonElement>(null);
  const connected = useStore((s) => s.connected);
  useEffect(() => {
    if (connected) listScripts().then(setList);
  }, [connected]);
  useEffect(() => {
    if (autoOpen) {
      listScripts(true).then(setList);
      // SPEC-03/19：取消后重新补齐时从完整文件列表开始，旧搜索和键盘选中行都不能带入。
      setQ('');
      setAct(0);
      setPlace(placement(btn.current));
      setOpen(true);
      btn.current?.scrollIntoView({ block: 'center', behavior: 'smooth' });
    }
  }, [autoOpen]);
  const shown = useMemo(() => {
    const k = q.trim().toLowerCase();
    const f = list.filter((s) => !k || s.path.toLowerCase().includes(k));
    const rec = f.filter((s) => s.category === category);
    const rest = f.filter((s) => s.category !== category);
    return { rec, rest, flat: [...rec, ...rest] };
  }, [list, q, category]);
  const pick = (s: ScriptFile | null) => {
    onChange(s?.path ?? null);
    setOpen(false);
    setQ('');
  };
  const cur = list.find((s) => s.path === value);
  return (
    <div style={{ position: 'relative', minWidth: 0 }}>
      <button
        ref={btn}
        className={'sel ' + (missing ? 'bad' : '')}
        style={{ width: '100%', textAlign: 'left', display: 'flex', alignItems: 'center', gap: 6, borderColor: missing ? 'var(--warn-line)' : undefined }}
        onClick={() => {
          setPlace(placement(btn.current));
          setOpen((o) => !o);
          listScripts(true).then(setList);
        }}
        data-testid={testId}
        type="button"
      >
        {value ? <span className="ellipsis">{value}</span> : <span className={missing ? 'warn-t' : 'dim'}>{placeholder}</span>}
        {cur && cur.params._闪帧 !== undefined && <span className="tag gold" style={{ marginLeft: 'auto' }}>_闪帧 {cur.params._闪帧}</span>}
      </button>
      <Popover open={open} onClose={() => setOpen(false)} anchorRef={btn} className="picker" style={{ ...(place.up ? { bottom: `calc(100% + ${POP_GAP}px)` } : { top: `calc(100% + ${POP_GAP}px)` }), ...(place.end ? { right: 0 } : { left: 0 }), width: `max(100%, ${POP_W}px)`, maxHeight: place.maxH }}>
        <div style={{ padding: 8, borderBottom: '1px solid var(--line)' }}>
          <div className="row" style={{ position: 'relative' }}>
            <I.search s={14} className="dim" style={{ position: 'absolute', left: 9 }} />
            <input
              autoFocus
              className="inp grow sm"
              style={{ paddingLeft: 28 }}
              placeholder="输入脚本名称关键词"
              value={q}
              onChange={(e) => {
                setQ(e.target.value);
                setAct(0);
              }}
              onKeyDown={(e) => {
                if (e.key === 'ArrowDown') setAct((n) => Math.min(shown.flat.length - 1, n + 1));
                if (e.key === 'ArrowUp') setAct((n) => Math.max(0, n - 1));
                if (e.key === 'Enter' && shown.flat[act]) pick(shown.flat[act]);
              }}
            />
          </div>
        </div>
        <div className="picker-list">
          {shown.rec.length > 0 && <div className="picker-g">推荐 · {CAT[category]}脚本</div>}
          {shown.rec.map((s, i) => (
            <Item key={s.path} s={s} act={act === i} cur={s.path === value} onPick={pick} />
          ))}
          {shown.rest.length > 0 && <div className="picker-g">其他脚本</div>}
          {shown.rest.map((s, i) => (
            <Item key={s.path} s={s} act={act === shown.rec.length + i} cur={s.path === value} onPick={pick} />
          ))}
          {!shown.flat.length && <div className="empty" style={{ padding: 16 }}>没有匹配的脚本</div>}
        </div>
        {value && (
          <div style={{ padding: 6, borderTop: '1px solid var(--line)' }}>
            <button className="btn ghost sm" style={{ width: '100%' }} onClick={() => pick(null)}>清除选择</button>
          </div>
        )}
      </Popover>
    </div>
  );
}

function Item({ s, act, cur, onPick }: { s: ScriptFile; act: boolean; cur: boolean; onPick: (s: ScriptFile) => void }) {
  return (
    <div className={'picker-item ' + (act ? 'act' : '')} onMouseDown={(e) => e.preventDefault()} onClick={() => onPick(s)} role="option" aria-selected={cur}>
      {cur ? <I.check s={14} className="sig" /> : <span style={{ width: 14 }} />}
      <span className="ellipsis">{s.path}</span>
      {s.params._闪帧 !== undefined && <span className="tag gold" style={{ height: 18 }}>_闪帧 {s.params._闪帧}</span>}
      <small>{s.builtin ? '内置' : '我的'}</small>
    </div>
  );
}
