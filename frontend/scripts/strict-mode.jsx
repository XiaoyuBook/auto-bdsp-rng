// 由走查脚本仅在独立浏览器上下文中装载，使用真正的 React 18 StrictMode。
import { StrictMode } from 'react';
import { createRoot } from 'react-dom/client';
import { flushSync } from 'react-dom';
import { App } from '../src/App';
import '../src/styles.css';

let root;
window.mount = () => {
  root = createRoot(document.getElementById('root'));
  flushSync(() => root.render(<StrictMode><App /></StrictMode>));
};
window.unmount = () => root.unmount();
