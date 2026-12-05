# 珍钻复刻自动乱数 · 新版前端

中文前端使用 React 18、TypeScript 和 Vite。Tauri v2 和 Electron 共享这套页面。单独在浏览器中打开时，左上角显示「样例数据」，界面使用 `src/sample/` 的本地数据和事件回放。桌面开发入口见 [Tauri 宿主](../tauri-shell/README.md#react-与分发准备)和 [Electron 桌面版](../desktop/README.md#开发启动)。

## 启动

```powershell
cd frontend
npm install
npm run dev          # http://127.0.0.1:5173/
```

| 命令 | 作用 |
| --- | --- |
| `npm run dev` | 开发服务器（含样例后端） |
| `npm run build` | 类型检查 + 生产构建到 `dist/` |
| `npm test` | 单元测试（宿主适配器、任务状态、框选几何等） |
| `npm run shots` | 验收走查：用本机 Edge 无头浏览器走通关键情形，断言并截图到 `screenshots/`（需先 `npm run dev`；可用 `EDGE=` 指定浏览器路径） |
| `npm run verify:r2` | 第二轮整改验收：条件组、Seed 配置新增/编辑与眼睛画布、搜索选择器、表单对齐、监看栏，截图到 `screenshots/r2/` |

在仓库根目录执行 `npm.cmd --prefix frontend run build` 生成共享静态产物。Windows Tauri CLI 从 `tauri-shell` 目录使用 `--config tauri.frontend.conf.json` 选择 React 构建目录。默认 Rust 入口仍启动宿主自测页，生产业务联调需要挂接网关的 Tauri 入口。

T26 接入后，在合成设备模式连接 `synthetic:live-blink` 与 `VIRTUAL-EASYCON`，确认主窗和独立预览都能连续刷新，定格后可以框选并保存模板。再检查手动测种、脚本与自动任务预检，从自动任务页面点击「开始」并打开「轮次记录」。Tauri 自动 TID 的 OCR 核对开关默认关闭，取名后由玩家人工检查。需要实际 Windows WebView2 确认切窗、输入法组合期间的按键过滤以及这些合成设备的 IPC 行为。

## 样例场景

点左上角「样例数据」徽章可随时切换场景，也可以直接用 URL：

| URL | 场景 |
| --- | --- |
| `?scene=setup` | 定点配置，只缺一个必需的撞闪脚本 |
| `?scene=waiting` | 定点第 4 轮，等待触发帧（含同轮重新搜索） |
| `?scene=guard` | OCR 未出闪但反查唯一匹配星闪 → 反查保护停机 |
| `?scene=starter` | 御三家全自动运行中 |
| `?scene=tid` | TID 乱数，等待取名触发帧 |
| `?scene=tidDone` | 取名脚本已执行，显示确认结果 |
| `?scene=fresh` | 首次使用，设备未连接 |
| `&page=static` / `tid` / `records` / `capture` / `iv` / `script` / `ocr` | 直接打开某个页面 |
| `#/preview` | 独立视频预览窗口 |

`Ctrl+K` 打开命令面板，可跳转到任意页面或工具。

## 目录

```
src/
  contract/types.ts   前后端契约（事件、操作、数据结构）—— 对接以此为准
  store.ts            前端状态与事件归约（停止流程、倒计时插值等）
  lib/                坐标换算 geometry.ts、格式化 format.ts
  ui/                 外壳、视频舞台（Canvas 框选）、眼睛框选工作区、运行组件
  pages/              定点乱数、TID、定点数据、轮次记录、工具页
  sample/             样例后端：场景回放、浏览器内模板匹配、离线候选生成
scripts/shots.mjs     验收走查脚本
scripts/verify-r2.mjs 第二轮整改验收脚本
screenshots/          最近一次走查的实际渲染截图与 results.json
```

后端接入方式见 [BACKEND_CONTRACT.md](./BACKEND_CONTRACT.md)。
