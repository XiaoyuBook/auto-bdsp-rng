import { useEffect, useId, useLayoutEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { createPortal } from 'react-dom';
import { I } from './icons';
import { Sprite } from './common';
import { NATURES, SPECIES } from '../data/game';

export interface SSOption<V> {
  value: V;
  label: string;
  group?: string;
  hint?: string;
  /** 额外参与搜索的文字（图鉴号、拼音缩写等） */
  keywords?: string;
  icon?: ReactNode;
}

/** 输入法正在选字：回车、方向键交给输入法 */
export function isComposing(e: React.KeyboardEvent) {
  return e.nativeEvent.isComposing || e.keyCode === 229;
}

export function matchOption<V>(o: SSOption<V>, q: string) {
  const s = q.trim().replace(/^#/, '');
  if (!s) return true;
  return o.label.includes(s) || (o.keywords ?? '').includes(s) || String(o.value) === s;
}

/**
 * 可浏览、可搜索的单选框。
 * - 聚焦或点击展开完整列表；输入中文片段（或宝可梦图鉴号）即时筛选。
 * - ↑↓ 移动，回车确认，Esc 取消；输入法选字期间回车交给输入法。
 * - 没有匹配项、取消或失焦时保留原值。
 */
export function SearchSelect<V extends string | number>({
  value, options, onChange, placeholder, width, testId, size, autoOpen, onClose, ariaLabel, emptyText = '没有匹配项，按 Esc 保留原值',
}: {
  value: V;
  options: SSOption<V>[];
  onChange: (v: V) => void;
  placeholder?: string;
  width?: number | string;
  testId?: string;
  size?: 'sm';
  /** 挂载时立即聚焦并展开 */
  autoOpen?: boolean;
  /** 列表关闭（确认或取消）后回调 */
  onClose?: (picked: boolean) => void;
  ariaLabel?: string;
  emptyText?: string;
}) {
  const [open, setOpen] = useState(false);
  const [q, setQ] = useState('');
  const [act, setAct] = useState(0);
  const [pos, setPos] = useState<{ left: number; top: number; width: number; up: boolean; maxH: number } | null>(null);
  const inp = useRef<HTMLInputElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const id = useId();
  const cur = options.find((o) => o.value === value);
  const shown = useMemo(() => options.filter((o) => matchOption(o, q)), [options, q]);

  const place = () => {
    const r = inp.current?.getBoundingClientRect();
    if (!r) return;
    const below = window.innerHeight - r.bottom - 8;
    const above = r.top - 8;
    const up = below < 180 && above > below;
    setPos({ left: Math.min(r.left, window.innerWidth - Math.max(r.width, 220) - 6), top: up ? r.top - 4 : r.bottom + 4, width: Math.max(r.width, 220), up, maxH: Math.min(300, Math.max(120, up ? above : below)) });
  };
  const openList = () => {
    if (open) return;
    setQ('');
    const i = options.findIndex((o) => o.value === value);
    setAct(i < 0 ? 0 : i);
    place();
    setOpen(true);
  };
  const close = (picked: boolean) => {
    setOpen(false);
    setQ('');
    onClose?.(picked);
  };
  const pick = (o: SSOption<V> | undefined) => {
    if (!o) return close(false);
    if (o.value !== value) onChange(o.value);
    close(true);
    inp.current?.blur();
  };

  useEffect(() => {
    if (autoOpen) {
      inp.current?.focus();
      openList();
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, []);
  useLayoutEffect(() => {
    if (!open) return;
    const h = () => place();
    window.addEventListener('resize', h);
    window.addEventListener('scroll', h, true);
    return () => {
      window.removeEventListener('resize', h);
      window.removeEventListener('scroll', h, true);
    };
  }, [open]);
  useEffect(() => {
    if (!open) return;
    list.current?.querySelector<HTMLElement>(`[data-i="${act}"]`)?.scrollIntoView({ block: 'nearest' });
  }, [act, open, shown.length]);

  const onKey = (e: React.KeyboardEvent<HTMLInputElement>) => {
    if (isComposing(e)) return;
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
      e.preventDefault();
      if (!open) return openList();
      const n = shown.length;
      if (n) setAct((a) => (a + (e.key === 'ArrowDown' ? 1 : -1) + n) % n);
    } else if (e.key === 'Enter') {
      e.preventDefault();
      if (!open) return openList();
      pick(shown[act]);
    } else if (e.key === 'Escape') {
      if (open) {
        e.preventDefault();
        e.stopPropagation();
        close(false);
      }
    } else if (e.key === 'Tab' && open) {
      close(false);
    }
  };

  let lastGroup: string | undefined;
  return (
    <span className={'ss ' + (open ? 'open ' : '') + (size ?? '')} style={{ width }}>
      {cur?.icon && !open && <span className="ss-ic">{cur.icon}</span>}
      <input
        ref={inp}
        className={'inp ' + (size ?? '')}
        role="combobox"
        aria-label={ariaLabel}
        aria-expanded={open}
        aria-controls={id}
        aria-autocomplete="list"
        aria-activedescendant={open && shown[act] ? `${id}-${act}` : undefined}
        data-testid={testId}
        value={open ? q : cur?.label ?? ''}
        placeholder={open ? cur?.label ?? placeholder : placeholder}
        style={{ paddingLeft: cur?.icon && !open ? 34 : undefined }}
        onFocus={openList}
        onMouseDown={() => document.activeElement === inp.current && !open && openList()}
        onChange={(e) => {
          if (!open) openList();
          setQ(e.target.value);
          setAct(0);
        }}
        onKeyDown={onKey}
        onBlur={() => setTimeout(() => open && document.activeElement !== inp.current && close(false), 0)}
      />
      <I.chevron s={12} className="ss-caret" style={{ transform: open ? 'rotate(-90deg)' : 'rotate(90deg)' }} />
      {open && pos &&
        createPortal(
          <div
            ref={list}
            id={id}
            role="listbox"
            className="pop ss-list"
            style={{ position: 'fixed', left: pos.left, width: pos.width, maxHeight: pos.maxH, ...(pos.up ? { bottom: window.innerHeight - pos.top } : { top: pos.top }) }}
            onMouseDown={(e) => e.preventDefault()}
          >
            {shown.length === 0 && <div className="ss-empty">{emptyText}</div>}
            {shown.map((o, i) => {
              const g = o.group !== lastGroup ? o.group : undefined;
              lastGroup = o.group;
              return (
                <div key={String(o.value)}>
                  {g && <div className="picker-g">{g}</div>}
                  <div
                    id={`${id}-${i}`}
                    data-i={i}
                    role="option"
                    aria-selected={o.value === value}
                    className={'picker-item ' + (i === act ? 'act ' : '') + (o.value === value ? 'cur' : '')}
                    onMouseEnter={() => setAct(i)}
                    onClick={() => pick(o)}
                  >
                    {o.icon}
                    <span>{o.label}</span>
                    {o.value === value && <I.check s={12} className="sig" />}
                    {o.hint && <small>{o.hint}</small>}
                  </div>
                </div>
              );
            })}
          </div>,
          document.body,
        )}
    </span>
  );
}

/** 多选：搜索框 + 可点选的标签网格（用于条件组的性格、个性） */
export function SearchMulti({ value, options, onChange, placeholder, testId, emptyLabel = '不限', searchable = true }: { value: string[]; options: Array<{ value: string; label?: string; group?: string; warn?: string }>; onChange: (v: string[]) => void; placeholder?: string; testId?: string; emptyLabel?: string; searchable?: boolean }) {
  const [q, setQ] = useState('');
  const shown = options.filter((o) => !q.trim() || (o.label ?? o.value).includes(q.trim()));
  const toggle = (v: string) => onChange(value.includes(v) ? value.filter((x) => x !== v) : [...value, v]);
  const groups = [...new Set(shown.map((o) => o.group))];
  return (
    <div className="smulti" data-testid={testId}>
      {searchable && <div className="row" style={{ gap: 6 }}>
        <span className="ss grow">
          <input
            className="inp sm"
            placeholder={placeholder ?? '输入名称片段筛选'}
            value={q}
            onChange={(e) => setQ(e.target.value)}
            onKeyDown={(e) => {
              if (isComposing(e)) return;
              if (e.key === 'Enter') {
                e.preventDefault();
                if (shown[0]) toggle(shown[0].value);
                setQ('');
              } else if (e.key === 'Escape' && q) {
                e.preventDefault();
                e.stopPropagation();
                setQ('');
              }
            }}
          />
        </span>
        <span className="dim nowrap" style={{ fontSize: 12 }}>{value.length ? `已选 ${value.length}` : emptyLabel}</span>
        {value.length > 0 && <button className="btn ghost xs" onClick={() => onChange([])}>清空</button>}
      </div>}
      {groups.map((g) => (
        <div key={g ?? '-'} className="smulti-g">
          {g && <span className="smulti-gl">{g}</span>}
          <div className="row wrap" style={{ gap: 4 }}>
            {shown.filter((o) => o.group === g).map((o) => (
              <button key={o.value} type="button" className={'btn xs ' + (value.includes(o.value) ? 'on' : '') + (o.warn ? ' warn' : '')} title={o.warn} aria-pressed={value.includes(o.value)} onClick={() => toggle(o.value)}>{o.label ?? o.value}</button>
            ))}
          </div>
        </div>
      ))}
      {!shown.length && <span className="dim" style={{ fontSize: 12 }}>没有匹配项</span>}
    </div>
  );
}

// ───────────── 常用候选 ─────────────
export function speciesOptions(filter?: (s: (typeof SPECIES)[number]) => boolean): SSOption<number>[] {
  return SPECIES.filter((s) => !filter || filter(s)).map((s) => ({
    value: s.id,
    label: s.name,
    group: s.group,
    hint: `#${String(s.id).padStart(3, '0')} · Lv.${s.level}${s.only ? ` · 仅${s.only === 'BD' ? '晶灿钻石' : '明亮珍珠'}` : ''}`,
    keywords: `${s.id} #${s.id} ${String(s.id).padStart(3, '0')} ${s.group}`,
    icon: <Sprite id={s.id} size="sm" />,
  }));
}

const NATURE_HINT: Record<string, string> = (() => {
  const col = ['攻', '防', '速', '特攻', '特防'];
  const out: Record<string, string> = {};
  NATURES.forEach((n, i) => {
    const up = Math.floor(i / 5);
    const dn = i % 5;
    out[n] = up === dn ? '无修正' : `+${col[up]} −${col[dn]}`;
  });
  return out;
})();

export function natureOptions<V extends string>(extra?: { value: V; label: string; hint?: string }): SSOption<string>[] {
  const base = NATURES.map((n) => ({ value: n, label: n, hint: NATURE_HINT[n] }));
  return extra ? [{ ...extra, keywords: '不限 未知 全部' }, ...base] : base;
}
export { NATURE_HINT };
