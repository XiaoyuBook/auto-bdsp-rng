[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$selector = Join-Path $PSScriptRoot 'test-affected.ps1'
$architecture = '.\scripts\check-rust-architecture.ps1'
$coreTest = 'cargo test --manifest-path crates/Cargo.toml --locked'
# R.6/R.7：文档门禁在每个计划的最前面运行，改到门禁本身或全量验收时再加上门禁的测试。
$docGate = 'node scripts/verify-docs.mjs'
$docGateTests = 'node --test scripts/verify-docs.test.mjs'
$frontendAndShell = @(
    'npm.cmd --prefix frontend test'
    'npm.cmd --prefix frontend run build'
    'node frontend/scripts/verify-pad-pixels.mjs'
    'cargo test --offline -j 2 --manifest-path tauri-shell/Cargo.toml --locked'
)

# 从 Cargo metadata 读取真实集成测试目标，防止脚本输出不存在的 --test 名称。
function Get-CargoCommand {
    $cargo = Get-Command cargo -ErrorAction SilentlyContinue
    if ($cargo) { return $cargo.Source }
    $fallback = Join-Path $env:USERPROFILE '.cargo\bin\cargo.exe'
    if (Test-Path -LiteralPath $fallback) { return $fallback }
    throw 'cargo.exe is required for scenario target property tests.'
}

$cargoCommand = Get-CargoCommand
$metadata = & $cargoCommand metadata --locked --no-deps --format-version 1 --manifest-path (Join-Path $PSScriptRoot '..\crates\Cargo.toml') | ConvertFrom-Json
$coreScenarioTargets = @($metadata.packages | Where-Object name -eq 'core_scenarios' | Select-Object -ExpandProperty targets | Where-Object { $_.kind -contains 'test' } | Select-Object -ExpandProperty name)
if ($coreScenarioTargets.Count -eq 0) { throw 'Cargo metadata returned no core_scenarios test targets.' }

# SPEC-24/30：标签解析、引用、评分和自动准入的公开契约变化，都要跑文字标签的真实网关回放。
# 主要公共入口的场景组合属性。每个被选出的目标必须存在，且模块变更不能漏掉其覆盖场景。
$scenarioCases = [ordered]@{
    'crates/bdsp_core_gateway/src/lib.rs' = @('a_core', 'advance_parameters', 'blink', 'hunt', 'ocr_readiness', 'script', 'spec_lock', 'starter', 'tid')
    # SPEC-05/09/31：可注入性和真实首键跨越脚本编译、运行器与网关，任一公开契约改变均需复验。
    'crates/ecs_runtime/src/lib.rs' = @('advance_parameters', 'ocr_readiness', 'script')
    'crates/bdsp_automation/src/lib.rs' = @('advance_parameters', 'hunt', 'ocr_readiness', 'tid')
    'crates/bdsp_rng/src/lib.rs' = @('hunt', 'spec26_calibration', 'spec_lock', 'starter', 'tid')
    'crates/bdsp_config_store/src/lib.rs' = @('starter')
    'crates/vision_ops/src/lib.rs' = @('hunt', 'ocr_readiness', 'script', 'spec26_calibration', 'starter', 'tid')
    'crates/ecs_assets/src/lib.rs' = @('ocr_readiness', 'script')
    'crates/bdsp_actions/src/lib.rs' = @('ocr_readiness', 'script')
}
foreach ($case in $scenarioCases.GetEnumerator()) {
    $lines = @(& $selector -DryRun -ChangedFiles $case.Key 6>&1 | ForEach-Object { $_.ToString() })
    $selected = @($lines | ForEach-Object {
        if ($_ -match '--test\s+([^\s]+)') { $Matches[1] }
    })
    foreach ($target in $selected) {
        if ($coreScenarioTargets -notcontains $target) {
            throw "Selected core_scenarios target '$target' does not exist in Cargo metadata."
        }
    }
    foreach ($required in $case.Value) {
        if ($selected -notcontains $required) {
            throw "Scenario '$required' was omitted for $($case.Key)."
        }
    }
}
Write-Host "PASS core_scenarios target existence and coverage property ($($coreScenarioTargets -join ', '))"

# 比较实际执行命令及其顺序，忽略场景提示，避免依赖 Pester 或 Git 工作区状态。
function Assert-Plan([string]$Name, [hashtable]$Options, [string[]]$Expected, [string]$Jobs = '', [string[]]$Gate = @($docGate)) {
    $Expected = @($Gate) + @($Expected)
    # 宿主默认限制并行链接。显式指定 Cargo 并发时不得覆盖，验证后恢复调用方环境。
    $previous = $env:CARGO_BUILD_JOBS
    try {
        $env:CARGO_BUILD_JOBS = $Jobs
        $actual = @(& $selector -DryRun @Options 6>&1 | ForEach-Object { $_.ToString() } |
            Where-Object { $_ -match '^(?:npm\.cmd |node |cargo |\.\\scripts\\)' })
    } finally {
        $env:CARGO_BUILD_JOBS = $previous
    }
    if (($actual -join "`n") -cne ($Expected -join "`n")) {
        throw "Unexpected test plan for ${Name}.`nExpected:`n$($Expected -join "`n")`nActual:`n$($actual -join "`n")"
    }
    Write-Host "PASS $Name"
}

foreach ($jobs in '1', '2', '4') {
    Assert-Plan "host respects CARGO_BUILD_JOBS=$jobs" @{ ChangedFiles = @('tauri-shell/tests/gateway_host.rs') } (
        $frontendAndShell[0..2] + 'cargo test --offline --manifest-path tauri-shell/Cargo.toml --locked'
    ) $jobs
}
Assert-Plan 'frontend bridge' @{ ChangedFiles = @('frontend/src/desktop/tauri.ts') } $frontendAndShell
# 检查反方向的遗漏。新增真实测试文件应能直接选中，不能只靠工作区全量偶然执行。
foreach ($target in $coreScenarioTargets) {
    Assert-Plan "scenario $target" @{ ChangedFiles = @("crates/core_scenarios/tests/$target.rs") } @(
        $architecture
        "$coreTest -p core_scenarios --test $target"
    )
}
Assert-Plan 'Tauri integration test' @{ ChangedFiles = @('tauri-shell/tests/gateway_host.rs') } $frontendAndShell
Assert-Plan 'Project_Xs gitlink' @{ ChangedFiles = @('third_party/Project_Xs_CHN') } $frontendAndShell
Assert-Plan 'other shared assets' @{ ChangedFiles = @('script/a.ecs', 'data/bdsp-starter/seed.ecs') } $frontendAndShell
Assert-Plan 'RNG public API' @{ ChangedFiles = @('crates/bdsp_rng/src/lib.rs') } @(
    $architecture
    "$coreTest -p bdsp_rng"
    "$coreTest -p bdsp_actions"
    "$coreTest -p bdsp_automation"
    "$coreTest -p bdsp_core_gateway --features specta"
    "$coreTest -p core_scenarios --test hunt"
    "$coreTest -p core_scenarios --test spec26_calibration"
    "$coreTest -p core_scenarios --test spec_lock"
    "$coreTest -p core_scenarios --test starter"
    "$coreTest -p core_scenarios --test tid"
)
# SPEC-21/9C：共享词条单独变化时，两个使用方和下游的自动流程都要复验。
Assert-Plan 'shared filter names' @{ ChangedFiles = @('crates/filter_names.rs') } @(
    $architecture
    "$coreTest -p bdsp_rng"
    "$coreTest -p bdsp_config_store"
    "$coreTest -p bdsp_actions"
    "$coreTest -p bdsp_automation"
    "$coreTest -p bdsp_core_gateway --features specta"
    "$coreTest -p core_scenarios --test hunt"
    "$coreTest -p core_scenarios --test spec26_calibration"
    "$coreTest -p core_scenarios --test spec_lock"
    "$coreTest -p core_scenarios --test starter"
    "$coreTest -p core_scenarios --test tid"
)
# 火红叶绿模块只由网关接入：公开入口变化测自身、下游与网关，内部实现只测自身，均无无头场景。
Assert-Plan 'FRLG RNG public API' @{ ChangedFiles = @('crates/frlg_rng/src/lib.rs') } @(
    $architecture
    "$coreTest -p bdsp_core_gateway --features specta"
    "$coreTest -p frlg_rng"
    "$coreTest -p frlg_automation"
)
Assert-Plan 'FRLG automation public API' @{ ChangedFiles = @('crates/frlg_automation/src/lib.rs') } @(
    $architecture
    "$coreTest -p bdsp_core_gateway --features specta"
    "$coreTest -p frlg_automation"
)
Assert-Plan 'FRLG automation implementation' @{ ChangedFiles = @('crates/frlg_automation/src/project.rs') } @(
    $architecture
    "$coreTest -p frlg_automation"
)
Assert-Plan 'gateway implementation' @{ ChangedFiles = @('crates/bdsp_core_gateway/src/gateway.rs') } @(
    $frontendAndShell[0]
    $frontendAndShell[1]
    $frontendAndShell[2]
    $architecture
    "$coreTest -p bdsp_core_gateway --features specta"
    $frontendAndShell[3]
)
Assert-Plan 'generated TypeScript contract' @{ ChangedFiles = @('frontend/src/contract/generated/core-contract.ts') } @(
    $frontendAndShell[0]
    $frontendAndShell[1]
    $frontendAndShell[2]
    $architecture
    "$coreTest -p bdsp_core_gateway --features specta"
    $frontendAndShell[3]
)
Assert-Plan 'full CI suite' @{ Full = $true } -Gate @($docGate, $docGateTests) -Expected @(
    $frontendAndShell[0]
    $frontendAndShell[1]
    $frontendAndShell[2]
    'npm.cmd --prefix frontend run verify:build-order'
    "$architecture -Offline"
    "$coreTest --offline --workspace --all-features"
    $frontendAndShell[3]
)
Assert-Plan 'unrelated file' @{ ChangedFiles = @('LICENSE.txt') } @()
Assert-Plan 'documentation only' @{ ChangedFiles = @('docs/BEHAVIOR_SPEC.md', 'docs/records/README.md') } @()
foreach ($gateFile in 'scripts/verify-docs.mjs', 'scripts/verify-docs.test.mjs', 'scripts/verify-docs.baseline.json', 'scripts/doc-budgets.json') {
    Assert-Plan "doc gate $gateFile" @{ ChangedFiles = @($gateFile) } -Gate @($docGate, $docGateTests) -Expected @()
}
