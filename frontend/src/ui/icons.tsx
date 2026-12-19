import type { SVGProps } from 'react';

type P = SVGProps<SVGSVGElement> & { s?: number };
const base = (s = 16, p: P) => ({ width: s, height: s, viewBox: '0 0 24 24', fill: 'none', stroke: 'currentColor', strokeWidth: 1.8, strokeLinecap: 'round' as const, strokeLinejoin: 'round' as const, ...p });

export const I = {
  hunt: ({ s, ...p }: P) => (<svg {...base(s, p)}><circle cx="12" cy="12" r="9" /><path d="M3 12h6m6 0h6" /><circle cx="12" cy="12" r="3" /></svg>),
  tid: ({ s, ...p }: P) => (<svg {...base(s, p)}><rect x="3" y="5" width="18" height="14" rx="2" /><circle cx="9" cy="11" r="2.2" /><path d="M6 16c.8-1.6 2-2.3 3-2.3s2.2.7 3 2.3M14.5 10h4M14.5 13.5h3" /></svg>),
  table: ({ s, ...p }: P) => (<svg {...base(s, p)}><rect x="3" y="4" width="18" height="16" rx="2" /><path d="M3 9.5h18M3 15h18M9 4v16" /></svg>),
  eye: ({ s, ...p }: P) => (<svg {...base(s, p)}><path d="M2 12s3.6-6.5 10-6.5S22 12 22 12s-3.6 6.5-10 6.5S2 12 2 12z" /><circle cx="12" cy="12" r="2.8" /></svg>),
  eyeOff: ({ s, ...p }: P) => (<svg {...base(s, p)}><path d="M6.5 7.2C3.7 8.9 2 12 2 12s3.6 6.5 10 6.5c1.9 0 3.6-.6 5-1.4M10 5.7c.6-.1 1.3-.2 2-.2 6.4 0 10 6.5 10 6.5s-.9 1.6-2.6 3.3" /><path d="M9.9 10a2.8 2.8 0 0 0 4 4" /><path d="M3 3l18 18" /></svg>),
  calc: ({ s, ...p }: P) => (<svg {...base(s, p)}><rect x="5" y="3" width="14" height="18" rx="2" /><path d="M8.5 7.5h7M8.5 12h.01M12 12h.01M15.5 12h.01M8.5 15.5h.01M12 15.5h.01M15.5 15.5h.01" /></svg>),
  code: ({ s, ...p }: P) => (<svg {...base(s, p)}><path d="M8.5 7 3.5 12l5 5M15.5 7l5 5-5 5M13.5 4.5l-3 15" /></svg>),
  ocr: ({ s, ...p }: P) => (<svg {...base(s, p)}><path d="M4 8V5.5A1.5 1.5 0 0 1 5.5 4H8M16 4h2.5A1.5 1.5 0 0 1 20 5.5V8M20 16v2.5a1.5 1.5 0 0 1-1.5 1.5H16M8 20H5.5A1.5 1.5 0 0 1 4 18.5V16M8 9.5h8M8 12h8M8 14.5h5" /></svg>),
  label: ({ s, ...p }: P) => (<svg {...base(s, p)}><rect x="3.5" y="4.5" width="17" height="15" rx="2" /><path d="M3.5 15.5l4.5-4.5 3.5 3.5 2.5-2.5 6.5 6.5" /><rect x="13" y="7.5" width="4.5" height="4" rx="0.8" strokeDasharray="2 1.5" /></svg>),
  history: ({ s, ...p }: P) => (<svg {...base(s, p)}><path d="M3.5 12a8.5 8.5 0 1 0 2.5-6M3.5 4v4h4" /><path d="M12 8v4.5l3 1.8" /></svg>),
  video: ({ s, ...p }: P) => (<svg {...base(s, p)}><rect x="2.5" y="6" width="13.5" height="12" rx="2" /><path d="m16 10.5 5.5-3v9l-5.5-3" /></svg>),
  pad: ({ s, ...p }: P) => (<svg {...base(s, p)}><path d="M7 7h10a5 5 0 0 1 4.6 7l-1.1 2.6a2.3 2.3 0 0 1-3.8.6L14.5 15h-5l-2.2 2.2a2.3 2.3 0 0 1-3.8-.6L2.4 14A5 5 0 0 1 7 7z" /><path d="M7.5 10v3M6 11.5h3M15.5 11h.01M17.5 12.5h.01" /></svg>),
  bell: ({ s, ...p }: P) => (<svg {...base(s, p)}><path d="M6 16V11a6 6 0 1 1 12 0v5l1.5 2h-15z" /><path d="M10 20.5a2.2 2.2 0 0 0 4 0" /></svg>),
  help: ({ s, ...p }: P) => (<svg {...base(s, p)}><circle cx="12" cy="12" r="9" /><path d="M9.6 9.3a2.5 2.5 0 0 1 4.8.9c0 1.7-2.4 2.1-2.4 3.6M12 17h.01" /></svg>),
  play: ({ s, ...p }: P) => (<svg {...base(s, p)}><path d="M7 5.5v13l11-6.5z" fill="currentColor" stroke="none" /></svg>),
  stop: ({ s, ...p }: P) => (<svg {...base(s, p)}><rect x="6" y="6" width="12" height="12" rx="2" fill="currentColor" stroke="none" /></svg>),
  pause: ({ s, ...p }: P) => (<svg {...base(s, p)}><path d="M8.5 5.5v13M15.5 5.5v13" strokeWidth="3" /></svg>),
  check: ({ s, ...p }: P) => (<svg {...base(s, p)}><path d="m5 12.5 4.5 4.5L19 7.5" /></svg>),
  x: ({ s, ...p }: P) => (<svg {...base(s, p)}><path d="M6 6l12 12M18 6 6 18" /></svg>),
  plus: ({ s, ...p }: P) => (<svg {...base(s, p)}><path d="M12 5v14M5 12h14" /></svg>),
  minus: ({ s, ...p }: P) => (<svg {...base(s, p)}><path d="M5 12h14" /></svg>),
  warn: ({ s, ...p }: P) => (<svg {...base(s, p)}><path d="M12 3.5 2.5 20h19z" /><path d="M12 10v4.5M12 17.2h.01" /></svg>),
  info: ({ s, ...p }: P) => (<svg {...base(s, p)}><circle cx="12" cy="12" r="9" /><path d="M12 11v5.5M12 7.8h.01" /></svg>),
  lock: ({ s, ...p }: P) => (<svg {...base(s, p)}><rect x="5" y="10.5" width="14" height="10" rx="2" /><path d="M8 10.5V8a4 4 0 0 1 8 0v2.5" /></svg>),
  star: ({ s, ...p }: P) => (<svg {...base(s, p)}><path d="m12 3 2.6 5.6 6.1.7-4.5 4.2 1.2 6L12 16.6 6.6 19.5l1.2-6L3.3 9.3l6.1-.7z" fill="currentColor" stroke="none" /></svg>),
  diamond: ({ s, ...p }: P) => (<svg {...base(s, p)}><path d="M12 3 21 12l-9 9-9-9z" fill="currentColor" stroke="none" /></svg>),
  chevron: ({ s, ...p }: P) => (<svg {...base(s, p)}><path d="m9 6 6 6-6 6" /></svg>),
  down: ({ s, ...p }: P) => (<svg {...base(s, p)}><path d="m6 9 6 6 6-6" /></svg>),
  ext: ({ s, ...p }: P) => (<svg {...base(s, p)}><path d="M14 4h6v6M20 4l-9 9M18 14v4.5a1.5 1.5 0 0 1-1.5 1.5h-11A1.5 1.5 0 0 1 4 18.5v-11A1.5 1.5 0 0 1 5.5 6H10" /></svg>),
  copy: ({ s, ...p }: P) => (<svg {...base(s, p)}><rect x="8" y="8" width="12" height="12" rx="2" /><path d="M16 8V5.5A1.5 1.5 0 0 0 14.5 4h-9A1.5 1.5 0 0 0 4 5.5v9A1.5 1.5 0 0 0 5.5 16H8" /></svg>),
  download: ({ s, ...p }: P) => (<svg {...base(s, p)}><path d="M12 4v11M7 10.5l5 5 5-5M4.5 19.5h15" /></svg>),
  search: ({ s, ...p }: P) => (<svg {...base(s, p)}><circle cx="11" cy="11" r="6.5" /><path d="m16 16 4.5 4.5" /></svg>),
  crop: ({ s, ...p }: P) => (<svg {...base(s, p)}><path d="M6 2.5V18h15.5M2.5 6H18v15.5" /></svg>),
  target: ({ s, ...p }: P) => (<svg {...base(s, p)}><circle cx="12" cy="12" r="8" /><circle cx="12" cy="12" r="3.5" /><path d="M12 1.5v4M12 18.5v4M1.5 12h4M18.5 12h4" /></svg>),
  log: ({ s, ...p }: P) => (<svg {...base(s, p)}><path d="M5 4.5h14v15H5zM8.5 9h7M8.5 12h7M8.5 15h4" /></svg>),
  folder: ({ s, ...p }: P) => (<svg {...base(s, p)}><path d="M3 7.5A1.5 1.5 0 0 1 4.5 6h4.4l2 2h8.6A1.5 1.5 0 0 1 21 9.5v8a1.5 1.5 0 0 1-1.5 1.5h-15A1.5 1.5 0 0 1 3 17.5z" /></svg>),
  user: ({ s, ...p }: P) => (<svg {...base(s, p)}><circle cx="12" cy="8.5" r="3.8" /><path d="M4.5 20c1.2-3.6 4-5.5 7.5-5.5s6.3 1.9 7.5 5.5" /></svg>),
  save: ({ s, ...p }: P) => (<svg {...base(s, p)}><path d="M5 4h11l3 3v13H5z" /><path d="M8 4v5h7V4M8 20v-6h8v6" /></svg>),
  rec: ({ s, ...p }: P) => (<svg {...base(s, p)}><circle cx="12" cy="12" r="6" fill="currentColor" stroke="none" /></svg>),
  repeat: ({ s, ...p }: P) => (<svg {...base(s, p)}><path d="m17 3 3 3-3 3M4 12v-1a5 5 0 0 1 5-5h11M7 21l-3-3 3-3M20 12v1a5 5 0 0 1-5 5H4" /></svg>),
  refresh: ({ s, ...p }: P) => (<svg {...base(s, p)}><path d="M20 11a8 8 0 1 0-2.3 5.7M20 4.5V11h-6.5" /></svg>),
  zoomin: ({ s, ...p }: P) => (<svg {...base(s, p)}><circle cx="11" cy="11" r="6.5" /><path d="m16 16 4.5 4.5M8.5 11h5M11 8.5v5" /></svg>),
  zoomout: ({ s, ...p }: P) => (<svg {...base(s, p)}><circle cx="11" cy="11" r="6.5" /><path d="m16 16 4.5 4.5M8.5 11h5" /></svg>),
  fit: ({ s, ...p }: P) => (<svg {...base(s, p)}><path d="M4 9V4h5M20 9V4h-5M4 15v5h5M20 15v5h-5" /></svg>),
  sliders: ({ s, ...p }: P) => (<svg {...base(s, p)}><path d="M4 7h10M18 7h2M4 17h4M12 17h8" /><circle cx="16" cy="7" r="2" /><circle cx="10" cy="17" r="2" /></svg>),
  sparkle: ({ s, ...p }: P) => (<svg {...base(s, p)}><path d="M12 3v4M12 17v4M3 12h4M17 12h4M6 6l2.5 2.5M15.5 15.5 18 18M6 18l2.5-2.5M15.5 8.5 18 6" /></svg>),
  layout: ({ s, ...p }: P) => (<svg {...base(s, p)}><rect x="3" y="4" width="18" height="16" rx="2" /><path d="M14 4v16" /></svg>),
  wrench: ({ s, ...p }: P) => (<svg {...base(s, p)}><path d="M14.5 6.5a4 4 0 0 0 5 5L13 18a2.1 2.1 0 1 1-3-3l6.5-6.5a4 4 0 0 0-2-2z" transform="rotate(0)" /><path d="m4 20 4-4" /></svg>),
  update: ({ s, ...p }: P) => (<svg {...base(s, p)}><path d="M12 4v10M8 10l4 4 4-4M5 19.5h14" /></svg>),
};

export function Spinner({ s = 14 }: { s?: number }) {
  return (
    <svg width={s} height={s} viewBox="0 0 24 24" style={{ animation: 'spin calc(0.9s * var(--motion-scale)) linear infinite' }}>
      <style>{'@keyframes spin{to{transform:rotate(360deg)}}'}</style>
      <circle cx="12" cy="12" r="9" stroke="currentColor" strokeOpacity="0.25" strokeWidth="3" fill="none" />
      <path d="M21 12a9 9 0 0 0-9-9" stroke="currentColor" strokeWidth="3" fill="none" strokeLinecap="round" />
    </svg>
  );
}
