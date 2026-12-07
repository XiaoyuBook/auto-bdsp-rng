# T01 离线黄金语料

语料覆盖 BDSP 核心迁移的 A-core、B、C、D 及各模块输入。每份 JSON 的 `source` 指向参考入口，提交和版本在 [MANIFEST.json](MANIFEST.json)。PySide6 是已验证的实机基准。Electron 来源的值记录归档实现的离线输出。测试注入的帧、时钟、OCR 文本、串口和服务响应随案例保存。基准顺序见 [迁移规范](../../docs/RUST_TAURI_ARCHITECTURE.md) §1.1、§4、§5、§7.1。

## 提取与自检

在项目根目录运行。参考环境为 Windows、Python 3.12、NumPy 2.3.5、OpenCV 4.10.0、PySide6 6.11.2、pytest 8.4.2、Node 24.18.0。Python 环境还需要归档模块的常规导入依赖 Pillow、pyserial、pywin32 等。依赖齐备时提取全程离线，无需采集卡、COM 口或 OCR 模型。

```powershell
python -B crates/test_corpus/extractors/extract_all.py
python -B crates/test_corpus/verify_corpus.py
```

提取器默认从当前仓库的两个已初始化子模块读取固定 Git 对象。可用 `--submodule-root` 指向另一检出中已有两份对象的 `third_party`，并使用那个项目检出的 `.venv` 运行。提取器在临时目录运行归档代码，退出时删除临时内容。

```powershell
$python = 'D:/project/auto-bdsp-rng/.venv/Scripts/python.exe'
$thirdParty = 'D:/project/auto-bdsp-rng/third_party'
& $python -B crates/test_corpus/extractors/extract_all.py --submodule-root $thirdParty
& $python -B crates/test_corpus/verify_corpus.py
$replay = Join-Path $env:TEMP ('bdsp-corpus-' + [guid]::NewGuid())
& $python -B crates/test_corpus/extractors/extract_all.py --submodule-root $thirdParty --output $replay
& $python -B crates/test_corpus/verify_corpus.py --against $replay
Remove-Item -LiteralPath $replay -Recurse
```

## 模块输入和期望

| 文件 | 输入与归档输出 |
| --- | --- |
| [blink_40_seed.json](rng/blink_40_seed.json) | 40 次玩家眨眼的分数、时间戳、单眨和双眨、量化间隔、求解状态。归档返回最后一个眨眼对应 RNG 调用前的状态。 |
| [blink_64_munchlax.json](rng/blink_64_munchlax.json) | 64 次小卡比兽分数及间隔、求解状态、到达时间、调度滞后。采集回推和运行时 Counter 各用归档自己的时间公式。 |
| [blink_reidentify.json](rng/blink_reidentify.json) | 普通 7 眨、单宝可梦噪声 20 眨、提示窗落空后以 `1_000_001` 排他上界命中 `1_000_000`。普通和噪声的 `searchMax` 单位分别为绝对上界和窗口长度。 |
| [first_blink_entry_diff.json](actions/first_blink_entry_diff.json) | 由 `main_window.py` 取出各玩家入口的预热规则，向归档受控采样函数输入相同的分数和帧时钟。`0.5`、`1.0`、`1.01` 秒覆盖舍弃前后和边界。 |
| [easycon_protocol_and_keepalive.json](controller/easycon_protocol_and_keepalive.json) | `SwitchReport` 大小写无关十六进制串、波特率回退、AMIIBO 应答、双摇杆角度、全松开及保活进度。慢写双按和接管命令来自 Electron 设备适配层，实际字节由归档 EasyCon 编码。 |
| [pokefinder_vectors.json](rng/pokefinder_vectors.json) | 归档的 PokeFinder 兼容生成器、ID、Delay 算法和 Electron IV 反推、分组匹配。筛选用 RPC 行上的能力值是显式测试输入。`take` 设值时保留搜索结果前几项。 |
| [ecs_and_il_vectors.json](scripts/ecs_and_il_vectors.json) | 仓内五个脚本用归档原生解释器执行，输出等待、执行位置及虚拟串口字节。`.IL` 使用数值像素和注入文字，方法 107 输入 `皮卡`、置信度 `0.75` 得到 `50`。D 包含原生暂停热改与不执行的视觉分支。 |
| [legacy_config_and_delay_qsettings.json](config/legacy_config_and_delay_qsettings.json) | Project_Xs 配置往返。临时 INI 中保存脱敏的 `delay_profiles_json`，包括一项损坏回退，以 `AutoRngPanel` 键及格式为准。GB18030/CRLF 是固定 UTF-8 仓库脚本的转换件，原件和转换件都带 SHA-256。 |
| [tid_and_hunt_golden.json](scenarios/tid_and_hunt_golden.json) | Electron TID 的准点、四种迟到和历史清理，PySide6 的判闪、唯一反查闪光、缩放自愈、OCR 扩框与御三家定拍。TID 取名后 OCR 的四个结果来自 §4.13 迁移契约。 |
| [pixel_and_ncc_vectors.json](vision/pixel_and_ncc_vectors.json) | 按平面保存字节、宽高、步幅和裁剪坐标。期望由 OpenCV 转换得出。低纹理拒绝来自 §4.5，旧 OpenCV 原始值同时保留。 |

时间单位由键名给出。`frameScoreColumns` 指定行布局 `[timestampSec, score]`，脚本报文行为 `[atMs, packetHex]`，等待行为 `[atMs, durationMs]`。数值数组中的通道顺序由格式字段给出。Seed 状态输出为两个 16 位或四个 8 位十六进制文本字，避免跨语言 JSON 整数截断。事务内循环及条件由脚本执行轨迹的 `line`、`action`、`loops` 表达。

## 采用的版本行为

- 保活采用 PySide6 的 `L 100 ms`。Electron `automation-controller.cjs` 使用 `L 50 ms`。7、20、40、64 眨分别触发 0、1、3、6 次。
- 手动测种和配置试测保留首眨。自动定点的测种脚本起步、直接捕获、校正以及自动 TID 舍弃采样开始后 `<=1.0 s` 的首个眨眼。
- 自动普通校正的归档上限是 100 万帧，包含该帧。Electron 手动校正的基准 Seed 与命中 Adv 兼容行为在 `capture-service.test.cjs`。
- A-core 使用 `c2f8a8f` 的慢写队列与接管回归。一次已发 HOME 按下后，接管下一份报告为中立，其余队列作废。接管后手动通道待显式启用。
- Electron 保留四个 TID 迟到检查点和按 `runId + round` 管理历史归属。PySide6 自动 TID 默认取名后交给玩家核对，旧 OCR 位于单独的 Delay 校准流程。迁移增加可选屏幕校验。
- 静态正向生成和 8 种 Delay 值取自 PySide6。能力范围、重叠 `matchedGroups`、玫瑰公园同组搜索使用 Electron 兼容行为。
- 判闪和御三家两次定拍沿用 PySide6，保留 Electron 反查唯一闪的 `reverseGuard` 证据和原地停机行为。御三家超过 150 ms 的两处迟到样本以 200 ms 注入。
- PySide6 原生解释器默认读取 UTF-8/BOM。迁移资产导入同时覆盖 UTF-8 和 GB18030/CRLF。新视频层的 BGRA、YUY2、NV12 输入以 OpenCV 数字对拍。

## 仓内图像与实机缺口

- 固定资产提交包含 7 个游戏内图像标签、Electron 界面截图、物种图标和洞穴示例静帧。洞穴 JPEG 实测 1280×720，前端示例后端声明的 1920×1080 用于模拟源坐标。当前 Git 树的 `image/` 无文件，未发现跟踪的 `.onnx` 或游戏视频文件。Project_Xs 子模块固定提交包含 23 个眼睛模板、`Nursery.png`、`Repel.png` 和对应配置。[图像标签](../../script/ImgLabel) · [桌面截图](../../frontend/screenshots) · [洞穴示例](../../frontend/public/sample/frame-cave.jpg)
- PySide6 归档保留眼睛框选教程图 `docs/assets/guide-eye/screenshot.jpg`（1586×1280）、笔记页教程图 `docs/assets/guide-ocr/notes.jpg`（1280×720）、桌面界面截图和三个打包用自定义眼睛模板。
- T03 需提供有相对时间戳的真实 1920×1080 玩家与小卡比兽视频、红字笔记页与能力页原始连续帧（含扩框和 OCR 掉位）、连续两帧 Switch 放大框及退出帧、御三家白底对话框和两次定拍录像。TID 屏幕校验还需要结束页匹配、不符、读不清的样本及真实检测/识别 ONNX 模型。
- 用采集卡确认颜色范围、对焦和帧率变化，用 EasyCon 确认握手、AMIIBO 和掉线情形，用游戏画面校准 NCC 低纹理阈值及 OCR 行为。离线报告只覆盖 JSON 中标明的参考输入与观察值。
