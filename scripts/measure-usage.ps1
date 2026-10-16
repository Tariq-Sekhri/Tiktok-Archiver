# Records memory and I/O of the running desktop app (main window + workers).
# Usage: powershell -File scripts/measure-usage.ps1 -Label before -Seconds 300
# Read/Write rates come from Win32 I/O transfer counters, which match Task
# Manager's per-process Disk column (they also include pipe/IPC traffic).
param(
    [string]$Label = "sample",
    [int]$Seconds = 300,
    [int]$Interval = 5,
    [string]$ProcessName = "tiktok-archiver-desktop",
    [string]$OutDir = (Join-Path $env:TEMP "tiktok-archiver-usage")
)

New-Item -ItemType Directory -Force $OutDir | Out-Null
$csv = Join-Path $OutDir ("{0}-{1}.csv" -f $Label, (Get-Date -Format yyyyMMdd-HHmmss))

function Snapshot {
    $map = @{}
    Get-CimInstance Win32_Process -Filter "Name='$ProcessName.exe'" | ForEach-Object { $map[$_.ProcessId] = $_ }
    $map
}

$prev = Snapshot
if ($prev.Count -eq 0) { throw "No $ProcessName processes are running." }
$rows = @()
$end = (Get-Date).AddSeconds($Seconds)
while ((Get-Date) -lt $end) {
    Start-Sleep $Interval
    $now = Snapshot
    foreach ($id in $now.Keys) {
        $p = $now[$id]
        $before = $prev[$id]
        $role = if ($p.CommandLine -match '--archiver-worker\s+(\S+)') { "worker:$($Matches[1])" } else { "main" }
        $rows += [pscustomobject]@{
            Time       = Get-Date -Format HH:mm:ss
            Pid        = $id
            Role       = $role
            WorkingMB  = [math]::Round($p.WorkingSetSize / 1MB, 1)
            PrivateMB  = [math]::Round($p.PrivatePageCount / 1MB, 1)
            ReadMBps   = if ($before) { [math]::Round(($p.ReadTransferCount - $before.ReadTransferCount) / 1MB / $Interval, 2) } else { 0 }
            WriteMBps  = if ($before) { [math]::Round(($p.WriteTransferCount - $before.WriteTransferCount) / 1MB / $Interval, 2) } else { 0 }
            ReadOpsps  = if ($before) { [math]::Round(($p.ReadOperationCount - $before.ReadOperationCount) / $Interval, 1) } else { 0 }
        }
    }
    $prev = $now
}
$rows | Export-Csv -NoTypeInformation $csv

"== $Label ($Seconds s, every $Interval s) -> $csv"
$rows | Group-Object Role | ForEach-Object {
    $g = $_.Group
    [pscustomobject]@{
        Role          = $_.Name
        AvgWorkingMB  = [math]::Round(($g | Measure-Object WorkingMB -Average).Average, 1)
        MaxWorkingMB  = ($g | Measure-Object WorkingMB -Maximum).Maximum
        AvgPrivateMB  = [math]::Round(($g | Measure-Object PrivateMB -Average).Average, 1)
        AvgReadMBps   = [math]::Round(($g | Measure-Object ReadMBps -Average).Average, 2)
        MaxReadMBps   = ($g | Measure-Object ReadMBps -Maximum).Maximum
        AvgWriteMBps  = [math]::Round(($g | Measure-Object WriteMBps -Average).Average, 2)
        AvgReadOpsps  = [math]::Round(($g | Measure-Object ReadOpsps -Average).Average, 1)
    }
} | Format-Table -AutoSize | Out-String -Width 200
