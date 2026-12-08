[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
$selector = Join-Path $PSScriptRoot 'test-affected.ps1'
$architecture = '.\scripts\check-rust-architecture.ps1'
$coreTest = 'cargo test --manifest-path crates/Cargo.toml --locked'
$frontendAndShell = @(
    'npm.cmd --prefix frontend test'
    'npm.cmd --prefix frontend run build'
    'node frontend/scripts/verify-pad-pixels.mjs'
    'cargo test --offline -j 4 --manifest-path tauri-shell/Cargo.toml --locked'
)

# 比较实际执行命令及其顺序，忽略场景提示，避免依赖 Pester 或 Git 工作区状态。
function Assert-Plan([string]$Name, [hashtable]$Options, [string[]]$Expected) {
    $actual = @(& $selector -DryRun @Options 6>&1 | ForEach-Object { $_.ToString() } |
        Where-Object { $_ -match '^(?:npm\.cmd |node |cargo |\.\\scripts\\)' })
    if (($actual -join "`n") -cne ($Expected -join "`n")) {
        throw "Unexpected test plan for ${Name}.`nExpected:`n$($Expected -join "`n")`nActual:`n$($actual -join "`n")"
    }
    Write-Host "PASS $Name"
}

Assert-Plan 'frontend bridge' @{ ChangedFiles = @('frontend/src/desktop/tauri.ts') } $frontendAndShell
Assert-Plan 'Tauri integration test' @{ ChangedFiles = @('tauri-shell/tests/gateway_host.rs') } $frontendAndShell
Assert-Plan 'Project_Xs gitlink' @{ ChangedFiles = @('third_party/Project_Xs_CHN') } $frontendAndShell
Assert-Plan 'other shared assets' @{ ChangedFiles = @('script/a.ecs', 'data/bdsp-starter/seed.ecs') } $frontendAndShell
Assert-Plan 'RNG public API' @{ ChangedFiles = @('crates/bdsp_rng/src/lib.rs') } @(
    $architecture
    "$coreTest -p bdsp_rng"
    "$coreTest -p bdsp_actions"
    "$coreTest -p bdsp_automation"
    "$coreTest -p bdsp_core_gateway --features specta"
    "$coreTest -p core_scenarios --test b_hunt"
    "$coreTest -p core_scenarios --test c_tid"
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
Assert-Plan 'full CI suite' @{ Full = $true } @(
    $frontendAndShell[0]
    $frontendAndShell[1]
    $frontendAndShell[2]
    "$architecture -Offline"
    "$coreTest --offline --workspace --all-features"
    $frontendAndShell[3]
)
Assert-Plan 'unrelated file' @{ ChangedFiles = @('LICENSE.txt') } @()
