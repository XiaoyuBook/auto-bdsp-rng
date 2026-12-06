import { createRoot } from 'react-dom/client';
import './styles.css';
import { App } from './App';

// 悬浮手柄独立窗口在首帧渲染前即启用透明根节点样式，避免首帧闪现主界面暗色底。
if (window.location.hash === '#/pad') {
  document.documentElement.classList.add('pad-window-root');
}

createRoot(document.getElementById('root')!).render(<App />);
