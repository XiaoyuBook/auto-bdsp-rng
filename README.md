<p align="center"><img src="docs/assets/app-icon.png" alt="" width="96"></p>

# 珍钻复刻自动乱数

面向《宝可梦 晶灿钻石／明亮珍珠》的免费开源 Windows 工具。从游戏画面识别眨眼恢复 Seed，搜索定点或训练家 ID，再通过伊机控执行脚本。定点查询和个体值计算也可以离线使用。

**玩家下载** · [Windows x64 正式版 v3.4.5](https://github.com/XiaoyuBook/auto-bdsp-rng/releases/tag/v3.4.5) · [v3.4.5 使用指南](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/v3.4.5/docs/USAGE.md)

在 Release 页的 **Assets** 中下载 `auto-bdsp-rng-v3.4.5-windows-x64.zip`，完整解压后运行 **珍钻复刻自动乱数.exe**。PySide6 版已停止维护，最终源码、测试、打包工具和旧版指南一起保存在 [archive/pyside6](https://github.com/XiaoyuBook/auto-bdsp-rng/tree/archive/pyside6)。

## 运行主线桌面应用

`main` 的桌面入口是 Rust + Tauri。首次构建时在仓库根目录运行：

```powershell
git submodule update --init --recursive third_party/Project_Xs_CHN
npm.cmd --prefix frontend ci
npm.cmd --prefix frontend run build
cargo run --locked --manifest-path tauri-shell/Cargo.toml
```

无外设可在最后一条命令末尾加 `-- --synthetic`，试用合成相机和虚拟串口。Windows x64 便携包与 NSIS 安装包由 `.\scripts\package-tauri-windows.ps1` 构建。[构建与启动参数](tauri-shell/README.md) · [使用指南](docs/USAGE.md) · [QQ 通知设置](docs/QQ_BOT_SETUP.md)

实机行为以经验证的 [PySide6 归档](https://github.com/XiaoyuBook/auto-bdsp-rng/tree/archive/pyside6) 为基准。Tauri 候选版需在真实 Switch、采集卡和伊机控上独立验收。[Electron/C++ 归档](https://github.com/XiaoyuBook/auto-bdsp-rng/tree/archive/electron-cpp) 供查阅旧实现和回放历史用例。[实机验收安排](docs/RUST_TAURI_ARCHITECTURE.md#phase-5--分发与实机验收)

V5b 新帧唤醒、判闪环和 OCR 预热的离线回放矩阵见[验证记录](docs/records/V5B_VALIDATION.md)。HW-05、HW-08、HW-09、HW-12 仍需真实设备复测。

## 反馈与致谢

反馈问题时请注明 PySide6 正式版版本号或 Tauri 构建的源码提交。请附复现步骤、设备型号和对应轮次的日志，画面识别问题也请注明游戏语言和分辨率。[问题反馈](https://github.com/XiaoyuBook/auto-bdsp-rng/issues) · [正式版更新记录](CHANGELOG.md) · [感谢支持](SPONSORS.md)

项目采用 [GPL-3.0-or-later](LICENSE.txt)。眨眼测种参考 [Project_Xs](https://github.com/Lincoln-LM/Project_Xs) 与 [Project_Xs_CHN](https://github.com/HaKu76/Project_Xs_CHN)，定点与个体值计算参考 [PokeFinder](https://github.com/Admiral-Fish/PokeFinder)，脚本和控制器兼容 [EasyCon／伊机控](https://github.com/EasyConNS/EasyCon)。字体和图标的来源及许可见 [MiSans](docs/assets/fonts/README.md) 和[宝可梦图标说明](docs/assets/pokemon/README.md)。
