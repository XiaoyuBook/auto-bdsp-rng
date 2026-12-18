// 快速探测：打开页面、收集控制台错误、截一张图
import { chromium } from 'playwright-core';
const EDGE = process.env.EDGE ?? 'C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe';
const url = process.argv[2] ?? 'http://127.0.0.1:5173/';
const out = process.argv[3] ?? 'probe.png';
const [w, h] = (process.argv[4] ?? '1150x900').split('x').map(Number);
const b = await chromium.launch({ executablePath: EDGE });
const p = await b.newPage({ viewport: { width: w, height: h } });
const errs = [];
p.on('console', (m) => m.type() === 'error' && errs.push(m.text()));
p.on('pageerror', (e) => errs.push('PAGEERROR ' + e.message));
await p.goto(url);
await p.waitForTimeout(1800);
await p.screenshot({ path: out });
console.log('errors:', errs.length ? errs.join('\n') : 'none');
await b.close();
