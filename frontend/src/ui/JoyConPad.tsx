import { useEffect, useId, useState } from 'react';
import type { ControllerOutput, ControllerStick } from '../contract/types';

export interface JoyConPadProps {
  output?: ControllerOutput | null;
  running?: boolean;
  active?: boolean;
  className?: string;
}

const CENTER: ControllerStick = { x: 128, y: 128 };
const HAT_DIRECTIONS: Record<string, readonly ('UP' | 'DOWN' | 'LEFT' | 'RIGHT')[]> = {
  UP: ['UP'],
  DOWN: ['DOWN'],
  LEFT: ['LEFT'],
  RIGHT: ['RIGHT'],
  UP_LEFT: ['UP', 'LEFT'],
  UP_RIGHT: ['UP', 'RIGHT'],
  DOWN_LEFT: ['DOWN', 'LEFT'],
  DOWN_RIGHT: ['DOWN', 'RIGHT'],
};

function stickOffset(value: number) {
  const clamped = Math.max(0, Math.min(255, value));
  return clamped <= 128 ? ((clamped - 128) / 128) * 4.8 : ((clamped - 128) / 127) * 4.8;
}

/**
 * 100×100 高清立体 Joy-Con 虚拟手柄视图。
 * 全机统一左上 11 点钟方向受光：外壳、导轨、肩键、摇杆凹槽与小按键共享一致的明暗与投影。
 */
export function JoyConPad({ output, running = false, active = true, className = '' }: JoyConPadProps) {
  const uid = useId().replaceAll(':', '');
  const [ledPhase, setLedPhase] = useState(0);

  useEffect(() => {
    if (!running) {
      setLedPhase(0);
      return;
    }
    const started = performance.now();
    const timer = window.setInterval(() => {
      setLedPhase(Math.floor((performance.now() - started) / 150) % 6);
    }, 150);
    return () => window.clearInterval(timer);
  }, [running]);

  const rawButtons = output?.buttons ?? [];
  const pressedSet = new Set<string>();
  for (const button of rawButtons) {
    const hat = HAT_DIRECTIONS[button];
    if (hat) {
      for (const dir of hat) pressedSet.add(dir);
    } else {
      pressedSet.add(button);
    }
  }
  const on = (name: string) => pressedSet.has(name);
  const ls = output?.sticks?.LS ?? CENTER;
  const rs = output?.sticks?.RS ?? CENTER;
  const lsMoved = ls.x !== 128 || ls.y !== 128;
  const rsMoved = rs.x !== 128 || rs.y !== 128;
  const flashIndex = running ? Math.abs(3 - (ledPhase % 6)) : -1;

  const id = (name: string) => `${uid}-${name}`;
  const url = (name: string) => `url(#${id(name)})`;

  const triggerFill = (name: string) => (on(name) ? url('trig-on') : url('trig-idle'));
  const capFill = (name: string) => (on(name) ? url('cap-on') : url('cap-idle'));
  const glyphColor = (name: string) => (on(name) ? '#05330d' : '#dcdcdc');
  const glyphOpacity = (name: string) => (on(name) ? 0.92 : 0.64);

  const renderStick = (
    side: 'LS' | 'RS',
    cx: number,
    cy: number,
    pos: ControllerStick,
    moved: boolean,
    clicked: boolean,
  ) => {
    const dx = stickOffset(pos.x);
    const dy = stickOffset(pos.y);
    return (
      <g data-stick={side} data-moved={moved} data-pressed={clicked}>
        {/* 壳体凹槽开口与内壁阴影（左上深阴影，右下微弱反光） */}
        <circle cx={cx} cy={cy} r={10.5} fill={url('stick-well')} />
        <path
          d={`M ${cx - 8.2} ${cy + 5.7} A 10 10 0 0 1 ${cx + 5.7} ${cy - 8.2}`}
          fill="none"
          stroke="#05080d"
          strokeOpacity={0.55}
          strokeWidth={1.1}
          strokeLinecap="round"
        />
        <path
          d={`M ${cx + 7.5} ${cy - 6.6} A 10 10 0 0 1 ${cx - 6.6} ${cy + 7.5}`}
          fill="none"
          stroke="#ffffff"
          strokeOpacity={0.14}
          strokeWidth={0.65}
          strokeLinecap="round"
        />
        <circle
          data-part="ring"
          cx={cx}
          cy={cy}
          r={9.8}
          fill="none"
          stroke={moved ? '#24f542' : '#111111'}
          strokeOpacity={moved ? 0.92 : 0.36}
          strokeWidth={moved ? 1.35 : 0.65}
          filter={moved ? url('glow') : undefined}
        />
        <g transform={`translate(${dx.toFixed(2)} ${dy.toFixed(2)})`}>
          {/* 右下投射影 */}
          <circle cx={cx + 0.45} cy={cy + 0.85} r={7.2} fill="#05070c" fillOpacity={0.36} />
          {/* 橡胶摇杆帽 */}
          <circle
            data-part="knob"
            cx={cx}
            cy={cy}
            r={7.15}
            fill={clicked ? url('cap-on') : url('stick-cap')}
            stroke="#161616"
            strokeWidth={0.6}
            filter={clicked ? url('glow') : undefined}
          />
          {/* 左上窄边高光 */}
          <path
            d={`M ${cx - 5.2} ${cy + 1.4} A 5.8 5.8 0 0 1 ${cx + 1.8} ${cy - 5.4}`}
            fill="none"
            stroke="#ffffff"
            strokeOpacity={clicked ? 0.36 : 0.16}
            strokeWidth={0.5}
            strokeLinecap="round"
          />
          {/* 中央微凹拇指托 */}
          <circle cx={cx} cy={cy} r={4.55} fill={clicked ? '#0fa828' : '#191919'} fillOpacity={clicked ? 0.22 : 0.34} />
          <path
            d={`M ${cx - 3.6} ${cy + 2.4} A 4.4 4.4 0 0 1 ${cx + 2.4} ${cy - 3.6}`}
            fill="none"
            stroke="#080b10"
            strokeOpacity={0.32}
            strokeWidth={0.55}
            strokeLinecap="round"
          />
          <path
            d={`M ${cx + 3.2} ${cy - 2.9} A 4.4 4.4 0 0 1 ${cx - 2.9} ${cy + 3.2}`}
            fill="none"
            stroke="#ffffff"
            strokeOpacity={0.12}
            strokeWidth={0.45}
            strokeLinecap="round"
          />
          {/* 4 处 Switch 橡胶刻度 */}
          <g stroke={clicked ? '#064728' : '#ffffff'} strokeOpacity={clicked ? 0.3 : 0.16} strokeWidth={0.55} strokeLinecap="round">
            <line x1={cx} y1={cy - 6.3} x2={cx} y2={cy - 5.3} />
            <line x1={cx} y1={cy + 5.3} x2={cx} y2={cy + 6.3} />
            <line x1={cx - 6.3} y1={cy} x2={cx - 5.3} y2={cy} />
            <line x1={cx + 5.3} y1={cy} x2={cx + 6.3} y2={cy} />
          </g>
        </g>
      </g>
    );
  };

  const renderRoundButton = (name: string, cx: number, cy: number, r: number, glyph: JSX.Element) => {
    const pressed = on(name);
    const arcR = r - 0.65;
    return (
      <g key={name} data-control={name} data-pressed={pressed}>
        {/* 嵌入壳体的键孔微槽 */}
        <circle cx={cx} cy={cy} r={r + 0.55} fill="#070e17" fillOpacity={0.24} />
        {/* 统一右下投射影 */}
        <circle cx={cx + 0.28} cy={cy + 0.56} r={r} fill="#04070c" fillOpacity={pressed ? 0.16 : 0.3} />
        {/* 键帽 */}
        <circle
          cx={cx}
          cy={cy}
          r={r}
          fill={capFill(name)}
          stroke="#13171f"
          strokeWidth={0.55}
          filter={pressed ? url('glow') : undefined}
        />
        {/* 收窄后的左上边缘高光弧 */}
        <path
          d={`M ${(cx - arcR * 0.82).toFixed(2)} ${(cy + arcR * 0.12).toFixed(2)} A ${arcR.toFixed(2)} ${arcR.toFixed(2)} 0 0 1 ${(cx + arcR * 0.28).toFixed(2)} ${(cy - arcR * 0.88).toFixed(2)}`}
          fill="none"
          stroke="#ffffff"
          strokeOpacity={pressed ? 0.34 : 0.18}
          strokeWidth={0.42}
          strokeLinecap="round"
        />
        {glyph}
      </g>
    );
  };

  return (
    <svg
      className={`joycon-pad${active ? ' active' : ' standby'}${className ? ` ${className}` : ''}`}
      viewBox="0 0 100 100"
      xmlns="http://www.w3.org/2000/svg"
      role="img"
      aria-label="虚拟手柄实时状态"
      data-active={active}
    >
      <defs>
        {/* 沿用原版 EasyCon 配色 (#6b6bff / #414141 / #ff6b6b / #323232 / #00ff00)，统一 11 点钟左上受光 */}
        <linearGradient id={id('shell-blue')} x1="0.14" y1="0.05" x2="0.86" y2="0.95">
          <stop offset="0%" stopColor="#8282ff" />
          <stop offset="32%" stopColor="#6b6bff" />
          <stop offset="76%" stopColor="#5858eb" />
          <stop offset="100%" stopColor="#4646cf" />
        </linearGradient>
        <radialGradient id={id('sheen-tl')} cx="0.22" cy="0.14" r="0.78">
          <stop offset="0%" stopColor="#ffffff" stopOpacity="0.2" />
          <stop offset="46%" stopColor="#ffffff" stopOpacity="0.02" />
          <stop offset="100%" stopColor="#14144d" stopOpacity="0.16" />
        </radialGradient>

        <linearGradient id={id('shell-red')} x1="0.14" y1="0.05" x2="0.86" y2="0.95">
          <stop offset="0%" stopColor="#ff8484" />
          <stop offset="32%" stopColor="#ff6b6b" />
          <stop offset="76%" stopColor="#eb5656" />
          <stop offset="100%" stopColor="#cf4444" />
        </linearGradient>
        <radialGradient id={id('sheen-red')} cx="0.18" cy="0.14" r="0.82">
          <stop offset="0%" stopColor="#ffffff" stopOpacity="0.18" />
          <stop offset="46%" stopColor="#ffffff" stopOpacity="0.02" />
          <stop offset="100%" stopColor="#4d1212" stopOpacity="0.16" />
        </radialGradient>

        {/* 中间握把：原版中性深灰 #414141，同向左上受光 */}
        <linearGradient id={id('grip-body')} x1="0.08" y1="0.04" x2="0.92" y2="0.96">
          <stop offset="0%" stopColor="#4c4c4c" />
          <stop offset="45%" stopColor="#414141" />
          <stop offset="100%" stopColor="#313131" />
        </linearGradient>

        {/* 肩键：原版深灰 #323232 / 按下原版高亮绿 */}
        <linearGradient id={id('trig-idle')} x1="0.15" y1="0.05" x2="0.85" y2="0.95">
          <stop offset="0%" stopColor="#484848" />
          <stop offset="52%" stopColor="#323232" />
          <stop offset="100%" stopColor="#202020" />
        </linearGradient>
        <linearGradient id={id('trig-on')} x1="0.15" y1="0.05" x2="0.85" y2="0.95">
          <stop offset="0%" stopColor="#94ff94" />
          <stop offset="48%" stopColor="#1df03c" />
          <stop offset="100%" stopColor="#0cc028" />
        </linearGradient>

        {/* 按键帽：原版 #323232 中性炭灰，收窄左上漫反射高光 */}
        <radialGradient id={id('cap-idle')} cx="0.32" cy="0.26" r="0.72">
          <stop offset="0%" stopColor="#4a4a4a" />
          <stop offset="28%" stopColor="#343434" />
          <stop offset="76%" stopColor="#262626" />
          <stop offset="100%" stopColor="#1b1b1b" />
        </radialGradient>
        <radialGradient id={id('cap-on')} cx="0.32" cy="0.26" r="0.74">
          <stop offset="0%" stopColor="#b2ffb2" />
          <stop offset="45%" stopColor="#20f240" />
          <stop offset="100%" stopColor="#0ec22a" />
        </radialGradient>

        {/* 摇杆橡胶帽与凹槽：原版中性深灰体系 */}
        <radialGradient id={id('stick-cap')} cx="0.32" cy="0.26" r="0.72">
          <stop offset="0%" stopColor="#505050" />
          <stop offset="34%" stopColor="#363636" />
          <stop offset="78%" stopColor="#272727" />
          <stop offset="100%" stopColor="#1a1a1a" />
        </radialGradient>
        <radialGradient id={id('stick-well')} cx="0.58" cy="0.58" r="0.56">
          <stop offset="0%" stopColor="#1c1c1c" stopOpacity="0.56" />
          <stop offset="74%" stopColor="#121212" stopOpacity="0.68" />
          <stop offset="100%" stopColor="#080808" stopOpacity="0.82" />
        </radialGradient>

        {/* 柔和的滑轨接缝过渡 */}
        <linearGradient id={id('rail-shadow-l')} x1="1" y1="0" x2="0" y2="0">
          <stop offset="0%" stopColor="#0a0a18" stopOpacity="0.2" />
          <stop offset="100%" stopColor="#0a0a18" stopOpacity="0" />
        </linearGradient>
        <linearGradient id={id('rail-shadow-r')} x1="0" y1="0" x2="1" y2="0">
          <stop offset="0%" stopColor="#180a0a" stopOpacity="0.22" />
          <stop offset="100%" stopColor="#180a0a" stopOpacity="0" />
        </linearGradient>

        <filter id={id('glow')} x="-45%" y="-45%" width="190%" height="190%">
          <feGaussianBlur stdDeviation="0.95" result="blur" />
          <feMerge>
            <feMergeNode in="blur" />
            <feMergeNode in="SourceGraphic" />
          </feMerge>
        </filter>
      </defs>

      {/* 1. ZL / ZR 紧凑后缘扳机 */}
      <path
        data-control="ZL"
        data-pressed={on('ZL')}
        d="M 19.5 3.1 C 12.2 4.2 6.8 9.2 4.9 16.5 L 9.8 18.2 C 11.4 12.5 15.2 8.7 21 7.6 Z"
        fill={triggerFill('ZL')}
        stroke="#12161d"
        strokeWidth={0.62}
        filter={on('ZL') ? url('glow') : undefined}
      />
      <path
        data-control="ZR"
        data-pressed={on('ZR')}
        d="M 80.5 3.1 C 87.8 4.2 93.2 9.2 95.1 16.5 L 90.2 18.2 C 88.6 12.5 84.8 8.7 79 7.6 Z"
        fill={triggerFill('ZR')}
        stroke="#12161d"
        strokeWidth={0.62}
        filter={on('ZR') ? url('glow') : undefined}
      />

      {/* 2. 中间炭黑握把与收淡后的滑轨细节 */}
      <rect x={42} y={5.5} width={16} height={89} rx={1.6} fill={url('grip-body')} stroke="#13171f" strokeWidth={0.7} />
      {/* 顶部左上微弱受光边 */}
      <line x1={43.2} y1={6.2} x2={56.8} y2={6.2} stroke="#ffffff" strokeOpacity={0.1} strokeWidth={0.55} strokeLinecap="round" />
      {/* 收淡后的双侧导轨竖向微弱反光 */}
      <line x1={43.2} y1={7.2} x2={43.2} y2={93} stroke="#070a10" strokeOpacity={0.28} strokeWidth={0.6} />
      <line x1={43.9} y1={7.5} x2={43.9} y2={92.5} stroke="#ffffff" strokeOpacity={0.045} strokeWidth={0.45} />
      <line x1={56.8} y1={7.2} x2={56.8} y2={93} stroke="#070a10" strokeOpacity={0.34} strokeWidth={0.6} />
      <line x1={56.1} y1={7.5} x2={56.1} y2={92.5} stroke="#ffffff" strokeOpacity={0.032} strokeWidth={0.45} />

      {/* 4 颗脚本运行 LED 指示灯 */}
      <g className="joycon-lights" data-running={running}>
        {[0, 1, 2, 3].map((index) => {
          const y = 34 + 9 * index;
          const lit = index === flashIndex;
          return (
            <g key={index}>
              <rect x={47.7} y={y - 0.3} width={4.6} height={4.6} rx={1.1} fill="#0e1118" fillOpacity={0.7} />
              <rect
                className="joycon-light"
                x={48}
                y={y}
                width={4}
                height={4}
                rx={0.9}
                fill={lit ? '#ffffff' : running ? 'rgba(255,255,255,0.24)' : '#252525'}
                stroke="#141414"
                strokeWidth={0.45}
                filter={lit ? url('glow') : undefined}
              />
              {!lit && <line x1={48.6} y1={y + 3.6} x2={51.5} y2={y + 3.6} stroke="#ffffff" strokeOpacity={0.07} strokeWidth={0.35} />}
            </g>
          );
        })}
      </g>

      {/* 3. 左蓝 Joy-Con 外壳 (原版 #6b6bff 体系) */}
      <g>
        <path d="M 42 4.5 H 24 A 19.5 19.5 0 0 0 4.5 24 V 76 A 19.5 19.5 0 0 0 24 95.5 H 42 Z" fill={url('shell-blue')} stroke="#1c1c3a" strokeWidth={0.72} />
        <path d="M 41.6 5 H 24 A 19 19 0 0 0 5 24 V 76 A 19 19 0 0 0 24 95 H 41.6 Z" fill={url('sheen-tl')} />
        {/* 左上受光弧边 */}
        <path d="M 40.8 5.4 H 24 A 18.6 18.6 0 0 0 5.4 24 V 72" fill="none" stroke="#ffffff" strokeOpacity={0.26} strokeWidth={0.72} strokeLinecap="round" />
        {/* 底部暗缘 */}
        <path d="M 10 89 A 18.6 18.6 0 0 0 24 94.6 H 41.2" fill="none" stroke="#1f1f6e" strokeOpacity={0.28} strokeWidth={0.75} strokeLinecap="round" />
        <rect x={39.2} y={5} width={2.6} height={90} fill={url('rail-shadow-l')} />
      </g>

      {/* 4. 右红 Joy-Con 外壳 (原版 #ff6b6b 体系，与左壳共享 11 点钟左上受光) */}
      <g>
        <path d="M 58 4.5 H 76 A 19.5 19.5 0 0 1 95.5 24 V 76 A 19.5 19.5 0 0 1 76 95.5 H 58 Z" fill={url('shell-red')} stroke="#3a1c1c" strokeWidth={0.72} />
        <path d="M 58.4 5 H 76 A 19 19 0 0 1 95 24 V 76 A 19 19 0 0 1 76 95 H 58.4 Z" fill={url('sheen-red')} />
        {/* 同向顶边受光 */}
        <path d="M 59.2 5.4 H 76 A 18.6 18.6 0 0 1 89.5 11.2" fill="none" stroke="#ffffff" strokeOpacity={0.22} strokeWidth={0.68} strokeLinecap="round" />
        {/* 右下暗缘 */}
        <path d="M 94.6 30 V 76 A 18.6 18.6 0 0 1 76 94.6 H 58.8" fill="none" stroke="#6e1a1a" strokeOpacity={0.28} strokeWidth={0.75} strokeLinecap="round" />
        <rect x={58.2} y={5} width={2.6} height={90} fill={url('rail-shadow-r')} />
      </g>

      {/* 5. L / R 贴合外弧肩键 */}
      <g>
        <path
          data-control="L"
          data-pressed={on('L')}
          d="M 27.5 4.2 H 24 A 19.8 19.8 0 0 0 4.2 24 V 25.2 L 7.8 24.4 A 16.4 16.4 0 0 1 24.2 7.8 L 28 7.5 Z"
          fill={triggerFill('L')}
          stroke="#12161d"
          strokeWidth={0.62}
          strokeLinejoin="round"
          filter={on('L') ? url('glow') : undefined}
        />
        <path
          d="M 26.8 5 H 24 A 19 19 0 0 0 5.3 21.5"
          fill="none"
          stroke="#ffffff"
          strokeOpacity={on('L') ? 0.38 : 0.16}
          strokeWidth={0.45}
          strokeLinecap="round"
        />
        <path
          data-control="R"
          data-pressed={on('R')}
          d="M 72.5 4.2 H 76 A 19.8 19.8 0 0 1 95.8 24 V 25.2 L 92.2 24.4 A 16.4 16.4 0 0 0 75.8 7.8 L 72 7.5 Z"
          fill={triggerFill('R')}
          stroke="#12161d"
          strokeWidth={0.62}
          strokeLinejoin="round"
          filter={on('R') ? url('glow') : undefined}
        />
        <path
          d="M 73.2 5 H 76 A 19 19 0 0 1 88.2 9.4"
          fill="none"
          stroke="#ffffff"
          strokeOpacity={on('R') ? 0.34 : 0.11}
          strokeWidth={0.45}
          strokeLinecap="round"
        />
      </g>

      {/* 6. 左右摇杆 */}
      {renderStick('LS', 23, 33, ls, lsMoved, on('LCLICK'))}
      {renderStick('RS', 77, 64, rs, rsMoved, on('RCLICK'))}

      {/* 7. 十字独立圆键 (23, 64) */}
      <g>
        {renderRoundButton('UP', 23, 56.8, 3.45, <polygon points="23,55.25 24.35,57.65 21.65,57.65" fill={glyphColor('UP')} fillOpacity={glyphOpacity('UP')} />)}
        {renderRoundButton('DOWN', 23, 71.2, 3.45, <polygon points="23,72.75 24.35,70.35 21.65,70.35" fill={glyphColor('DOWN')} fillOpacity={glyphOpacity('DOWN')} />)}
        {renderRoundButton('LEFT', 15.8, 64, 3.45, <polygon points="14.25,64 16.65,62.65 16.65,65.35" fill={glyphColor('LEFT')} fillOpacity={glyphOpacity('LEFT')} />)}
        {renderRoundButton('RIGHT', 30.2, 64, 3.45, <polygon points="31.75,64 29.35,62.65 29.35,65.35" fill={glyphColor('RIGHT')} fillOpacity={glyphOpacity('RIGHT')} />)}
      </g>

      {/* 8. ABXY 圆键 (77, 33) */}
      <g>
        {renderRoundButton(
          'A',
          84.6,
          33,
          3.85,
          <path d="M 84.6 31.25 L 85.95 34.75 M 84.6 31.25 L 83.25 34.75 M 83.72 33.68 L 85.48 33.68" fill="none" stroke={glyphColor('A')} strokeOpacity={glyphOpacity('A')} strokeWidth={0.68} strokeLinecap="round" strokeLinejoin="round" />,
        )}
        {renderRoundButton(
          'B',
          77,
          40.6,
          3.85,
          <path d="M 75.95 38.95 L 75.95 42.25 M 75.95 38.95 L 77.38 38.95 C 78.26 38.95 78.26 40.5 77.38 40.5 L 75.95 40.5 M 75.95 40.58 L 77.56 40.58 C 78.44 40.58 78.44 42.25 77.56 42.25 L 75.95 42.25" fill="none" stroke={glyphColor('B')} strokeOpacity={glyphOpacity('B')} strokeWidth={0.66} strokeLinecap="round" strokeLinejoin="round" />,
        )}
        {renderRoundButton(
          'X',
          77,
          25.4,
          3.85,
          <path d="M 75.85 23.95 L 78.15 26.85 M 78.15 23.95 L 75.85 26.85" fill="none" stroke={glyphColor('X')} strokeOpacity={glyphOpacity('X')} strokeWidth={0.7} strokeLinecap="round" />,
        )}
        {renderRoundButton(
          'Y',
          69.4,
          33,
          3.85,
          <path d="M 68.15 31.55 L 69.4 33.1 L 70.65 31.55 M 69.4 33.1 L 69.4 34.65" fill="none" stroke={glyphColor('Y')} strokeOpacity={glyphOpacity('Y')} strokeWidth={0.7} strokeLinecap="round" strokeLinejoin="round" />,
        )}
      </g>

      {/* 9. 对称功能键：- / + / 截图 / HOME（同样嵌入壳体并收窄高光） */}
      <g>
        {/* MINUS */}
        <g data-control="MINUS" data-pressed={on('MINUS')}>
          <rect x={30.85} y={12.15} width={5.9} height={2.7} rx={0.95} fill="#07111a" fillOpacity={0.22} />
          <rect x={31.4} y={12.9} width={5.2} height={2} rx={0.65} fill="#04070c" fillOpacity={0.28} />
          <rect x={31.2} y={12.5} width={5.2} height={2} rx={0.65} fill={capFill('MINUS')} stroke="#12161d" strokeWidth={0.48} filter={on('MINUS') ? url('glow') : undefined} />
          <line x1={31.8} y1={12.88} x2={35.1} y2={12.88} stroke="#ffffff" strokeOpacity={on('MINUS') ? 0.34 : 0.16} strokeWidth={0.36} strokeLinecap="round" />
        </g>

        {/* PLUS */}
        <g data-control="PLUS" data-pressed={on('PLUS')}>
          <path d="M 65.45 11.35 H 67.45 V 12.95 H 69.05 V 14.95 H 67.45 V 16.55 H 65.45 V 14.95 H 63.85 V 12.95 H 65.45 Z" fill="#04070c" fillOpacity={0.28} />
          <path d="M 65.2 10.9 H 67.2 V 12.5 H 68.8 V 14.5 H 67.2 V 16.1 H 65.2 V 14.5 H 63.6 V 12.5 H 65.2 Z" fill={capFill('PLUS')} stroke="#12161d" strokeWidth={0.48} strokeLinejoin="round" filter={on('PLUS') ? url('glow') : undefined} />
          <line x1={65.55} y1={11.3} x2={66.85} y2={11.3} stroke="#ffffff" strokeOpacity={on('PLUS') ? 0.34 : 0.16} strokeWidth={0.35} strokeLinecap="round" />
        </g>

        {/* CAPTURE */}
        <g data-control="CAPTURE" data-pressed={on('CAPTURE')}>
          <rect x={27.7} y={80.7} width={6.4} height={6.4} rx={1.4} fill="#07111a" fillOpacity={0.22} />
          <rect x={28.45} y={81.65} width={5.4} height={5.4} rx={1.05} fill="#04070c" fillOpacity={0.28} />
          <rect x={28.2} y={81.2} width={5.4} height={5.4} rx={1.05} fill={capFill('CAPTURE')} stroke="#12161d" strokeWidth={0.5} filter={on('CAPTURE') ? url('glow') : undefined} />
          <line x1={28.9} y1={81.62} x2={32.4} y2={81.62} stroke="#ffffff" strokeOpacity={on('CAPTURE') ? 0.34 : 0.16} strokeWidth={0.36} strokeLinecap="round" />
          <circle cx={30.9} cy={83.9} r={1.35} fill={on('CAPTURE') ? '#04381f' : '#12161e'} fillOpacity={on('CAPTURE') ? 0.72 : 0.62} />
        </g>

        {/* HOME */}
        {renderRoundButton(
          'HOME',
          69.1,
          83.9,
          3.1,
          <path d="M 67.7 84 L 69.1 82.65 L 70.5 84 M 68.18 83.82 V 85.15 H 70.02 V 83.82" fill="none" stroke={glyphColor('HOME')} strokeOpacity={glyphOpacity('HOME')} strokeWidth={0.6} strokeLinecap="round" strokeLinejoin="round" />,
        )}
      </g>
    </svg>
  );
}
