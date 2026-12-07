# Windows Tauri 宿主

在仓库根目录使用 PowerShell。需要 Microsoft C++ Build Tools、Rust 1.97.1、Node.js/npm 和 WebView2 Runtime。

```powershell
git submodule update --init third_party/Project_Xs_CHN
npm.cmd --prefix frontend ci
npm.cmd --prefix frontend run build
cargo test --manifest-path tauri-shell/Cargo.toml
cargo clippy --manifest-path tauri-shell/Cargo.toml --all-targets -- -D warnings
cargo build --manifest-path tauri-shell/Cargo.toml --release
```

默认 Tauri 配置嵌入 `../frontend/dist` 的 React 静态产物。前端有修改时重新执行 npm 构建，再构建宿主。`cargo build --release` 在 `tauri-shell/target/release/` 生成 `tauri-shell.exe` 和随包资源，设置了 `CARGO_TARGET_DIR` 时在对应目标目录下查找。可执行文件旁保留 `script/`、`data/bdsp-starter/` 和 `config/`，也保留构建生成的运行时文件。`config/configs/` 内的预设 JSON 来自固定版本的 Project_Xs 子模块（不再携带上游 PNG 模板与 LICENSE，玩家可直接在界面截取自己的睁眼模板）。

## Windows x64 发布打包

从仓库根目录执行以下命令。打包需要联网，并要求 Visual Studio Build Tools 提供 x64 MSVC 和配套的 VC Redistributable 文件。

```powershell
git submodule update --init third_party/Project_Xs_CHN
.\scripts\package-tauri-windows.ps1
```

脚本按 [OCR 清单](resources/ocr-manifest.json) 下载并校验模型、运行时和许可文件，验证仓内字典的 SHA-256，构建前端并临时调用 Tauri CLI 2.13.0。下载文件缓存在 `tauri-shell/target/windows-package/downloads/`，校验通过即可复用。成功构建后，脚本会打印 `tauri-shell/target/windows-package/artifacts/` 下本次便携 ZIP 和 NSIS 安装包的路径与字节数。

两种发布包共用 `tauri.nsis.conf.json` 的资源映射。程序同级的 `ocr/` 包含 PP-OCRv6 small 模型、字典、Windows x64 CPU 版 ONNX Runtime 及其配套文件和许可说明。依赖的 x64 VC Redistributable DLL 放在可执行文件同级。便携版需完整解压后启动 `tauri-shell.exe`。安装器、更新签名、无开发环境的 Windows 跨机运行以及实机采集画面仍需单独验收。

## 启动与无外设验收

本地工作区若有 `start_latest_app.cmd`，可在资源管理器双击。脚本会重建当前源码的前端，再通过 Cargo 增量构建并启动 Tauri。无外设时可在 PowerShell 运行 `.\start_latest_app.cmd --synthetic`。前端依赖变更后可通过 `npm.cmd --prefix frontend ci` 同步锁定版本。

```powershell
cargo run --manifest-path tauri-shell/Cargo.toml -- --synthetic --data-dir '.\本地 验收数据'
& '.\tauri-shell\target\release\tauri-shell.exe' --synthetic --synthetic-scenario blink64 --data-dir '.\本地 验收数据'
```

| 命令行参数 | 环境变量 | 行为 |
| --- | --- | --- |
| `--synthetic` | `AUTO_BDSP_SYNTHETIC=1` | 在设备列表提供合成采集源和虚拟 EasyCon 串口。默认使用实际设备。 |
| `--synthetic-scenario <name>` | `AUTO_BDSP_SYNTHETIC_SCENARIO` | `blink64` 和 `tid_punctual` 使用小卡比兽眨眼时序。`starter` 使用主角时序和确定性测试 OCR，供御三家预检和脚本取消回放。其他名称使用主角时序。 |
| `--replay-manifest <path>` | `AUTO_BDSP_REPLAY_MANIFEST` | 合成模式优先播放指定的 JSON 清单。 |
| `--data-dir <path>` | `AUTO_BDSP_DATA_DIR` | 指定可写的配置及数据目录，默认使用 Tauri `app_data_dir()`。 |

同一选项由命令行覆盖环境变量。启动参数中的相对路径以启动时的工作目录为基准，回放清单中的相对帧路径以清单所在目录为基准。回放清单可使用 `{"fps":30,"looping":true,"frames":[{"path":"frames/0001.png","atMs":0}]}`，时间戳单位为毫秒，显式时间戳严格递增。

在设备列表连接「测试彩条 · 实时眨眼模拟 (Synthetic)」和 `VIRTUAL-EASYCON`。观察预览帧更新并试用定格、继续预览和独立预览。默认主角时序可在 `(904, 488, 16, 16)` 选择睁眼模板，用相同大小的 ROI、阈值 `0.85` 和 `npc=0` 测 Seed。虚拟串口的报告可在 `easycon` 调试日志中查看。

在「单项工具 / 搜图标签」中新建标签，在定格画面框选目标并测试，再保存、改名和删除。标签改动保存在数据目录的 `script-overrides/ImgLabel/`，下次运行脚本时生效。107 方法的识别效果需使用安装包中的 OCR 模型和实际采集画面验收。

宿主依次在 Tauri 资源目录、可执行文件同级目录和开发工作区查找 `script/` 与 Project_Xs 只读配置。脚本目录缺失会中止启动。旧配置可缺省，用户配置仍保存在数据目录。真实采集卡、实体手柄、中文输入法组合态和跨显示器切窗需在交互式 Windows 桌面验收。

## 前端与服务接线

- 前端将 `request(cmd, payload)` 映射为 `invoke('host_request', { command: cmd, payload })`，将 `openPreview()` 映射为 `preview.open`。订阅 `backend-event` 后调用 `invoke('host_snapshot')`，使用 `sessionEpoch`、`watermarks` 和 `cursors` 去重。原生 DOM 探针通过 `host_input` 上报输入框、IME 与指针取消。摇杆取消也可调用 `controller.release`。
- 主窗、独立预览和手柄浮窗按各自的权限白名单调用宿主命令。剪贴板和打开文件分别使用 `host.writeClipboard` 与 `host.pickFile`。文件框取消返回 JSON `null`。网关保存框在打开期间阻止键盘手柄误触。
- Windows 预览地址使用 `http://bdsp-preview.localhost/live/<generation>`、`frame/<generation>/<frameId>`、`pinned/<generation>/<frameId>` 或 `draft/<draftId>`。`live` 和 `frame` 返回 JPEG，`pinned` 和 `draft` 返回 PNG。视频帧响应包含 `X-Frame-Seq` 与 `X-Stream-Gen`。打开或重连会改变视频代数，旧代定格返回 `409 FRAME_EXPIRED`。模板草稿由核心编辑会话管理。已保存的搜图标签随 `labels.list` 或 `labels.save` 返回原尺寸 PNG data URL，不占用视频预览并发名额。`labels.*` 业务命令仅主窗可调用。
- Tauri 的可见画布以 30 FPS 为目标。`/live/<generation>?after=<上次帧序号>` 在源帧未更新时返回 204，主窗和独立预览复用同帧的 JPEG。实时图最长边 1280 像素，`/frame`、`/pinned`、原图识别和框选坐标使用采集分辨率。收起普通页面的监看栏或最小化窗口会暂停该窗口的请求，其他可见画布可继续预览。使用开发构建启动时，逐帧处理的 `video_hub`、`image`、`zune-jpeg` 及负责眼睛模板匹配的 `vision_ops` 启用单包编译优化。
- 默认 Windows CI 会运行预览行为回归。本地可在仓库根目录运行 `npm.cmd --prefix frontend test` 和 `cargo test --manifest-path tauri-shell/Cargo.toml --test preview_cadence`。前端用虚拟时钟检查 30 FPS 请求节奏、收起停表与在途取消。宿主用 1080p 合成源验证无人观看时编码计数保持不变、双窗口同帧共享编码，以及恢复预览时只交付最新帧。
- 在空闲的 Windows 主机运行 `cargo test --manifest-path tauri-shell/Cargo.toml --test preview_cadence -- --ignored --nocapture` 可执行性能验收。1080p 的 30 和 60 FPS 两种输入各自预热 5 张不同 JPEG，再测量 4 秒。每档协议交付率低于 20 张不同帧/秒时测试失败，同时输出进程 CPU 用量（单核为 100%）。真机验收可用同一运动场景观察应用与 WebView2 的 CPU 占用、显示流畅度和风扇表现。
- 主窗关闭触发网关排空。排空失败时主窗保留并显示错误，硬件任务准入保持关闭。更新偏好保存在数据目录。当前 Tauri 构建尚未接入经签名的更新源，安装入口会返回 `UPDATE_UNAVAILABLE`，可从发行页手动获取更新。
- 主窗配置为 `decorations: false` 和暗色背景 `#0e1218`（独立预览使用暗色主题和 `#0c0f14` 背景），以免 Windows 浅色原生标题栏或缩放期间的未合成白边露在深色界面上。顶栏空白处与左上品牌区通过 `frontend/src/desktop/window-chrome.ts` 的 `windowDragStart` 触发宿主命令 `window.*`（`host/windows.rs` 的 `apply_main_chrome`）完成拖动与双击切换最大化，右侧按钮负责最小化、最大化和关闭，WebView 不需要窗口插件权限。前端 `styles.css` 中的 `-webkit-app-region` 仅限定在 `.desktop-shell:not(.tauri-shell)` 下供 Electron 宿主使用，避免 WebView2 在拖动缩放或切换倍率时反复重算非客户区拖动区域导致高延迟。`window.*` 只有主窗可以调用，独立预览和手柄浮窗会被拒绝。主窗界面倍率通过 `prefs.save` 保存，先校验并在窗口线程即时应用变更后的倍率，再在工作线程原子写盘（写盘失败时回滚窗口倍率）。关闭按钮调用 `window.close`，与系统关闭相同，由 `CloseRequested` 拦截并进入排空。边缘缩放、`Win+方向键` 贴靠和窗口阴影由 Tauri 无边框窗口提供，但自绘的最大化按钮不会弹出 Win11 贴靠布局。真机物理鼠标拖动、跨 DPI 显示器拖动、标题栏右键系统菜单及最大化后的工作区边界仍需在交互式桌面实机确认。独立预览窗保留原生标题栏，并使用深色主题。


### OCR 资源加载

`ocr/` 文件夹的查找顺序为应用可写数据目录、Tauri 只读资源目录、可执行文件同级目录。每个位置需提供同一套 `det.onnx`、`rec.onnx`、`dict.txt` 和 `onnxruntime.dll`。默认发布包完成部署，开发者可在应用数据目录提供兼容的模型和运行库。缺失或初始化失败可在「日志」查看。TID 可在任务配置中独立开启识别校验。

仓内 `resources/ocr-dict.txt` 为锁定识别模型的 `metadata_props.character` 原始 UTF-8 字节。Windows x64 CPU 运行时从清单锁定的 Microsoft NuGet 包提取。手动部署 DirectML 发行版时同时提供它所需的 `DirectML.dll`，并在目标机器用实际采集画面验收。

键位持久化沿用 `controller-keymap.json`，默认键位对齐 PySide6 版（`A/B/X/Y`=`L/K/I/J`、`L/R/ZL/ZR`=`G/T/F/R`、左右摇杆按下=`Q/E`、`+`/`-`=`+`/`-`（同时兼容小键盘）、截图/HOME=`Z/C`、左摇杆=`W/S/A/D`、右摇杆=方向键、十字键默认未绑定）。100×100 手柄浮窗关闭阴影并调用 `DwmSetWindowAttribute` 禁用 Windows 11 边框与圆角，不再挂接全局原生菜单栏（无框透明与实机按键手感仍需交互式桌面实机确认）。主窗在正常关闭时保存位置和大小，重启会按当前显示器工作区和 DPI 进行恢复。排空首次失败保留告警和窗口，再次关闭会尝试恢复日志刷盘。设备及后台任务已释放后，可以确认退出。初次归中失败仍保留在排空结果中。

宿主集成测试 `second_close_retries_recoverable_log_flush` 用同名文件阻止创建日志目录，在关窗前生成虚拟串口日志。移除该文件后，再次关窗应写出会话日志。
