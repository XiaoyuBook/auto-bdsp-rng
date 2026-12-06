<p align="center"><img src="docs/assets/app-icon.png" alt="" width="96"></p>

# 珍钻复刻自动乱数

面向《宝可梦 晶灿钻石／明亮珍珠》的免费开源 Windows 工具。从游戏画面识别眨眼恢复 Seed，搜索定点或训练家 ID，再通过伊机控执行脚本。定点查询和个体值计算也可以离线使用。

**玩家下载** · [Windows x64 正式版 v3.4.5](https://github.com/XiaoyuBook/auto-bdsp-rng/releases/tag/v3.4.5) · [v3.4.5 使用指南](https://github.com/XiaoyuBook/auto-bdsp-rng/blob/v3.4.5/docs/USAGE.md)

在 Release 页的 **Assets** 中下载 `auto-bdsp-rng-v3.4.5-windows-x64.zip`，完整解压后运行 **珍钻复刻自动乱数.exe**。PySide6 版已停止维护，最终源码、测试、打包工具和旧版指南一起保存在 [archive/pyside6](https://github.com/XiaoyuBook/auto-bdsp-rng/tree/archive/pyside6)。

## 测试新版桌面应用

Rust + Tauri 迁移直接在 `main` 开发。Tauri 宿主的默认入口已加载共享的 React 界面，可按源码构建说明试用。仓库继续使用 Electron 入口，待 M3 实机验收通过并经用户确认后再切换。[Tauri 源码构建](frontend/README.md#构建-windows-tauri-桌面应用) · [迁移设计与验收安排](docs/RUST_TAURI_ARCHITECTURE.md)

拿到 Electron 的 Windows x64 测试包后，在独立目录中保留整包文件，运行 **Auto-BDSP-RNG.exe**。自动定点、御三家全自动和自动 TID 可从相应任务页进入。先在顶部连接视频源与伊机控，再按启动检查配置本轮需要的资源。[桌面版使用指南](docs/USAGE.md) · [QQ 通知设置](docs/QQ_BOT_SETUP.md)

从源码运行或打包 Electron 测试版，可按桌面开发说明操作。只开发界面时可直接启动浏览器样例。[Electron 开发与构建](desktop/README.md) · [前端开发说明](frontend/README.md) · [后端契约](frontend/BACKEND_CONTRACT.md)

## 反馈与致谢

反馈问题时请注明使用的是 v3.4.5 还是 Electron 测试包。测试包的源码提交记录在 `resources/licenses/build.json` 的 `sourceRevision`。请附复现步骤、设备型号和对应轮次的日志，画面识别问题也请注明游戏语言和分辨率。[问题反馈](https://github.com/XiaoyuBook/auto-bdsp-rng/issues) · [正式版更新记录](CHANGELOG.md) · [感谢支持](SPONSORS.md)

项目采用 [GPL-3.0-or-later](LICENSE.txt)。眨眼测种参考 [Project_Xs](https://github.com/Lincoln-LM/Project_Xs) 与 [Project_Xs_CHN](https://github.com/HaKu76/Project_Xs_CHN)，定点与个体值计算参考 [PokeFinder](https://github.com/Admiral-Fish/PokeFinder)，脚本和控制器兼容 [EasyCon／伊机控](https://github.com/EasyConNS/EasyCon)。字体和图标的来源及许可见 [MiSans](docs/assets/fonts/README.md) 和[宝可梦图标说明](docs/assets/pokemon/README.md)。
