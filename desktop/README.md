# Auto BDSP RNG 桌面版

需要 Windows x64、Node.js 22.12+ 和 Git。以下 PowerShell 命令从本仓库根目录运行。桌面版支持离线定点查询、个体值计算、视频与 EasyCon 连接、Seed 和 TID 捕获、OCR 测试以及 EasyCon 脚本运行。

## 开发启动

先按[准备原生运行时](#准备原生运行时)取得固定提交的 `auto-poke-rng`，放在本仓库旁边。使用其他路径时，在下面的 `runtime:prepare` 命令中加 `--source <路径>`。

```powershell
git submodule update --init third_party/Project_Xs_CHN
npm.cmd --prefix frontend ci
npm.cmd --prefix desktop ci
npm.cmd --prefix desktop exec --no -- install-electron
npm.cmd --prefix desktop run runtime:prepare -- --build
npm.cmd --prefix desktop run dev -- --build
```

Electron 固定为 `44.4.3`。`npm ci` 安装锁定的 npm 包，`install-electron` 下载并校验 Windows x64 发行版。如果环境无法下载或解压，可使用已经取得的同版本官方 Windows x64 发行目录，目录须包含 `electron.exe`、`version` 及 Electron 和 Chromium 许可文件。

```powershell
npm.cmd --prefix desktop run dev -- --build --electron-dir D:/project/auto-poke-rng/node_modules/electron/dist
```

`dev` 和 `start` 默认加载 `frontend/dist`，加 `--build` 会先构建前端。若需要 Vite 热更新，在一个终端运行 `npm.cmd --prefix frontend run dev`，在另一个终端运行 `npm.cmd --prefix desktop run dev -- --dev`。

主进程在开发环境使用 `desktop/runtime/poke-runtime.exe`，在分发目录使用 `resources/runtime/poke-runtime.exe`。可设置 `$env:AUTO_POKE_RUNTIME` 为实际可执行文件的绝对路径以调试其他构建，调试结束后执行 `Remove-Item Env:AUTO_POKE_RUNTIME`。脚本会从选定 exe 所在目录加载原生依赖。

## 连接设备、捕获和 OCR

1. 从顶部设备状态连接采集卡和 EasyCon。定点查询和个体值计算可以离线运行。Seed 捕获和 OCR 需要视频，运行手柄脚本需要 EasyCon。
2. 在 Seed 配置中选用现有配置或新建配置，再从实时预览框选眼睛范围、截取眼睛模板。框选画布会固定打开时的画面，模板和 OCR 区域都以所选原始帧为准。切换或重连视频源后，请换成最新一帧并重新框选。
3. 选择对应配置并进入游戏中所需画面，再启动 Seed 或 TID 捕获。TID 捕获使用小卡比兽配置，御三家过场有独立配置。
4. 在 OCR 工具中选择识别项目，查看区域提示。对话判闪和御三家战斗提供默认区域，其他项目需先框选。确认画面包含要识别的文字或数值后再测试。

## 自动任务和轮次记录

- **自动定点**：选择目标、条件组和起点，按启动检查配置该起点需要的 Seed 配置、脚本和 OCR 区域。设置单次、指定次数或连续循环后启动。
- **御三家全自动**：选择御三家模式，根据游戏画面配置眼睛范围、匹配阈值和判闪阈值，设置 delay。此模式使用包内测种和反查脚本。
- **自动 TID**：添加六位 Display TID 目标，选择小卡比兽 Seed 配置、测种与取名脚本，再按启动检查运行。错过取名触发帧时按所选轮次规则继续或结束。
- **停止与记录**：点击停止后等待执行端确认。任务页和轮次记录可查看停机原因、候选和关联日志。自动反查唯一匹配星闪或方闪时会结束任务并保留当前画面。

## 准备原生运行时

运行时来源为 [auto-poke-rng 固定提交](https://github.com/XiaoyuBook/auto-poke-rng/tree/da08804018bc4343635bb04756c282c92650f880)。`runtime:prepare` 默认查找本仓的邻仓 `auto-poke-rng`，也可用 `--source` 指定其他路径。脚本校验提交和已跟踪文件，复制 `runtime/bin/Release` 中的 exe、DLL、数据、OCR 模型、本地 VC143 CRT 及配套许可证。

当前主线带有 BDSP 原生补丁，首次准备运行时需使用 `--build`。准备完成后可以重复使用 `desktop/runtime`。`runtime-build.json` 记录源码版本、有效补丁和随包文件的校验值。

```powershell
git clone https://github.com/XiaoyuBook/auto-poke-rng.git ../auto-poke-rng
git -C ../auto-poke-rng checkout --detach da08804018bc4343635bb04756c282c92650f880
```

`--build` 从固定提交创建或重用 `desktop/.runtime-build/` 内的独立源码副本，调用上游 `tools/build-runtime.ps1`。需要 Visual Studio 2022 的 C++ x64 工具、Windows SDK、CMake 3.24+ 和上游构建依赖。脚本从 Visual Studio 安装中查找可重分发的 x64 VC143 CRT。也可通过 `--crt-dir` 指定可重分发的 `Microsoft.VC143.CRT` 目录。

`--build` 在独立源码副本中应用 `desktop/runtime-patches/` 的自动化、脚本、视频和控制器补丁。运行时清单记录合并补丁的 SHA-256，测试包内的补丁副本位于 `resources/runtime/licenses/`。`package:win` 校验运行时是否对应当前补丁。

已有专用源码副本时，可用 `--build --build-checkout <路径>` 复用编译缓存。该目录需位于 `desktop/.test-output/` 下，且已应用当前补丁。脚本在编译前后校验源码内容。

## 构建和验证 Windows 分发包

```powershell
npm.cmd --prefix desktop test
npm.cmd --prefix desktop run build
npm.cmd --prefix desktop run test:electron
npm.cmd --prefix desktop run test:electron -- --devices-only
npm.cmd --prefix desktop run test:electron -- --automation-only
npm.cmd --prefix desktop run package:win
```

`--devices-only` 用原生运行时的合成视频和模拟手柄验证桌面接线。`--automation-only` 验证自动定点和 TID 的捕获启动、任务互斥、停止确认与设备断开。确认实际设备兼容性时，请连接目标采集卡和 EasyCon。

`package:win` 默认重新构建前端，已有对应构建时可加 `--skip-build`。如果使用已有的官方 Electron 发行版，可加 `--electron-dir <目录>`。运行 Electron 回归测试时可将 `AUTO_BDSP_ELECTRON_EXE` 设为相同发行版的 `electron.exe` 路径。

打包从当前提交读取 `script/` 和 `desktop/data/bdsp-starter/`，按相同的相对路径放入 `resources/app/`。御三家固定使用其中的 `seed.ecs` 和 `reverse.ecs`。Project_Xs 的 `configs/`、`images/` 和 `LICENSE` 来自该提交指定的子模块版本。打包前需初始化该子模块。

```powershell
git submodule update --init third_party/Project_Xs_CHN
```

输出为 `desktop/dist/Auto-BDSP-RNG-0.1.0-win-x64/`。分发或移动整个目录，双击其中的 `Auto-BDSP-RNG.exe` 即可启动。目标机器无需安装 Node.js、Python、Visual Studio 或另行部署运行时。再次生成同名分发包前，请移走已有目录。

GitHub Actions 的 **Build Windows Test Package** 需手动运行，产物保存在该次运行的 Artifacts。玩家继续从 [v3.4.5 Release](https://github.com/XiaoyuBook/auto-bdsp-rng/releases/tag/v3.4.5) 下载正式版。

```text
Auto-BDSP-RNG.exe
LICENSE
LICENSES.chromium.html
resources/
  app/
    package.json
    desktop/
    frontend/dist/
    script/
  third_party/Project_Xs_CHN/
  runtime/
    poke-runtime.exe
    runtime-build.json
    licenses/
    ocr-models/
  licenses/
```

对外分发需同时提供对应版本的本仓源码与原生运行时源码，保留目录内许可证和版权声明，并遵循 [Visual C++ 运行时的分发条款](https://learn.microsoft.com/visualstudio/releases/2022/redistribution)。
