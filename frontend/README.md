# 珍钻复刻自动乱数 · 新版前端

中文前端使用 React 18、TypeScript 和 Vite。Tauri v2 加载构建后的页面。单独在浏览器打开时，左上角显示「样例数据」，使用 `src/sample/` 的本地数据和事件回放。

## 启动

```powershell
cd frontend
npm.cmd ci
npm.cmd run dev      # http://127.0.0.1:5173/
```

| 命令 | 作用 |
| --- | --- |
| `npm run dev` | 开发服务器（含样例后端） |
| `npm run build` | 类型检查 + 生产构建到 `dist/` |
| `npm test` | 单元测试（宿主适配器、任务状态、框选几何等） |
| `npm run verify:build-order` | 在临时目录检查干净构建、开发后构建、构建后开发再构建及重复构建的所有产物路径和 SHA-256 |
| `npm run shots` | 验收走查：用本机 Edge 无头浏览器走通关键情形，断言并截图到 `screenshots/`（需先 `npm run dev`；可用 `EDGE=` 指定浏览器路径） |
| `npm run verify:r2` | 第二轮整改验收：条件组、Seed 配置新增/编辑与眼睛画布、搜索选择器、表单对齐、监看栏，截图到 `screenshots/r2/` |

开发资源由 `node scripts/copy-assets.mjs --dev` 准备，遇到 `public/sample` 中内容不同的同名文件时提示备份。正式构建只打包白名单资源，不清理开发目录。`npm test` 包含用户文件保护及多分块污染反例，仓库根目录的 `.\scripts\test-affected.ps1 -Full` 还会执行四次隔离构建。

走查截图仅保留在本地或 CI 产物中，不纳入主线版本控制。历史完整快照可从 `archive/easycon` 分支恢复。

## 构建 Windows Tauri 桌面应用

`tauri-shell` 的默认入口加载 `frontend/dist` 中内置的 React 页面，并连接 Rust 核心网关。干净检出后，在仓库根目录执行以下 PowerShell 命令。需要 MSVC 构建工具、Node.js/npm 和 WebView2 Runtime。

```powershell
git submodule update --init --recursive third_party/Project_Xs_CHN
npm.cmd --prefix frontend ci
npm.cmd --prefix frontend run build
cargo build --locked --manifest-path tauri-shell/Cargo.toml --release
```

用 `tauri-shell/target/release/tauri-shell.exe` 启动后可离线加载 React 界面。若设置了 `CARGO_TARGET_DIR`，在该目录的 `release/` 下查找。启动参数与分发步骤见 [Tauri 宿主说明](../tauri-shell/README.md)。实机验收以 PySide6 为基准，见[验收安排](../docs/RUST_TAURI_ARCHITECTURE.md)。

T26 接入后，在合成设备模式连接 `synthetic:live-blink` 与 `VIRTUAL-EASYCON`，确认主窗和独立预览都能连续刷新，定格后可以框选并保存模板。再检查手动测种、脚本与自动任务预检，从自动任务页面点击「开始」并打开「轮次记录」。自动 TID 取名完成后由玩家人工核对训练家卡片，旧的屏幕 OCR 校验选项不再参与流程。需要实际 Windows WebView2 确认切窗、输入法组合期间的按键过滤以及这些合成设备的 IPC 行为。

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
