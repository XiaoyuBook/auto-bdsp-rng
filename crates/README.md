# Rust 内核开发与验证

`crates/` 是独立的 Cargo Workspace，`tauri-shell/` 有自己的清单和锁文件。两者都使用仓库固定的 Rust 1.97.1（edition 2024）。依赖及模块边界见[迁移设计规范](../docs/RUST_TAURI_ARCHITECTURE.md)。

## 编译与测试

从仓库根目录在 PowerShell 执行：

```powershell
cargo test --locked --manifest-path crates/Cargo.toml --workspace
cargo test --locked --manifest-path crates/Cargo.toml -p ecs_runtime --features specta
cargo check --locked --manifest-path tauri-shell/Cargo.toml
```

运行 Tauri 占位窗口需要 Windows MSVC 构建工具和 WebView2 Runtime。执行 `cargo run --locked --manifest-path tauri-shell/Cargo.toml`。宿主先加载 `bootstrap/index.html`，React、原生钩子和设备链路由后续工作包接入。Electron 使用[现有入口](../desktop/README.md)。

## 本地和 CI 选测

```powershell
.\scripts\test-affected.ps1
.\scripts\test-affected.ps1 -DryRun -ChangedFiles 'crates/bdsp_rng/src/internal.rs'
.\scripts\test-affected.ps1 -DryRun -ChangedFiles 'crates/controller_port/src/lib.rs'
.\scripts\test-affected.ps1 -DryRun -ChangedFiles 'tauri-shell/src/keyboard_hook.rs'
```

- 省略 `-ChangedFiles` 时，脚本检查相对于 `HEAD` 的暂存、未暂存和未跟踪文件。CI 传入 PR 或推送的文件列表。
- 首例只测 `bdsp_rng`。第二例加测 `controller_port`、`bdsp_actions`、`bdsp_core_gateway` 和 A-core。第三例运行 A-core、检查 Tauri 编译并标记 A-win 交互式验收。
- `Cargo.toml`、`src/lib.rs` 和 `src/api`、`src/contract`、`src/types` 等契约文件默认联动测试调用方。若在实现文件改动时间单位、排队顺序、失败或重试语义，用 `-PublicContract <crate>` 显式扩测。
- `core_scenarios` 按 `a_core`、`b_hunt`、`c_tid`、`d_script` 分为四个 Rust 集成测试目标。T02 交付各组契约冒烟，业务语料回放和 A-win 真机验收按迁移规范第 5 节接续。
- Rust 内核改动会运行 `check-rust-architecture.ps1`。它检查 15 个成员、单向依赖、通用底座的可选特性、工作区 GUI 依赖及 8 个底座的领域词表。

发布候选运行完整离线套件。新环境先填充两套锁文件对应的依赖缓存：

```powershell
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
