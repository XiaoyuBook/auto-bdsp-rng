import { createRoot } from 'react-dom/client';
import './styles.css';
import { App } from './App';
import { readVideoParams } from './lib/video';
import { setState } from './store';
import { applyHintMode, readHintMode } from './lib/hints';
import { EYE_INFO_KEY, readFlag } from './lib/ui-prefs';

// 悬浮手柄独立窗口在首帧渲染前即启用透明根节点样式，避免首帧闪现主界面暗色底。
if (window.location.hash === '#/pad') {
  document.documentElement.classList.add('pad-window-root');
}

// 制作视频：?mode=record 隐藏开发用的样例标记及规划中的游戏，?motion=<倍率> 缩放全部动效时长。
const video = readVideoParams(window.location.search);
if (video.motion !== undefined) document.documentElement.style.setProperty('--motion-scale', String(video.motion));
if (video.record) setState((s) => ({ ui: { ...s.ui, record: true } }));

const hints = readHintMode();
applyHintMode(hints);
setState((s) => ({ ui: { ...s.ui, hints, eyeInfo: readFlag(EYE_INFO_KEY, false) } }));

createRoot(document.getElementById('root')!).render(<App />);
