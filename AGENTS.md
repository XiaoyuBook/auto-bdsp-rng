# Agent 维护规则

## 开发上下文

- 不再使用、创建或维护 `AGENT_PROJECT_CONTEXT.md` 交接笔记，无需在回复中汇报该文件状态。
- 项目实现以实际代码和现有项目文档为准；玩家可见流程、时序、重试、兜底与停机规则以[行为规格基线](docs/BEHAVIOR_SPEC.md)为权威契约。重构或改动任何玩家可见行为前，必须先核对对应 `SPEC-xx` 条款，不得擅自更改、删减或引入未约定的隐藏限制。
- 收到实机反馈时，将现象、复现步骤和预期行为记入[实机反馈与回归记录](docs/HARDWARE_VALIDATION.md)。修复时补上回归用例，重构前核对相应条目。收到玩家复测结果后追加构建、日期与实机结论。
- **双重保险（规格注释 + 属性测试）**：新增和修改代码时必须写中文注释。公共接口说明参数单位、状态变化和失败结果；凡涉及时钟边界、租约交接、取消竞态、重试/扩框、兜底保护、状态重置、兼容分支及 `docs/BEHAVIOR_SPEC.md` 中的关键规则，必须在代码对应分支处写明**业务/实机原因与应保持的行为**并标注条款编号（如 `// SPEC-02: ...`），同时配套属性测试或回归用例（验证修复前反例失败、修复后通过），实现“文档 + 源码注释 + 测试”双重保险。
- 在同一提交中同步受影响的接口说明、架构文档、[行为规格基线](docs/BEHAVIOR_SPEC.md)追踪状态、构建命令和使用指南。用实际入口、代码和测试核对示例与默认值，注明需要实机确认的行为。

## 项目约束

- 目标平台为 Windows：项目脚本使用 PowerShell，Windows 环境下优先使用 PowerShell 命令和 Windows 路径。
- 本文件只写对所有机器都成立的规则。开发方式（如 WSL 编辑 + Windows 编译）、同步目标、工具链位置、缓存盘符等本机差异写在不入库的 `CLAUDE.local.md` 中，不写入本文件。
- 修改包含中文的文件前，确认并保留 UTF-8 编码，避免引入乱码。
- `main` 维护 Rust + Tauri 桌面入口与 React 界面，沿用 Project_Xs、EasyCon、PokeFinder 兼容行为。Electron 与专用 C++ 构建链归档在 `archive/electron-cpp`，主线需要的脚本、数据和许可随主线维护。
- 实机行为以 `archive/pyside6` 为基准。Electron 用例仅作离线参考。Tauri 实机结果按设备、候选提交和操作记录，见[验收安排](docs/RUST_TAURI_ARCHITECTURE.md)。
- Rust / Tauri 编译与测试缓存禁止写入系统盘（`C:`）的 `brain/<id>/scratch/` 或临时 worktree 内：默认复用本机 Cargo 配置或 `CLAUDE.local.md` 指定的共享目标目录（如 `F:\_build_cache\cargo-target`）；多 Worker 或子代理需并行隔离编译时，将 `CARGO_TARGET_DIR` 及临时构建目录设在同一非系统盘的 `_build_cache\workers\<任务名>` 下，并在任务或验证完成后立即删除自己创建的临时子目录。
