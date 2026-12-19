[CmdletBinding()]
param([switch]$Offline)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$manifest = Join-Path $root 'crates/Cargo.toml'
$cargoArgs = @('--manifest-path', $manifest, '--locked', '--all-features')
if ($Offline) { $cargoArgs += '--offline' }

$generic = @('video_hub', 'controller_port', 'vision_ops', 'ecs_assets', 'table_and_logs', 'arbiter', 'ecs_runtime', 'notifier')
$domain = @('bdsp_rng', 'bdsp_config_store', 'bdsp_actions', 'bdsp_automation', 'bdsp_ledger')
$production = $generic + $domain
# 火红叶绿领域模块与 BDSP 领域并列，只依赖通用底座，只由网关接入，不被 BDSP 模块依赖。
$frlgDomain = @('frlg_rng', 'frlg_automation')
$expected = @{
    ecs_runtime = @('ecs_assets')
    bdsp_ledger = @('table_and_logs')
    bdsp_actions = @('bdsp_rng', 'vision_ops', 'video_hub', 'controller_port', 'ecs_runtime')
    bdsp_automation = @('bdsp_actions', 'bdsp_rng', 'bdsp_config_store', 'bdsp_ledger', 'ecs_runtime', 'arbiter')
    bdsp_core_gateway = $production + $frlgDomain
    frlg_automation = @('frlg_rng', 'ecs_assets')
    core_scenarios = $production + 'bdsp_core_gateway'
}

# 以 Cargo 实际可解析的依赖为准，包含目标特定、构建及测试依赖。
$json = & cargo metadata --format-version 1 @cargoArgs
if ($LASTEXITCODE -ne 0) { throw 'Cargo metadata failed.' }
$metadata = ($json -join "`n") | ConvertFrom-Json
$members = @($metadata.packages | Where-Object { $_.id -in $metadata.workspace_members })
$expectedMembers = $production + @('bdsp_core_gateway', 'core_scenarios') + $frlgDomain
if ((@($members.name | Sort-Object) -join ',') -ne (($expectedMembers | Sort-Object) -join ',')) {
    throw 'The Rust workspace must contain the 17 architecture members.'
}
foreach ($member in $members) {
    $local = @($member.dependencies | Where-Object { $_.path } | ForEach-Object name | Sort-Object -Unique)
    $allowed = @($expected[$member.name] | Sort-Object)
    if (($local -join ',') -ne ($allowed -join ',')) {
        throw "Unexpected workspace dependencies for $($member.name). Actual [$($local -join ', ')] expected [$($allowed -join ', ')]."
    }
    if ($member.name -in $generic -and $null -eq $member.features.specta) {
        throw "Missing opt-in specta feature on $($member.name)."
    }
}
$gui = @($metadata.packages.name | Where-Object {
    $_ -match '^(?:tauri|wry|tao|winit|gtk[34]?|gdk[34]?|webkit2gtk|webview2-com|eframe|egui|iced|slint)(?:[-_]|$)'
})
if ($gui.Count -ne 0) { throw "GUI crates in the Rust workspace: $($gui -join ', ')" }

# 词表只列领域专用标识。协议、脚本语法和视觉算法可由通用模块实现。
$forbidden = '(?:bdsp|frlg|ten[_ -]?lines|seed_?[01]|munchlax|pokefinder|project[_ -]?xs|reverse_?guard|delay_?sample|hunt_?runner|tid_?runner|493\s*\u56fe\u9274|\u6027\u683c\u8bcd\u8868|\u5c0f\u5361\u6bd4\u517d|\u706b\u7ea2|\u53f6\u7eff)'
$paths = @($generic | ForEach-Object { "crates/$_/" })
$files = & git -C $root -c core.quotepath=false ls-files --cached --others --exclude-standard -- @paths
if ($LASTEXITCODE -ne 0) { throw 'Git could not list generic crate files.' }
$matchesFound = foreach ($file in ($files | Sort-Object -Unique)) {
    $path = Join-Path $root $file
    if (Test-Path -LiteralPath $path -PathType Leaf) {
        if ($file -match '\.(rs|toml|md|txt|json|ya?ml|tsv|csv)$') {
            Select-String -LiteralPath $path -Encoding UTF8 -Pattern $forbidden
        }
    }
}
if ($matchesFound) {
    $matchesFound | ForEach-Object { Write-Host "${_}" }
    throw 'Game-specific vocabulary found in a generic crate.'
}
Write-Host 'Architecture OK (17 workspace members, 8 generic crates, approved Cargo topology, no GUI dependencies or forbidden vocabulary).'
