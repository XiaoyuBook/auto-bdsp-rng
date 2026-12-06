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

需要 NSIS 候选包时，先完成上述前端构建和子模块初始化，再在 `tauri-shell` 目录调用 Tauri 2 CLI。

```powershell
Push-Location tauri-shell
try {
    cargo tauri build --config tauri.nsis.conf.json
} finally {
    Pop-Location
}
```

NSIS 候选包位于目标目录下的 `release/bundle/nsis/`。现有 `--config tauri.frontend.conf.json` 参数也使用同一份静态前端。安装器、更新签名以及跨机运行需单独验收。

## 启动与无外设验收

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

宿主依次在 Tauri 资源目录、可执行文件同级目录和开发工作区查找 `script/` 与 Project_Xs 只读配置。脚本目录缺失会中止启动。旧配置可缺省，用户配置仍保存在数据目录。可选 OCR 模型和 ONNX Runtime 由网关从数据目录的 `ocr/` 加载，Windows 下需要 `det.onnx`、`rec.onnx`、`dict.txt` 和 `onnxruntime.dll`。模型、真实采集卡、实体手柄、中文输入法组合态和跨显示器切窗均需在交互式 Windows 桌面验收。

## 前端与服务接线

- 前端将 `request(cmd, payload)` 映射为 `invoke('host_request', { command: cmd, payload })`，将 `openPreview()` 映射为 `preview.open`。订阅 `backend-event` 后调用 `invoke('host_snapshot')`，使用 `sessionEpoch`、`watermarks` 和 `cursors` 去重。原生 DOM 探针通过 `host_input` 上报输入框、IME 与指针取消。摇杆取消也可调用 `controller.release`。
- 主窗、独立预览和手柄浮窗按各自的权限白名单调用宿主命令。剪贴板和打开文件分别使用 `host.writeClipboard` 与 `host.pickFile`。文件框取消返回 JSON `null`。网关保存框在打开期间阻止键盘手柄误触。
- Windows 预览地址使用 `http://bdsp-preview.localhost/live/<generation>`、`frame/<generation>/<frameId>`、`pinned/<generation>/<frameId>` 或 `draft/<draftId>`。`live` 和 `frame` 返回 JPEG，`pinned` 和 `draft` 返回 PNG。视频帧响应包含 `X-Frame-Seq` 与 `X-Stream-Gen`。打开或重连会改变视频代数，旧代定格返回 `409 FRAME_EXPIRED`。模板草稿由核心编辑会话管理。
- 主窗关闭触发网关排空。排空失败时主窗保留并显示错误，硬件任务准入保持关闭。更新偏好保存在数据目录。当前 Tauri 构建尚未接入经签名的更新源，安装入口会返回 `UPDATE_UNAVAILABLE`，可从发行页手动获取更新。


### 离线部署 OCR

`ocr/` 文件夹的查找顺序为应用可写数据目录、Tauri 只读资源目录、可执行文件同级目录。每个位置需提供同一套 `det.onnx`、`rec.onnx`、`dict.txt` 和 `onnxruntime.dll`。缺失或初始化失败可在「日志」查看。未配置 OCR 时仍可正常打开界面与使用不依赖 OCR 的流程。TID 可在任务配置中独立开启识别校验。

1. 从 [OCR 清单](resources/ocr-manifest.json) 的固定版本地址下载两份 Apache-2.0 模型。分别重命名为 `det.onnx` 和 `rec.onnx`，使用 PowerShell `Get-FileHash -Algorithm SHA256` 核对清单哈希。
2. 在能联网的准备机安装 Python 的 `onnx` 包。从 `rec.onnx` 提取 UTF-8 字典并校验，保留原有字节与换行。

   ```powershell
   python -c "from pathlib import Path; import onnx; model = onnx.load('rec.onnx'); Path('dict.txt').write_bytes(next(item.value for item in model.metadata_props if item.key == 'character').encode('utf-8'))"
   Get-FileHash -Algorithm SHA256 dict.txt
   ```

3. 按清单下载官方 Windows x64 CPU 运行时，解压 `lib/onnxruntime.dll`。使用 DirectML 发行版时同时放置它所需的 `DirectML.dll`。将所需文件复制到离线机器的任一候选 `ocr/` 目录，重新启动桌面版，再用实际采集画面检查识别。

键位使用兼容 Electron 的 `controller-keymap.json`。主窗在正常关闭时保存位置和大小，重启会按当前显示器工作区和 DPI 进行恢复。排空首次失败保留告警和窗口，再次关闭会尝试恢复日志刷盘。设备及后台任务已释放后，可以确认退出。初次归中失败仍保留在排空结果中。

宿主集成测试 `second_close_retries_recoverable_log_flush` 用同名文件阻止创建日志目录，在关窗前生成虚拟串口日志。移除该文件后，再次关窗应写出会话日志。
