# 珍钻复刻自动乱数 · 新版前端

中文前端使用 React 18、TypeScript 和 Vite。正式构建由 Tauri v2 加载。浏览器通过 Vite 开发服务器使用 `src/sample/` 的本地数据和事件回放，侧栏左下角显示「样例数据」。侧栏顶部是游戏切换器，导航和命令面板都由 `src/data/games.ts` 的游戏注册表生成；珍钻复刻与火红·叶绿可用，剑·盾显示为规划中。当前游戏保存在 `ui.game` 并记在本机，运行任务或脚本时不能切换。火红·叶绿的「一键乱数」页（`src/pages/Frlg.tsx`）调用 `frlg.*` 命令搜方案，再用用户安装的原版 2.0 脚本包生成工程运行，运行态与停止沿用脚本槽；样例后端不模拟这些命令。启动面板提示设备、模板、脚本选择和目标池等可见缺项。样例仅演示操作，实际检查以桌面端为准。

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
| `npx vitest run src/desktop/preview-bench.test.ts` | 用虚拟时钟逐帧统计主窗和独立预览窗的 store 监听、选择器、序列化、React 渲染及画布绘制次数 |
| `npx vitest run src/desktop/log-bench.test.ts` | 测量实时日志 1 千 / 1 万条时的连续增量渲染、引用读取、React 提交和 JS 堆 |
| `npm run verify:build-order` | 在临时目录检查干净构建、开发后构建、构建后开发再构建及重复构建的所有产物路径和 SHA-256 |
| `npm run shots` | 验收走查：用本机 Edge 无头浏览器走通关键情形，断言并截图到 `screenshots/`（需先 `npm run dev`；可用 `EDGE=` 指定浏览器路径） |
| `npm run verify:r2` | 第二轮整改验收：条件组、Seed 配置新增/编辑与眼睛画布、搜索选择器、表单对齐、监看栏，截图到 `screenshots/r2/` |
| `npm run verify:video` | 视频画面可复现校验：固定时钟下每个场景截图两次并比较，见下文「制作视频」 |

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

专项走查使用当前双阈值配置。`hunt-compat` 使用 201 条样本实际翻页、划除和恢复，为「上次实际」回放两次估算响应。`device-tools` 回放活帧事件和校准取消回执，验证 64 眨测种锚点、已保存 OCR 框与重试。`hunt-script-fixes` 在 `hunt.preflight` 回执中注入过场或逃跑脚本失效项，选好脚本后恢复样例响应。走查和页面测试共用[网关预检夹具](../crates/core_scenarios/tests/fixtures/sample-preflight.json)，由 [`sample_preflight_matches_gateway`](../crates/core_scenarios/tests/ocr_readiness.rs#L141) 调用 Rust 网关逐项核对。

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

点击侧栏左下角「样例数据」可切换场景，切换时释放前一实例的订阅和定时器，重新加载一份快照。也可以通过下表中的 URL 直接打开。

定点任务点击「开始」时，界面将当前配置和本次明确修改的 Delay 一起提交给 `hunt.start`。受理后保存配置，拒绝时保留编辑草稿。浏览器可演示准备、捕获、取消和手动停止。脚本正文供编辑器读写，选择器从目录显示随包参数。普通定点的轮次摘要使用等待场景的固定帧数。等待场景只在收到进度事件时更新 Adv，倒计时沿用界面插值。`shots` 在切页期间回放第二条进度，检查信标和返回后的显示。

候选表和 TID 表最多提供 512 行固定数据，支持分页、排序、定位和导出。眼睛和搜图标签画布用本地样例帧做归一化互相关匹配，便于观察框选位置和阈值变化。个体值、OCR、文字标签评分和校准使用固定回执。脚本编译、配置合法性、版本与同步条件、过场时序、判闪、搜索和 Delay 准入与估算由 Rust 回放、桌面合成设备或实机验证。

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

## 制作视频

宣传和教学视频由脚本驱动浏览器样例自动生成，不面向玩家。地址参数只改呈现：

| 参数 | 作用 |
| --- | --- |
| `&mode=record` | 隐藏开发用的「样例数据」标记（侧栏和预览窗），游戏切换器不显示规划中的游戏。样例数据不含个人路径和凭据，画面无需另做遮蔽 |
| `&motion=<倍率>` | 缩放全部动效时长，`0` 关闭动效，`2` 放慢一倍，取值 0–10 |

脚本用 `data-tour` 属性定位讲解对象：侧栏 `shell-game-switcher`、`nav-<页面>`、`device-dock`；监看栏 `monitor-video`、`monitor-log`；定点配置页 `hunt-group-target`、`hunt-group-start`、`hunt-group-timing`、`hunt-group-profile`、`hunt-group-eye`、`hunt-group-scripts`、`hunt-group-checks`、`hunt-actionbar`、`hunt-start`；运行页 `run-hero`、`run-timeline`、`run-locked`、`run-actionbar`。

时间由 Playwright 的 `page.clock` 在页面外冻结和推进，应用内没有虚拟时钟。`install` 之后时间仍按真实流速走，必须再 `pauseAt` 冻结，之后只用 `runFor` 推进。`npm run verify:video` 在固定时钟下把 6 个场景各截图两次并比较，出片脚本沿用它的做法：

- 中文字体分片、懒加载模块和样例帧图按真实网络到达。每推进一小段虚拟时间，先等在途请求结束，再继续推进。
- React 在定时器回调之后另起任务渲染。最后 200 ms 按 1 ms 推进，倒计时的渲染时刻才固定。
- 画面上的匹配分数画在 canvas 上，不会触发网页字体加载。没有 Cascadia Mono、Consolas 的系统会回退到 MiSans，要先加载它，帧图解码后再重发一次叠加层。
- 顶栏信标倒计时的末位偶尔落在不同的亚像素位置，约 18 个像素相差不到 16 个色阶，校验按一致处理。

## 目录

```
src/
  contract/types.ts   前后端契约（事件、操作、数据结构）—— 对接以此为准
  store.ts            前端状态与事件归约，画布通过 usePreviewFrame 订阅同一快照中的预览帧
  lib/                坐标换算 geometry.ts、格式化 format.ts
  ui/                 外壳、视频舞台（Canvas 框选）、眼睛框选工作区、运行组件
  pages/              定点乱数、TID、定点数据、轮次记录、工具页
  sample/             开发用场景回放、缺项提示、画布匹配、候选分页与导出
scripts/shots.mjs     验收走查脚本
scripts/verify-r2.mjs 第二轮整改验收脚本
screenshots/          最近一次走查的实际渲染截图与 results.json
```

后端接入方式见 [BACKEND_CONTRACT.md](./BACKEND_CONTRACT.md)。
