# Agent 维护规则

## 规则入口

- 玩家可见流程、时序、重试、兜底与停机规则以[行为规格](docs/BEHAVIOR_SPEC.md)为权威契约。改动玩家可见行为或重构相关代码前，先核对对应 `SPEC-xx` 条款，不得擅自更改、删减或引入未约定的隐藏限制。
- 写代码前读[编码规则](docs/CODING_RULES.md)（R.1～R.7），完成前对照本次改动逐条检查。评审和提交说明按编号引用。
- 改配置持久化或自动流程前，按[防御性模式](docs/defensive-patterns/README.md)的路由表读对应页，评审时逐条回答其中的问题。
- 项目实现以实际代码和现行文档为准。`docs/records/` 是历史记录，不作为现行依据。不再使用、创建或维护 `AGENT_PROJECT_CONTEXT.md` 交接笔记。

## 双重保险（规格注释 + 属性测试）

- 新增和修改代码时写中文注释。公共接口说明参数单位、状态变化和失败结果。
- 涉及时钟边界、租约交接、取消竞态、重试/扩框、兜底保护、状态重置、兼容分支及行为规格中的关键规则时，在对应分支写明**业务/实机原因与应保持的行为**，并标注条款编号，如 `// SPEC-02: ...`。
- 同时配套属性测试或回归用例：先确认修复前反例失败，再验证修复后通过。
- 注释写当前行为和原因，不写改动经过、评审过程或“之前/不再”之类的历史叙述。历史写进提交说明或记录。

## 文档分层

每个事实只放一处，其他地方链接过去。常设文档只写现状，历史写进提交说明、缺陷登记或 `docs/records/`。

| 层 | 文件 | 维护方式 |
| --- | --- | --- |
| 规范 | 本文件、[编码规则](docs/CODING_RULES.md) | 规则带编号，能用脚本检查的配门禁（R.6） |
| 评审清单 | [防御性模式](docs/defensive-patterns/README.md) | 从缺陷登记提炼，每条引用缺陷和现有回归，格式与引用由门禁检查 |
| 契约 | [行为规格](docs/BEHAVIOR_SPEC.md) | 逐条拍板确认后修改，同一提交更新第 9 节追踪表 |
| 说明 | [架构](docs/RUST_TAURI_ARCHITECTURE.md)、各目录 README、[后端契约](frontend/BACKEND_CONTRACT.md)、[使用指南](docs/USAGE.md) | 只写现状，随代码在同一提交中同步 |
| 登记簿 | [缺陷登记](docs/DEFECT_REGISTER.md)、[实机记录](docs/HARDWARE_VALIDATION.md) | 一个缺陷或一次反馈一行，按条目更新状态 |
| 记录 | [docs/records/](docs/records/README.md) | 一轮验收、审计或计划一份，结束后冻结，只修失效链接 |
| 决策 | [docs/decisions/](docs/decisions/README.md) | 有被否决的诱人方案时才写，格式由门禁检查 |

- 收到实机反馈时，把现象、复现步骤和预期行为记入实机记录；确认是缺陷的，在缺陷登记中编号，写明最小输入、根因和引入版本。P0、P1 另写一句为什么已有测试没有拦住，以及补了什么防线；属于已有防御性模式的，把编号补进该条。收到玩家复测结果后，追加构建、日期与实机结论。
- 在同一提交中同步受影响的接口说明、架构文档、行为规格追踪状态、构建命令和使用指南。用实际入口、代码和测试核对示例与默认值，注明需要实机确认的行为。
- 指向代码行的链接用函数、类型或测试名作链接文字（R.7）。不提交本机路径、会话链接或未入库文件的引用。

## 门禁

- `node scripts/verify-docs.mjs` 检查链接、行号锚点、SPEC 追踪、决策与防御性模式的格式和常设文档体积。`scripts/test-affected.ps1` 每次都会运行它，CI 另有不受路径过滤的文档门禁。整个目录都未跟踪时，其中的文件 `git add` 后才检查。基线 `scripts/verify-docs.baseline.json` 只减不增，用 `--prune` 清理失效条目。
- 常设文档超过 `scripts/doc-budgets.json` 的上限时，先把不属于这一层的内容移走或精简；确需扩容时，在同一提交中提高上限并写明理由。
- 可选的提交前检查：`git config core.hooksPath .githooks`。

## 项目约束

- 目标平台为 Windows：项目脚本使用 PowerShell，Windows 环境下优先使用 PowerShell 命令和 Windows 路径。跨 WSL 与 Windows 运行的门禁用 Node 编写。
- 本文件只写对所有机器都成立的规则。开发方式（如 WSL 编辑 + Windows 编译）、同步目标、工具链位置、缓存盘符等本机差异写在不入库的 `CLAUDE.local.md` 中，不写入本文件。
- 修改包含中文的文件前，确认并保留 UTF-8 编码，避免引入乱码。
- `main` 维护 Rust + Tauri 桌面入口与 React 界面，沿用 Project_Xs、EasyCon、PokeFinder 兼容行为。Electron 与专用 C++ 构建链归档在 `archive/electron-cpp`，主线需要的脚本、数据和许可随主线维护。
- 实机行为以 `archive/pyside6` 为基准。Electron 用例仅作离线参考。Tauri 实机结果按设备、候选提交和操作记录，见[验收安排](docs/RUST_TAURI_ARCHITECTURE.md)。
- Rust / Tauri 编译与测试缓存禁止写入系统盘（`C:`）的 `brain/<id>/scratch/` 或临时 worktree 内：默认复用本机 Cargo 配置或 `CLAUDE.local.md` 指定的共享目标目录（如 `F:\_build_cache\cargo-target`）；多 Worker 或子代理需并行隔离编译时，将 `CARGO_TARGET_DIR` 及临时构建目录设在同一非系统盘的 `_build_cache\workers\<任务名>` 下，并在任务或验证完成后立即删除自己创建的临时子目录。
