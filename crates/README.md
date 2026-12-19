# Rust 内核开发与验证

`crates/` 是独立的 Cargo Workspace，`tauri-shell/` 有自己的清单和锁文件。两者都使用仓库固定的 Rust 1.97.1（edition 2024）。依赖及模块边界见[迁移设计规范](../docs/RUST_TAURI_ARCHITECTURE.md)。

## 编译与测试

从仓库根目录在 PowerShell 执行：

```powershell
cargo test --locked --manifest-path crates/Cargo.toml --workspace --all-features
cargo test --locked --manifest-path crates/Cargo.toml -p ecs_runtime --features specta
```

`tauri-shell` 的默认入口使用内置的 `frontend/dist` React 页面和 Rust 核心网关。Windows 构建需要 MSVC 构建工具和 Node.js/npm，运行窗口需要 WebView2 Runtime。干净检出后，从仓库根目录准备资源并构建、测试宿主。

```powershell
git submodule update --init --recursive third_party/Project_Xs_CHN
npm.cmd --prefix frontend ci
npm.cmd --prefix frontend run build
cargo test --locked -j 2 --manifest-path tauri-shell/Cargo.toml
cargo build --locked --manifest-path tauri-shell/Cargo.toml --release
```

也可运行 `cargo run --locked --manifest-path tauri-shell/Cargo.toml` 启动。合成设备与发布包启动方法见 [Tauri 宿主说明](../tauri-shell/README.md#启动与无外设验收)。实机验收以 PySide6 为基准，在真实设备上记录 Tauri 的结果。

## 本地和 CI 选测

```powershell
.\scripts\test-affected.ps1
.\scripts\test-affected.ps1 -DryRun -ChangedFiles 'crates/bdsp_rng/src/blink.rs'
.\scripts\test-affected.ps1 -DryRun -ChangedFiles 'crates/controller_port/src/lib.rs'
.\scripts\test-affected.ps1 -DryRun -ChangedFiles 'tauri-shell/src/host/keyboard_hook.rs'
.\scripts\test-affected.ps1 -DryRun -ChangedFiles 'frontend/src/desktop/tauri.ts'
.\scripts\test-affected.Tests.ps1
```

- 省略 `-ChangedFiles` 时，脚本检查相对于 `HEAD` 的暂存、未暂存和未跟踪文件。`-DryRun` 只输出计划。
- `bdsp_rng` 的实现文件仅测试该 crate。`controller_port` 的 `src/lib.rs` 加测 `bdsp_actions`、`bdsp_core_gateway` 和 A-core。Windows 键盘钩子加测 A-core 并标记 A-win 交互式验收。
- `test-affected.ps1` 在前端、Tauri 宿主、网关自身或共享资源改动时依次执行 Vitest、前端构建、`verify-pad-pixels.mjs` 浮窗像素检查，再执行宿主离线 `cargo test`。宿主同时编译的任务数默认设为 2，避免多个大型测试同时链接时占满内存。可在本次 PowerShell 会话运行 `$env:CARGO_BUILD_JOBS = '1'` 调整，选测和 `-Full` 都让 Cargo 读取该值，测试范围和用例并发不变。初次执行前按上节初始化子模块和安装前端依赖，并按下方命令填充 Cargo 缓存。
- `Cargo.toml`、`src/lib.rs` 和 `src/api`、`src/contract`、`src/types` 等契约文件默认联动测试调用方。若在实现文件改动时间单位、排队顺序、失败或重试语义，用 `-PublicContract <crate>` 显式扩测。
- `core_scenarios` 的测试目标与 [tests](core_scenarios/tests/) 下的 Rust 文件同名。定点过帧、补救校正和 TID 回放可运行 `cargo test --locked --manifest-path crates/Cargo.toml -p core_scenarios --test advance_parameters --test hunt --test blink --test tid`。`ecs_runtime`、`bdsp_automation` 和 `bdsp_core_gateway` 公开契约的选测都包含 `advance_parameters`。检查脚本文字识别依赖运行 `cargo test --locked --manifest-path crates/Cargo.toml -p core_scenarios --test ocr_readiness`。上述三个模块和 `ecs_assets`、`vision_ops`、`bdsp_actions` 的公开契约变化会选中该场景。配置文件保护由 `bdsp_core_gateway` 的 `hunt_transactions` 覆盖。实机验收见[设备复测安排](../docs/HARDWARE_VALIDATION.md)。
- 每次都先运行文档门禁 `node scripts/verify-docs.mjs`，改到门禁本身或全量验收时再跑 `node --test scripts/verify-docs.test.mjs`。规则见[编码规则](../docs/CODING_RULES.md)的 R.6、R.7。
- Rust 内核改动会运行 `check-rust-architecture.ps1`。它检查 17 个成员、单向依赖、通用底座的可选特性、工作区 GUI 依赖及 8 个底座的领域词表。

Windows CI 先运行选测脚本的回归断言，再运行 `-Full`。发布候选也用同一命令，Rust 测试离线执行。新环境先准备子模块、安装前端依赖，并填充两份 Cargo 锁文件对应的依赖缓存。

```powershell
git submodule update --init --recursive third_party/Project_Xs_CHN
npm.cmd --prefix frontend ci
cargo fetch --locked --manifest-path crates/Cargo.toml
cargo fetch --locked --manifest-path tauri-shell/Cargo.toml --target x86_64-pc-windows-msvc
.\scripts\test-affected.ps1 -Full
```

## 重新生成 TypeScript 契约

```powershell
cargo run --locked --manifest-path crates/Cargo.toml -p bdsp_core_gateway --features specta --bin export-core-contract
cargo test --locked --manifest-path crates/Cargo.toml -p bdsp_core_gateway --features specta
npm.cmd --prefix frontend ci
npm.cmd --prefix frontend exec --no -- tsc --noEmit -p frontend/tsconfig.json
```

生成器默认写入 [`core-contract.ts`](../frontend/src/contract/generated/core-contract.ts)。生成物和 Rust 契约一同提交，网关测试校验其与当前导出一致。快照每个切片的 `seq` 在 Rust 中用 `u64`，在 JSON 中用十进制字符串。前端比较时使用 `BigInt(seq)`。宿主重启后订阅方需重新同步。
