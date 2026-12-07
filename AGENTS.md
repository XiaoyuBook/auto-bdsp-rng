# Agent 维护规则

## 开发上下文

- 不再使用、创建或维护 `AGENT_PROJECT_CONTEXT.md` 交接笔记，无需在回复中汇报该文件状态。
- 项目实现以实际代码和现有项目文档为准。
- 收到实机反馈时，将现象、复现步骤和预期行为记入[实机反馈与回归记录](docs/HARDWARE_VALIDATION.md)。修复时补上回归用例，重构前核对相应条目。收到玩家复测结果后追加构建、日期与实机结论。
- 新增和修改代码时优先写中文注释。公共接口说明参数单位、状态变化和失败结果，时钟边界、租约交接、取消竞态和兼容分支说明原因及应保持的行为。
- 在同一提交中同步受影响的接口说明、架构文档、构建命令和使用指南。用实际入口、代码和测试核对示例与默认值，注明需要实机确认的行为。

## 本地约束

- Windows 环境优先使用 PowerShell 命令和 Windows 路径。
- 修改包含中文的文件前，确认并保留 UTF-8 编码，避免引入乱码。
- Rust + Tauri 迁移直接在 `main` 开发，沿用 `frontend/` 的 React 界面及 Project_Xs、EasyCon、PokeFinder 的兼容行为。迁移期间保留 Electron 启动入口。旧 Electron 与配套 C++ 的归档分支约定为 `archive/electron-cpp`，切换默认入口的条件见[迁移规范](docs/RUST_TAURI_ARCHITECTURE.md)。
- 已停止维护的 PySide6 版保存在 `archive/pyside6`。桌面版需要的共享素材随主线维护。
