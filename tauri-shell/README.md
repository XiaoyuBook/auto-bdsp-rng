# Windows Tauri 宿主

在仓库根目录使用 PowerShell。需要 Microsoft C++ Build Tools、Rust 1.97.1 和 WebView2 Runtime。

```powershell
cargo test --manifest-path tauri-shell/Cargo.toml
cargo clippy --manifest-path tauri-shell/Cargo.toml --all-targets -- -D warnings
cargo run --manifest-path tauri-shell/Cargo.toml
```

默认配置嵌入 `bootstrap`。在启动页点击「播放彩条」，观察帧序号递增，然后试用「定格」「继续预览」「独立预览」和「停止」。悬浮手柄可从启动页或开发菜单打开，默认使用 100×100 逻辑像素、无边框和置顶。关闭入口包括浮窗按钮、开发菜单与 `Ctrl+Esc`。钩子安装与卸载、输入态与租约切换、DPAPI、协议和更新排空由 Windows 测试覆盖。实体手柄、中文输入法组合态和跨显示器实际切窗仍需在交互式桌面验收。

## 前端与服务接线

- `run_with_setup(context, setup)` 在创建主窗口前运行回调。用 `app.state::<HostState>().attach_core(core, controller)` 挂入 `CoreHost` 适配器与生产 `ControllerPort`。适配器分发业务命令和更新服务命令，同时处理紧急停止、停录与关窗排空。通过 `app.emit(BACKEND_EVENT, payload)` 发布现有 `BackendEvent` 形状的数据。
- 前端适配器将 `request(cmd, payload)` 映射为 `invoke('host_request', { command: cmd, payload })`，将 `openPreview()` 映射为 `preview.open`。订阅 `backend-event` 后调用 `invoke('host_snapshot')`，按切片序号丢弃快照已包含的增量。原生 DOM 探针通过 `host_input` 上报输入框、IME 与指针取消。摇杆取消也可调用 `controller.release`。
- `host_request` 直接处理 `preview.prefs.*`、`controller.*Keyboard`、`controller.standby`、`controller.*Gamepad`、`controller.*Keymap`、`pad.*` 和 `app.getInfo/openLogs/openGuide/openRelease`。原生剪贴板和打开文件分别使用 `host.writeClipboard` 与 `host.pickFile`。文件框取消返回 JSON `null`。调用网关中的保存框时也需持有 `HostState::block_modal()` 的守卫。
- 调用 `app.state::<ProtocolState>().capture()` 接入共享视频会话，调用 `preview_reader()` 可持有持续预览订阅。Windows 地址使用 `http://bdsp-preview.localhost/live/<generation>`、`frame/<generation>/<frameId>`、`pinned/<generation>/<frameId>` 或 `draft/<draftId>`。`live` 返回单张 JPEG，`pinned` 和 `draft` 返回 PNG。打开或重连获得新代数，旧代定格返回 `409 FRAME_EXPIRED`。创建草稿后用 `bind_draft` 绑定原帧和代数。
- 通知服务可使用 `DpapiCipher` 和 `WindowsToastSink`。应用内安装由 `UpdateCoordinator::install_and_relaunch` 协调。T26 需提供已验证的更新包、共享 `DrainGate`、冻结重连与手动重新启用的准入，以及当前连接代的归中操作。收到同代回执、全部排空成功且取得一次性安装权后才允许重启。

## React 与分发准备

构建 `frontend` 后，从 `tauri-shell` 目录用 Tauri 2 CLI 的 `--config tauri.frontend.conf.json` 选择 `../frontend/dist`。可叠加 `--config tauri.nsis.conf.json` 构建 NSIS 候选包。便携候选以 `cargo build --release --features custom-protocol` 生成的 EXE 为基础，分发时需一起验证 WebView2 与 T26 生产运行资源。默认配置保持 `bootstrap` 和关闭打包，便于独立测试。React 接线、更新签名及分发包仍由 T26/T28 和发布验收完成。
