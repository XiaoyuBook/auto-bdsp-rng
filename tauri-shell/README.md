# Windows Tauri 宿主

在仓库根目录使用 PowerShell。需要 Microsoft C++ Build Tools、Rust 1.97.1、Node.js/npm 和 WebView2 Runtime。

```powershell
git submodule update --init third_party/Project_Xs_CHN
npm.cmd --prefix frontend ci
npm.cmd --prefix frontend run build
cargo test --locked -j 2 --manifest-path tauri-shell/Cargo.toml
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

先按上节构建前端，再用下面的命令从当前源码启动。前端依赖变更后可通过 `npm.cmd --prefix frontend ci` 同步锁定版本。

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

正式宿主按实际数据目录打开 `.bdsp-host.lock` 并一直持有 Windows 独占句柄。重复启动会在创建网关前提示所用目录，关闭提示后退出本次启动。空标记文件可复用，不作为上次运行仍存活的依据。不同目录分别持有句柄。

宿主依次在 Tauri 资源目录、可执行文件同级目录和开发工作区查找 `script/` 与 Project_Xs 只读配置。脚本目录缺失会中止启动。旧配置可缺省，用户配置仍保存在数据目录。真实采集卡、实体手柄、中文输入法组合态和跨显示器切窗需在交互式 Windows 桌面验收。

## 前端与服务接线

- 前端将 `request(cmd, payload)` 映射为 `invoke('host_request', { command: cmd, payload })`，将 `openPreview()` 映射为 `preview.open`。订阅 `backend-event` 后调用 `invoke('host_snapshot')`，使用 `sessionEpoch`、`watermarks` 和 `cursors` 去重。键盘状态另带宿主采样序号 `controller.keyboard.state.revision`，快照和广播取较新值。旧格式缺少序号时，遇到冲突最多补读一次快照。原生 DOM 探针通过 `host_input` 上报指针取消。控制态下，主窗普通页面、编辑控件、对话框、预览与外部应用遵循同一实体键映射。打字或改键前可显式切到待机，随后手动恢复控制。摇杆取消也可调用 `controller.release`。
- 主窗、独立预览和手柄浮窗按各自的权限白名单调用宿主命令。剪贴板和打开文件分别使用 `host.writeClipboard` 与 `host.pickFile`。文件框取消返回 JSON `null`。网关保存框在打开期间阻止键盘手柄误触。
- Windows 预览地址使用 `http://bdsp-preview.localhost/live/<generation>`、`frame/<generation>/<frameId>`、`pinned/<generation>/<frameId>` 或 `draft/<draftId>`。`live` 和 `frame` 返回 JPEG，`pinned` 和 `draft` 返回 PNG。`live` 的 200 响应带帧号、序号、代数和原尺寸。打开或重连会改变视频代数，旧代定格返回 `409 FRAME_EXPIRED`。模板草稿由核心编辑会话管理。已保存的搜图标签随 `labels.list` 或 `labels.save` 返回原尺寸 PNG data URL，不占用视频预览并发名额。`labels.*` 业务命令仅主窗可调用。
- 主窗 OCR 和搜图标签用 `devices.beginFrameEdit` / `devices.endFrameEdit` 管理实时原图。宿主按 WebView 标签隔离保留清单。独立预览和监看请求只取 JPEG，迟到的普通请求不会清理编辑原图。请求参数、快照释放和错误码见[视频和坐标](../frontend/BACKEND_CONTRACT.md#4-视频和坐标框选精度依赖此约定)。
- Tauri 的可见画布以 30 FPS 为目标。`/live/<generation>?after=<上次帧序号>` 在源帧未更新时返回 204，主窗和独立预览复用同帧的 JPEG。实时图支持可选 `maxEdge` 档位参数（`480`/`640`/`800`/`960`/`1280`，缺省 1280，非法返回 400），多窗共存时按当前最大档位共享编码；`/frame`、`/pinned`、原图识别和框选坐标仍使用采集分辨率。收起普通页面的监看栏或最小化窗口会暂停该窗口的请求，其他可见画布可继续预览。使用开发构建启动时，逐帧处理的 `video_hub`、`image`、`zune-jpeg` 及负责眼睛模板匹配的 `vision_ops` 启用单包编译优化。
- 独立预览收到关闭请求后隐藏并启动五分钟空闲计时，计时期间重开会秒开并取消旧计时。五分钟后仍隐藏才销毁 WebView，释放进程内存。隐藏、移动和缩放会记住本次运行的窗口几何，销毁后按同一几何并结合当前显示器工作区重建，置顶偏好继续沿用会话设置。
- 默认 Windows CI 会运行预览行为回归。本地可在仓库根目录运行 `npm.cmd --prefix frontend test` 和 `cargo test --manifest-path tauri-shell/Cargo.toml --test preview_cadence`。前端用虚拟时钟检查 30 FPS 请求节奏、收起停表与在途取消。宿主用 1080p 合成源验证无人观看时编码计数保持不变、双窗口同帧共享编码，以及恢复预览时只交付最新帧。
- 在空闲的 Windows 主机运行 `cargo test --release --locked --manifest-path tauri-shell/Cargo.toml -- --ignored --nocapture --test-threads=1 bench`，测量事件转发空闲唤醒、实时请求成本及协议交付率。`preview_cadence` 对 1080p 的 30 和 60 FPS 输入各预热 5 张不同 JPEG，再各测 3 轮，每轮预览 4 秒、停取 1 秒。任一轮交付率低于 20 张不同帧/秒或停取仍编码时测试失败。进程 CPU 用量按单核 100% 计算。真机验收可用同一运动场景观察应用与 WebView2 的 CPU 占用、显示流畅度和风扇表现。
- 上述命令还运行 `bench_webview_memory`，需交互式桌面、已构建的前端、WebView2 和 Windows CIM 进程及 GPU 计数器。基准使用独立配置和浏览器目录、合成视频和待机手柄，通过非激活窗口测量首绘、交互和 20 次开关后的进程树内存。OCR 资源目录沿用[网关基准](../crates/bdsp_core_gateway/README.md#验证)。
- 主窗关闭触发网关排空。排空失败时主窗保留并显示错误，硬件任务准入保持关闭。更新偏好保存在数据目录。当前 Tauri 构建尚未接入经签名的更新源，安装入口会返回 `UPDATE_UNAVAILABLE`，可从发行页手动获取更新。
- 主窗配置为 `decorations: false` 和暗色背景 `#0e1218`（独立预览使用暗色主题和 `#0c0f14` 背景），以免 Windows 浅色原生标题栏或缩放期间的未合成白边露在深色界面上。顶栏空白处与左上品牌区通过 `frontend/src/desktop/window-chrome.ts` 的 `windowDragStart` 触发宿主命令 `window.*`（`host/windows.rs` 的 `apply_main_chrome`）完成拖动与双击切换最大化，右侧按钮负责最小化、最大化和关闭，WebView 不需要窗口插件权限。`window.*` 只有主窗可以调用，独立预览和手柄浮窗会被拒绝。主窗界面倍率通过 `prefs.save` 保存，先校验并在窗口线程即时应用变更后的倍率，再在工作线程原子写盘（写盘失败时回滚窗口倍率）。关闭按钮调用 `window.close`，与系统关闭相同，由 `CloseRequested` 拦截并进入排空。边缘缩放、`Win+方向键` 贴靠和窗口阴影由 Tauri 无边框窗口提供，但自绘的最大化按钮不会弹出 Win11 贴靠布局。真机物理鼠标拖动、跨 DPI 显示器拖动、标题栏右键系统菜单及最大化后的工作区边界仍需在交互式桌面实机确认。独立预览窗保留原生标题栏，并使用深色主题。


### OCR 资源加载

`ocr/` 文件夹的查找顺序为应用可写数据目录、Tauri 只读资源目录、可执行文件同级目录。每个位置需提供同一套 `det.onnx`、`rec.onnx`、`dict.txt` 和 `onnxruntime.dll`。默认发布包完成部署，开发者可在应用数据目录提供兼容的模型和运行库。缺失或初始化失败可在「日志」查看。自动 TID 取名完成后由玩家人工核对，旧的屏幕 OCR 校验配置不会启用识别流程。

仓内 `resources/ocr-dict.txt` 为锁定识别模型的 `metadata_props.character` 原始 UTF-8 字节。Windows x64 CPU 运行时从清单锁定的 Microsoft NuGet 包提取。手动部署 DirectML 发行版时同时提供它所需的 `DirectML.dll`，并在目标机器用实际采集画面验收。

键位持久化沿用 `controller-keymap.json`，默认键位取自原生 EasyCon 的 `KeyMappingConfig`（`A/B/X/Y`=`L/K/I/J`、`L/R/ZL/ZR`=`G/T/F/R`、左右摇杆按下=`Q/E`、`+`/`-`=小键盘加/减（已保存的旧符号键名保留原映射）、截图/HOME=`Z/C`、左摇杆=`W/S/A/D`、右摇杆=方向键、十字键默认未绑定）。100×100 逻辑像素的手柄浮窗移除 Win32 标题栏、菜单和窗口边框，关闭阴影，窗口四角可透出桌面。启用时外壳为红蓝原色，待机时外壳降饱和、变暗，两种状态均可盖住背后的窗口文字。构建前端后，运行 `node frontend/scripts/verify-pad-pixels.mjs` 可用 Edge 核对两种状态的透明轮廓和不透明外壳。跨显示器 DPI 切换、桌面合成与实机按键手感仍需交互式桌面确认。主窗在正常关闭时保存位置和大小，重启会按当前显示器工作区和 DPI 进行恢复。排空首次失败保留告警和窗口，再次关闭会尝试恢复日志刷盘。设备及后台任务已释放后，可以确认退出。初次归中失败仍保留在排空结果中。

Tauri 主窗主动打开时调用 `controller.openGamepad` 并传 `{ "enableKeyboard": true }`。普通设备菜单直接发起开窗。宿主先登记窗口代数和首帧水位，再核对串口和租约并启用输入，采样开窗状态后创建和显示隐藏窗。自动显示录制浮窗传 `false`，沿用先前模式。早期手动入口的空载荷 `{}` 仍表示主动打开。`first_mapped_key_on_pad_presentation_obeys_open_intent` 在浮窗首次显示的回调内触发按键并核对首份成功写出的模拟串口报告。

手柄松键回归可在仓库根目录运行 `cargo test --locked --manifest-path tauri-shell/Cargo.toml --lib legacy_pad_release_matches_wire_and_never_replays_an_old_tap`。测试用归档 PySide6（`4aeb226`）和 EasyCon 编码器的六帧报文校验组合键逐个释放，再模拟一次按下、松开积压三秒。恢复分发后，到下一次新输入为止只允许中立报文。该用例核对主机串口输出，Switch 端响应时间仍需实机测量。

排查 PAD-01 时，在连接空闲的情况下打开手柄，保持本应用前台轻点 `L` 和 `Esc`。若窗口仍在，切到其他普通应用再轻点两键，回到「完整日志」核对同一 `padGeneration`。`pad.hook` 报告原生回调在主窗、浮窗、外部或空前台首次观察到的类别。`pad.dom` 仅统计验收映射键和关闭快捷键到达主窗或浮窗的次数。系统层与页面层都只记分类，无键值、扫描码、外部应用名或输入文本。

PAD-01 已纳入常规 Windows 宿主测试。可在仓库根目录运行 `cargo test --locked --manifest-path tauri-shell/Cargo.toml --lib pad01_first_escape_closes_and_stale_repeats_preserve_reopened_pad` 单独复验。隐藏的本地 WebView2 发出关闭请求，第一下必须销毁窗口句柄。随后重开浮窗，再发上次的请求，新窗应继续控制。测试从应用内设备入口和外窗钩子回调分别送入 C、L、P，检查模拟串口上的 HOME、A 与归中。

前端常规 `npm test`（在 `frontend` 目录运行）检验第一下 Esc 到关闭请求的窗口脚本。在可投递可信浏览器按键的桌面，可另运行 `cargo test --locked --manifest-path tauri-shell/Cargo.toml --lib hidden_webview_closes_on_first_escape_and_filters_mapped_text -- --ignored --nocapture` 验证浏览器输入至关窗全程。该用例先确认未绑定的 P 能进入测试文本框。

Windows 跨进程键盘验收可用 `cargo test --manifest-path tauri-shell/Cargo.toml --test physical_keyboard -- --ignored --exact physical_keys_in_external_edit --nocapture`。切到英文输入，主动点进独立测试窗，按窗口标题提示操作。控制态下 `L` 驱动模拟串口的 A，`P` 输入到编辑框。待机时两键均可输入。测试随后恢复控制态，检查在编辑框仍有焦点时按实体 `Esc` 能触发关闭回调。关闭后两键均可输入。编辑框的累计文本依次为 `p`、`plp`、`plpp`、`plpplp`。默认测试只验证隐藏编辑框的进程归属和可读性，实际键盘验收需要操作者参与。

宿主集成测试 `second_close_retries_recoverable_log_flush` 用同名文件阻止创建日志目录，在关窗前生成虚拟串口日志。移除该文件后，再次关窗应写出会话日志。
