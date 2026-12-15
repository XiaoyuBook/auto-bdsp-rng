# 只读取当前测试宿主及其 WebView2 子树的计数器。采样工具自身不计入。
param([int]$RootId)
$ErrorActionPreference = 'Stop'
$ids = @($RootId)
$parents = $ids
while ($parents.Count) {
    $filter = ($parents | ForEach-Object { "ParentProcessId = $_" }) -join ' OR '
    $parents = @(Get-CimInstance Win32_Process -Filter "($filter) AND Name = 'msedgewebview2.exe'" |
        Select-Object -ExpandProperty ProcessId)
    $ids += $parents
}
$filter = ($ids | ForEach-Object { "IDProcess = $_" }) -join ' OR '
$rows = @(Get-CimInstance Win32_PerfFormattedData_PerfProc_Process -Filter $filter)
$filter = ($ids | ForEach-Object { "Name LIKE 'pid[_]$_[_]%'" }) -join ' OR '
$gpu = @(Get-CimInstance Win32_PerfFormattedData_GPUPerformanceCounters_GPUProcessMemory -Filter $filter)
# 共享显存按进程/适配器取最大值，避免把多个进程映射的同一页重复相加。
[pscustomobject]@{
    processes = $rows.Count
    private = ($rows | Measure-Object PrivateBytes -Sum).Sum
    working = ($rows | Measure-Object WorkingSetPrivate -Sum).Sum
    gpuMax = ($gpu | Measure-Object SharedUsage -Maximum).Maximum
} | ConvertTo-Json -Compress
