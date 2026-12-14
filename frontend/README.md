# 珍钻复刻自动乱数 · 新版前端

中文前端使用 React 18、TypeScript 和 Vite。Tauri v2 加载构建后的页面。通过 Vite 开发服务器在浏览器打开时，左上角显示「样例数据」，使用 `src/sample/` 的本地数据和事件回放。样例预检按预览清单和本次保存的脚本检查路径、过场预留与简单参数声明。复杂表达式、脚本依赖和真实执行结果以桌面端编译为准。正式构建需要 Tauri 连接。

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

开发资源由 `node scripts/copy-assets.mjs --dev` 准备，遇到 `public/sample` 中内容不同的同名文件时提示备份。正式构建按清单直接读取 `docs/assets` 中的字体和图标，保留 `public` 中的用户文件。`npm test` 包含用户文件保护及多分块污染反例，仓库根目录的 `.\scripts\test-affected.ps1 -Full` 还会执行四次隔离构建，并检查替换开发图标后发布包内容仍然一致。

两套走查默认连接 `http://127.0.0.1:5173/`，可以通过 `BASE` 指定独立开发服务器，用 `SCREENSHOT_DIR` 将输出放入新目录，保留以往截图。第二套脚本写入其下的 `r2/`。在 `frontend` 下打开两个 PowerShell 终端，分别执行下列命令。

```powershell
# 终端一
npm.cmd run dev -- --port 15173
```

```powershell
# 终端二
$env:BASE = 'http://127.0.0.1:15173/'
$env:SCREENSHOT_DIR = Join-Path $env:TEMP ("bdsp-shots-" + [guid]::NewGuid())
npm.cmd run shots
if ($LASTEXITCODE) { throw '浏览器场景走查失败' }
npm.cmd run verify:r2
if ($LASTEXITCODE) { throw '配置和画布走查失败' }
foreach ($check in 'hunt-config','hunt-compat','hunt-draft','hunt-script-fixes','records-logs','device-tools') {
  node "scripts/verify-$check.mjs" $env:BASE
  if ($LASTEXITCODE) { throw "$check 走查失败" }
}
```

专项走查使用当前双阈值配置。样例按物种和模式保存反查样本，清理轮次不会清除样本。`hunt-compat` 使用 201 条样本实际翻页、划除和恢复，只为「上次实际」回放两次估算响应，算法由 Rust 差分验收。`device-tools` 手动回放活帧事件和校准取消回执，验证 64 眨测种锚点、已保存 OCR 框与重试。更新页面只演示样例状态。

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

点击左上角「样例数据」可切换场景，切换时释放前一实例的订阅和定时器，重新加载一份快照。也可以通过下表中的 URL 直接打开。

定点任务点击「开始」时，界面会将当前配置和本次明确修改的 Delay 一起提交给 `hunt.start`。启动被拒绝时保留未保存的草稿，点击「保存配置」可单独保存。浏览器中的启动按钮演示准备、捕获和手动停止。等待场景只在收到进度事件时更新 Adv，倒计时沿用界面插值。`shots` 会在切页期间手动回放第二条进度，检查信标和返回后的显示。候选表和 TID 表最多提供 512 行固定数据，支持分页、定位和导出。眼睛框选和模板匹配使用本地样例帧。动态 Delay 仅回显当前估算，个体值和 OCR 使用固定回执。实际测种、计时、判闪、搜索、Delay 估算、脚本运行及串口交互请在 Rust 回放、桌面合成设备或实机中验证。

| URL | 场景 |
| --- | --- |
| `?scene=setup` | 定点配置，只缺一个必需的撞闪脚本 |
| `?scene=capture` | 定点测种，眨眼进度 17/40 |
| `?scene=waiting` | 定点第 4 轮，等待触发帧（含同轮重新搜索） |
| `?scene=ocr` | 定点 OCR 判闪 |
| `?scene=guard` | OCR 未出闪但反查唯一匹配星闪 → 反查保护停机 |
| `?scene=starter` | 御三家全自动运行中，等待选择时机 |
| `?scene=starterUnknown` | 御三家未识别到战斗按钮，停机等待人工核对 |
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
  sample/             样例后端：固定场景、浏览器内模板匹配、候选分页与导出
scripts/shots.mjs     验收走查脚本
scripts/verify-r2.mjs 第二轮整改验收脚本
screenshots/          最近一次走查的实际渲染截图与 results.json
```

后端接入方式见 [BACKEND_CONTRACT.md](./BACKEND_CONTRACT.md)。
