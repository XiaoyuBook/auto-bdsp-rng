# Agent 维护规则

## 开发上下文

- 不再使用、创建或维护 `AGENT_PROJECT_CONTEXT.md` 交接笔记，无需在回复中汇报该文件状态。
- 项目实现以实际代码和现有项目文档为准。

## 本地约束

- Windows 环境优先使用 PowerShell 命令和 Windows 路径。
- 修改包含中文的文件前，确认并保留 UTF-8 编码，避免引入乱码。
- `main` 维护 Electron 桌面版（`frontend/`、`desktop/`），保留 Project_Xs、EasyCon 和 PokeFinder 的兼容行为。
- 已停止维护的 PySide6 版保存在 `archive/pyside6`。桌面版需要的共享素材随主线维护。
