<#
.SYNOPSIS
  生成包含离线 OCR 的 Tauri Windows x64 便携 ZIP 和 NSIS 安装包。
.DESCRIPTION
  下载、校验或复用清单锁定的资源，再用同一个 Release 构建生成两种包。
  首次构建需要联网。遇到下载、校验或构建失败时返回错误。
#>

[CmdletBinding()]
param()

$ErrorActionPreference = 'Stop'
if ($env:OS -ne 'Windows_NT') { throw '该命令需要 Windows 和 x64 MSVC 工具链。' }

$root = Split-Path -Parent $PSScriptRoot
$shell = Join-Path $root 'tauri-shell'
$packageRoot = Join-Path $shell 'target/windows-package'
$downloads = Join-Path $packageRoot 'downloads'
$ocr = Join-Path $packageRoot 'resources/ocr'
$crt = Join-Path $packageRoot 'resources/crt'
$target = 'x86_64-pc-windows-msvc'
$nsisConfig = Join-Path $shell 'tauri.nsis.conf.json'
$manifest = Get-Content -Raw -Encoding UTF8 -LiteralPath (Join-Path $shell 'resources/ocr-manifest.json') | ConvertFrom-Json
Add-Type -AssemblyName System.IO.Compression.FileSystem

function Get-VerifiedDownload($Asset, [string]$Name) {
    $path = Join-Path $downloads $Name
    if ((Test-Path -LiteralPath $path -PathType Leaf) -and
        (Get-FileHash -LiteralPath $path).Hash -eq $Asset.sha256) {
        return $path
    }
    $pending = "$path.download"
    try {
        Write-Host "下载 $Name"
        & curl.exe --fail --silent --show-error --location --retry 2 --max-time 300 --output $pending $Asset.url
        if ($LASTEXITCODE -ne 0) { throw "下载 $Name 失败，退出码 $LASTEXITCODE。" }
        if ((Get-FileHash -LiteralPath $pending).Hash -ne $Asset.sha256) {
            throw "$Name 的 SHA-256 与 OCR 清单不一致。"
        }
        Move-Item -LiteralPath $pending -Destination $path -Force
    } finally {
        if (Test-Path -LiteralPath $pending -PathType Leaf) { Remove-Item -LiteralPath $pending -Force }
    }
    return $path
}

foreach ($dir in $downloads, $ocr, $crt) { [void][IO.Directory]::CreateDirectory($dir) }
# 发布配置读取固定的资源路径。同一检出中的打包进程必须串行写入该路径。
$lock = [IO.File]::Open((Join-Path $packageRoot 'package.lock'), 'OpenOrCreate', 'ReadWrite', 'None')
$pathBeforeBuild = $env:Path
$pendingZip = $null
try {
    if (-not (Get-Command cargo -ErrorAction SilentlyContinue)) {
        $env:Path = "$(Join-Path $env:USERPROFILE '.cargo/bin');$env:Path"
    }
    foreach ($asset in $manifest.models) {
        Copy-Item -LiteralPath (Get-VerifiedDownload $asset $asset.upstreamFile) -Destination (Join-Path $ocr $asset.file) -Force
    }
    foreach ($asset in $manifest.modelNotices) {
        Copy-Item -LiteralPath (Get-VerifiedDownload $asset $asset.file) -Destination $ocr -Force
    }
    $dictionary = Join-Path $shell 'resources/ocr-dict.txt'
    if ((Get-FileHash -LiteralPath $dictionary).Hash -ne $manifest.dictionary.sha256) {
        throw 'OCR 字典的 SHA-256 与锁定清单不一致。'
    }
    Copy-Item -LiteralPath $dictionary -Destination (Join-Path $ocr $manifest.dictionary.file) -Force

    $runtime = [IO.Compression.ZipFile]::OpenRead((Get-VerifiedDownload $manifest.runtime $manifest.runtime.archive))
    try {
        foreach ($item in $manifest.runtime.entries.PSObject.Properties) {
            $entry = $runtime.GetEntry($item.Name)
            if ($null -eq $entry) { throw "ONNX Runtime 缺少 $($item.Name)。" }
            [IO.Compression.ZipFileExtensions]::ExtractToFile($entry, (Join-Path $ocr $item.Value), $true)
        }
    } finally {
        $runtime.Dispose()
    }

    # ONNX Runtime 动态依赖 MSVC。将 x64 可再发行 DLL 放在 EXE 同级，供 Windows 加载器查找。
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio/Installer/vswhere.exe'
    $vs = & $vswhere -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
    if ($LASTEXITCODE -ne 0 -or -not $vs) { throw '找不到包含 x64 MSVC 工具链的 Visual Studio 安装。' }
    $redist = Get-ChildItem -Path (Join-Path $vs 'VC/Redist/MSVC/*/x64/Microsoft.VC*.CRT') -Directory |
        Sort-Object { [version]$_.Parent.Parent.Name } -Descending | Select-Object -First 1
    if (-not $redist) { throw '找不到 Visual Studio 的 x64 VC Redistributable 文件。' }

    $base = Get-Content -Raw -Encoding UTF8 -LiteralPath (Join-Path $shell 'tauri.conf.json') | ConvertFrom-Json
    $releaseConfig = Get-Content -Raw -Encoding UTF8 -LiteralPath $nsisConfig | ConvertFrom-Json
    foreach ($resource in $releaseConfig.bundle.resources.PSObject.Properties) {
        if ($resource.Name -like 'target/windows-package/resources/crt/*') {
            Copy-Item -LiteralPath (Join-Path $redist.FullName $resource.Value) -Destination $crt -Force
        }
    }

    $frontend = Join-Path $root 'frontend'
    & npm.cmd --prefix $frontend ci
    if ($LASTEXITCODE -ne 0) { throw "安装前端锁定依赖失败，退出码 $LASTEXITCODE。" }
    & npm.cmd --prefix $frontend run build
    if ($LASTEXITCODE -ne 0) { throw "构建前端失败，退出码 $LASTEXITCODE。" }

    Push-Location -LiteralPath $shell
    try {
        $metadata = & cargo metadata --no-deps --format-version 1 --locked
        if ($LASTEXITCODE -ne 0) { throw "读取 Cargo 目标目录失败，退出码 $LASTEXITCODE。" }
        $releaseDir = Join-Path ($metadata | ConvertFrom-Json).target_directory "$target/release"
        # 两种分发包共用完整的发布可执行文件，保留原始二进制供便携包使用。
        & npm.cmd exec --yes --package '@tauri-apps/cli@2.13.0' -- tauri build --ci --no-binary-patching --target $target --config $nsisConfig -- --locked
        if ($LASTEXITCODE -ne 0) { throw "构建 Tauri 和 NSIS 失败，退出码 $LASTEXITCODE。" }
    } finally { Pop-Location }

    # ZIP 和 NSIS 读取同一份资源映射，构建目录中的遗留文件不会进入 ZIP。
    $resources = [ordered]@{}
    foreach ($config in $base, $releaseConfig) {
        foreach ($resource in $config.bundle.resources.PSObject.Properties) {
            $resources[$resource.Name] = $resource.Value
        }
    }
    $files = [ordered]@{ 'tauri-shell.exe' = Join-Path $releaseDir 'tauri-shell.exe' }
    foreach ($mapping in $resources.GetEnumerator()) {
        $destination = $mapping.Value
        $resource = Get-Item -LiteralPath (Join-Path $shell $mapping.Key)
        if ($resource.PSIsContainer) {
            foreach ($file in (Get-ChildItem -LiteralPath $resource.FullName -Recurse -File)) {
                $relative = $file.FullName.Substring($resource.FullName.Length + 1).Replace('\', '/')
                $files["$destination/$relative"] = $file.FullName
            }
        } else {
            $files[$destination] = $resource.FullName
        }
    }

    $id = [guid]::NewGuid().ToString('N').Substring(0, 8)
    $pendingZip = Join-Path $packageRoot "$id.zip"
    $zip = [IO.Compression.ZipFile]::Open($pendingZip, [IO.Compression.ZipArchiveMode]::Create)
    try {
        foreach ($entry in $files.GetEnumerator()) {
            [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($zip, $entry.Value, $entry.Key, 'Optimal')
        }
    } finally { $zip.Dispose() }

    $installer = Join-Path $releaseDir "bundle/nsis/$($base.productName)_$($base.version)_x64-setup.exe"
    $output = Join-Path $packageRoot "artifacts/$id"
    [void][IO.Directory]::CreateDirectory($output)
    $name = "Auto-BDSP-RNG-$($base.version)-windows-x64"
    Copy-Item -LiteralPath $installer -Destination (Join-Path $output "$name-setup.exe")
    Move-Item -LiteralPath $pendingZip -Destination (Join-Path $output "$name.zip")
    Get-ChildItem -LiteralPath $output -File | Select-Object FullName, Length
} finally {
    if ($pendingZip -and (Test-Path -LiteralPath $pendingZip -PathType Leaf)) { Remove-Item -LiteralPath $pendingZip -Force }
    $env:Path = $pathBeforeBuild
    $lock.Dispose()
}
