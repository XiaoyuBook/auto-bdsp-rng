import { useEffect, useRef, useState, type ReactNode } from 'react';
import { VERSIONS, type VersionId } from '../data/versions';
import { seedGroups, copyText, fmtInt } from '../lib/format';
import { toast } from '../store';
import { I } from './icons';
import { spName, spriteUrl, SHINY_LABEL } from '../data/game';

export function Seed({ v, label }: { v?: string; label?: string }) {
  const g = seedGroups(v);
  return (
    <span
      className="seed"
      title={v ? `点击复制 ${label ?? 'Seed'}` : undefined}
      onClick={() => v && copyText(v).then(() => toast(`已复制 ${label ?? 'Seed'}：${v}`, 'good', 2000))}
    >
      {g.map((x, i) => (
        <i key={i}>{x}</i>
      ))}
    </span>
  );
}

export function Num({ v, className }: { v?: number | null; className?: string }) {
  return <span className={'num ' + (className ?? '')}>{fmtInt(v)}</span>;
}

export function Sprite({ id, size }: { id: number; size?: 'sm' | 'lg' }) {
  const [err, setErr] = useState(false);
  if (err) return <span className={'sprite ' + (size ?? '')} style={{ display: 'inline-flex', alignItems: 'center', justifyContent: 'center', color: 'var(--tx-4)' }}><I.target s={16} /></span>;
  return <img className={'sprite ' + (size ?? '')} src={spriteUrl(id)} alt={spName(id)} onError={() => setErr(true)} />;
}

export function Shiny({ v }: { v: string }) {
  if (v === 'none') return <span className="dim">—</span>;
  return (
    <span className="gold nowrap" style={{ display: 'inline-flex', alignItems: 'center', gap: 3 }}>
      {v === 'star' ? <I.star s={12} /> : <I.diamond s={11} />}
      {SHINY_LABEL[v].slice(2)}
    </span>
  );
}

export function IvCell({ v }: { v: number }) {
  return <span className={v === 31 ? 'iv31' : v === 0 ? 'iv0' : ''}>{v}</span>;
}

export function Seg<T extends string | number>({ value, options, onChange, size, label, disabled }: { value: T; options: Array<{ v: T; l: ReactNode; title?: string; tip?: string; attrs?: Record<string, string> }>; onChange: (v: T) => void; size?: 'sm'; label?: string; disabled?: boolean }) {
  return (
    <div className="seg" role="tablist" aria-label={label} style={size === 'sm' ? { fontSize: 12 } : undefined}>
      {options.map((o) => (
        <button key={String(o.v)} role="tab" aria-selected={o.v === value} className={(o.v === value ? 'on' : '') + (o.tip ? ' tipped' : '')} title={o.title} data-tip={o.tip} aria-description={o.tip} disabled={disabled} onClick={() => onChange(o.v)} {...o.attrs}>
          {o.l}
        </button>
      ))}
    </div>
  );
}

/** 游戏版本图标。图标不入库，缺图时改用单字标记。旁边已有版本文字或按钮已带版本说明时只作装饰，不重复朗读。 */
export function VersionMark({ v, size = 16, label }: { v: VersionId; size?: number; label?: boolean }) {
  const { name, short, icon } = VERSIONS[v];
  const [failed, setFailed] = useState('');
  if (failed === icon) {
    return <span className={'ver-mark ver-txt ' + v} style={{ width: size, height: size, fontSize: Math.round(size * 0.62) }} role={label ? 'img' : undefined} aria-label={label ? name : undefined} aria-hidden={label ? undefined : true}>{short}</span>;
  }
  return <img className="ver-mark" src={icon} width={size} height={size} alt={label ? name : ''} draggable={false} onError={() => setFailed(icon)} />;
}

/** 说明图标：简洁模式下悬停或键盘聚焦时浮出说明，详细模式由 CSS 隐藏，改为行内显示。 */
export function HintIcon({ children, label = '说明' }: { children: ReactNode; label?: string }) {
  return (
    <span className="hint-i" tabIndex={0} aria-label={label} role="img">
      <I.info s={13} />
      <span className="hint-tip" role="tooltip">{children}</span>
    </span>
  );
}

/** 分组列表的行标题：标签旁带说明图标，详细模式下说明显示在标签下方。按函数调用，元素直接展开在所在行里。 */
export function rowKey(label: ReactNode, hint?: ReactNode) {
  return (
    <span className="lrow-k">
      <span className="lrow-l">{label}{hint ? <HintIcon>{hint}</HintIcon> : null}</span>
      {hint ? <small className="hint-d">{hint}</small> : null}
    </span>
  );
}

/** 点击外部关闭的浮层容器 */
export function Popover({ open, onClose, children, style, className, anchorRef }: { open: boolean; onClose: () => void; children: ReactNode; style?: React.CSSProperties; className?: string; anchorRef?: React.RefObject<HTMLElement> }) {
  const ref = useRef<HTMLDivElement>(null);
  useEffect(() => {
    if (!open) return;
    const h = (e: MouseEvent) => {
      const t = e.target as Node;
      if (ref.current?.contains(t)) return;
      if (anchorRef?.current?.contains(t)) return;
      onClose();
    };
    const k = (e: KeyboardEvent) => e.key === 'Escape' && onClose();
    const id = setTimeout(() => document.addEventListener('mousedown', h));
    document.addEventListener('keydown', k);
    return () => {
      clearTimeout(id);
      document.removeEventListener('mousedown', h);
      document.removeEventListener('keydown', k);
    };
  }, [open, onClose, anchorRef]);
  if (!open) return null;
  return (
    <div ref={ref} className={'pop ' + (className ?? '')} style={style}>
      {children}
    </div>
  );
}

export function Modal({ title, onClose, children, footer, width = 560, height }: { title: ReactNode; onClose: () => void; children: ReactNode; footer?: ReactNode; width?: number | string; height?: number | string }) {
  useEffect(() => {
    const k = (e: KeyboardEvent) => {
      if (e.key === 'Escape' && !e.repeat && !e.isComposing && !e.defaultPrevented) onClose();
    };
    document.addEventListener('keydown', k);
    return () => document.removeEventListener('keydown', k);
  }, [onClose]);
  return (
    <div className="modal-mask" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <div className="modal" style={{ width, height }} role="dialog" aria-modal="true">
        <div className="modal-h">
          <h2>{title}</h2>
          <span className="sp" />
          <button className="btn ghost icon sm" onClick={onClose} aria-label="关闭">
            <I.x s={15} />
          </button>
        </div>
        <div className="modal-b" style={{ flex: 1 }}>{children}</div>
        {footer && <div className="modal-f">{footer}</div>}
      </div>
    </div>
  );
}

/** 每秒触发一次重绘（用于倒计时插值） */
export function useNow(ms = 250, active = true) {
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    if (!active) return;
    const id = setInterval(() => setNow(Date.now()), ms);
    return () => clearInterval(id);
  }, [ms, active]);
  return now;
}

export function useElementSize<T extends HTMLElement>() {
  const ref = useRef<T>(null);
  const [size, setSize] = useState({ w: 0, h: 0 });
  useEffect(() => {
    const el = ref.current;
    if (!el) return;
    const ro = new ResizeObserver(([e]) => setSize({ w: e.contentRect.width, h: e.contentRect.height }));
    ro.observe(el);
    return () => ro.disconnect();
  }, []);
  return [ref, size] as const;
}

export function useMedia(q: string) {
  const [m, setM] = useState(() => window.matchMedia(q).matches);
  useEffect(() => {
    const mq = window.matchMedia(q);
    const h = () => setM(mq.matches);
    mq.addEventListener('change', h);
    return () => mq.removeEventListener('change', h);
  }, [q]);
  return m;
}

export function NumInput({ value, onChange, min, max, step = 1, className, suffix, width, onBlur, onKeyDown, ...rest }: { value: number; onChange: (v: number) => void; min?: number; max?: number; step?: number; className?: string; suffix?: string; width?: number | string } & Omit<React.InputHTMLAttributes<HTMLInputElement>, 'value' | 'onChange'>) {
  const [txt, setTxt] = useState(String(value));
  useEffect(() => setTxt(String(value)), [value]);
  const commit = () => {
    let n = Number(txt.replace(/[^\d.-]/g, ''));
    if (!Number.isFinite(n)) n = value;
    if (min !== undefined) n = Math.max(min, n);
    if (max !== undefined) n = Math.min(max, n);
    setTxt(String(n));
    if (n !== value) onChange(n);
  };
  return (
    <span className="row" style={{ gap: 0, position: 'relative', width }}>
      <input
        {...rest}
        className={'inp num ' + (className ?? '')}
        inputMode="decimal"
        value={txt}
        style={{ width: '100%', paddingRight: suffix ? 28 : undefined }}
        onChange={(e) => setTxt(e.target.value.replace(/[０-９]/g, (c) => String.fromCharCode(c.charCodeAt(0) - 0xfee0)))}
        onBlur={(e) => {
          commit();
          onBlur?.(e);
        }}
        onKeyDown={(e) => {
          if (e.key === 'Enter') commit();
          if (e.key === 'ArrowUp' || e.key === 'ArrowDown') {
            e.preventDefault();
            const n = Math.min(max ?? Infinity, Math.max(min ?? -Infinity, value + (e.key === 'ArrowUp' ? step : -step)));
            onChange(Number(n.toFixed(4)));
          }
          onKeyDown?.(e);
        }}
        onWheel={(e) => (e.target as HTMLInputElement).blur()}
      />
      {suffix && <span className="dim" style={{ position: 'absolute', right: 9, fontSize: 12, pointerEvents: 'none' }}>{suffix}</span>}
    </span>
  );
}
