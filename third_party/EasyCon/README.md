# EasyCon reference snapshot

本目录保留主线测试、行为规格和硬件验证文档直接引用的 EasyCon 1.6.3 C# 参考源码，以及许可证和版本元数据。完整上游源码、图片、OCR 模型、固件、驱动、构建产物和其他资源已归档在本地 Git 分支 `archive/easycon`，可用以下命令恢复原始目录：

```powershell
git restore --source archive/easycon -- third_party/EasyCon
```

归档来源树对象：`4100f76a528db4926004c11b695d4fb2333caa4b`

保留的参考文件路径如下：

- `src/EasyCon.Core/Config/KeyMappingConfig.cs`，前端虚拟手柄默认键位测试
- `src/EasyCon.WinInput/LowLevelKeyboard.cs`，键盘捕获行为规格和回归夹具
- `src/EasyCon.WinInput/KeyBinder.cs`，键位注册行为规格和回归夹具
- `src/EasyCon2/App/EasyConForm.cs`，活动 Esc 行为规格和回归夹具
- `src/EasyCon2.Avalonia.Core/VPad/VPadOverlay.axaml.cs`，浮窗行为规格
- `src/EasyCon2.Avalonia.Core/VPad/VPadService.cs`，开窗时序行为规格
- `src/EasyCon.Device/NintendoSwitchPriv.cs`，报告发送时序行为规格
- `Directory.Build.props`，`crates/test_corpus/MANIFEST.json` 使用的版本来源

这些文件仅作兼容性和行为对照。主线程序使用 Rust/Tauri 实现，不依赖 EasyCon 的 .NET 构建产物。

EasyCon is distributed under the GNU General Public License v3.0. See [LICENSE](LICENSE).
