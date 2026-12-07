/// <reference types="vite/client" />
import { useEffect, useState } from 'react';
import type { ControllerOutput, ControllerStick } from '../contract/types';
import body from '../assets/vpad/JoyCon.png';
import lIdle from '../assets/vpad/JoyCon_L_0.png';
import lDown from '../assets/vpad/JoyCon_L_1.png';
import rIdle from '../assets/vpad/JoyCon_R_0.png';
import rDown from '../assets/vpad/JoyCon_R_1.png';
import zlIdle from '../assets/vpad/JoyCon_ZL_0.png';
import zlDown from '../assets/vpad/JoyCon_ZL_1.png';
import zrIdle from '../assets/vpad/JoyCon_ZR_0.png';
import zrDown from '../assets/vpad/JoyCon_ZR_1.png';

export interface JoyConPadProps {
  output?: ControllerOutput | null;
  running?: boolean;
  active?: boolean;
  className?: string;
}

const CENTER: ControllerStick = { x: 128, y: 128 };
const GREEN = '#00ff00';
const GRAY = '#323232';
const HAT_RECTANGLES = [
  ['UP', 21, 55], ['DOWN', 21, 67], ['LEFT', 15, 61], ['RIGHT', 27, 61],
] as const;
const SHOULDERS = [
  ['ZL', zlIdle, zlDown], ['ZR', zrIdle, zrDown], ['L', lIdle, lDown], ['R', rIdle, rDown],
] as const;
const FACE_BUTTONS = [
  ['A', 79, 29], ['B', 71, 37], ['X', 71, 21], ['Y', 63, 29],
] as const;
const FUNCTION_BUTTONS = [
  ['MINUS', 29, 12], ['PLUS', 65, 12], ['CAPTURE', 27, 82], ['HOME', 67, 82],
] as const;

/** 按 EasyCon 的 100×100 逻辑像素坐标绘制后端输出。摇杆轴范围为 0..255，128 为中位。 */
export function JoyConPad({ output, running = false, active = true, className = '' }: JoyConPadProps) {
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

  const pressed = new Set(output?.buttons ?? []);
  // 斜向是一枚 Hat 值，图上应同时亮起两枚十字键。
  for (const action of pressed) {
    if (/^(UP|DOWN)_(LEFT|RIGHT)$/.test(action)) {
      for (const direction of action.split('_')) pressed.add(direction);
    }
  }
  const fill = (action: string) => pressed.has(action) ? GREEN : GRAY;
  const flashIndex = running ? Math.abs(3 - ledPhase) : -1;

  const stick = (side: 'LS' | 'RS', x: number, y: number, action: string) => {
    const pos = output?.sticks?.[side] ?? CENTER;
    const moved = pos.x !== CENTER.x || pos.y !== CENTER.y;
    const capOffset = (axis: number) => Math.floor(10 * Math.max(0, Math.min(255, axis)) / 255);
    return (
      <g data-stick={side} data-moved={moved} data-pressed={pressed.has(action)}>
        <circle data-part="ring" cx={x + 12.5} cy={y + 12.5} r={10.5}
          fill={moved ? GREEN : '#000'} fillOpacity={(moved ? 200 : 50) / 255} />
        <circle data-part="knob" cx={x + capOffset(pos.x) + 7.5} cy={y + capOffset(pos.y) + 7.5}
          r={7.5} fill={fill(action)} />
      </g>
    );
  };

  return (
    <svg className={`joycon-pad${active ? ' active' : ' standby'}${className ? ` ${className}` : ''}`}
      viewBox="0 0 100 100" role="img" aria-label="虚拟手柄实时状态" data-active={active}>
      <image href={body} width={100} height={100} />
      <g stroke="#000">
        <g className="joycon-lights" data-running={running}>
          {[0, 1, 2, 3].map((index) => (
            <rect key={index} className="joycon-light" x={47} y={32 + 10 * index} width={5} height={5}
              fill={running ? '#fff' : '#000'} fillOpacity={index === flashIndex ? 1 : 50 / 255} />
          ))}
        </g>
        {stick('LS', 11, 21, 'LCLICK')}
        {stick('RS', 63, 52, 'RCLICK')}
        {HAT_RECTANGLES.map(([action, x, y]) => (
          <rect key={action} data-control={action} data-pressed={pressed.has(action)}
            x={x} y={y} width={6} height={6} rx={2} fill={fill(action)} />
        ))}
      </g>
      {SHOULDERS.map(([action, idle, down]) => (
        <image key={action} data-control={action} data-pressed={pressed.has(action)}
          href={pressed.has(action) ? down : idle} width={100} height={100} />
      ))}
      <g stroke="#000">
        {FACE_BUTTONS.map(([action, x, y]) => (
          <circle key={action} data-control={action} data-pressed={pressed.has(action)}
            cx={x + 4.5} cy={y + 4.5} r={4.5} fill={fill(action)} />
        ))}
        {FUNCTION_BUTTONS.map(([action, x, y]) => (
          <rect key={action} data-control={action} data-pressed={pressed.has(action)}
            x={x} y={y} width={5} height={5} rx={1} fill={fill(action)} />
        ))}
      </g>
    </svg>
  );
}
