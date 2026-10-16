param(
    [string]$Executable = (Join-Path $env:LOCALAPPDATA 'TikTok Archiver\tiktok-archiver-desktop.exe'),
    [string]$Diagnostics = (Join-Path $env:LOCALAPPDATA 'ca.sekhrit.tiktok-archiver\diagnostics'),
    [switch]$Background
)

# Monitor the installed desktop outside its process so native crashes and forced
# termination still leave evidence. Clean exit (Exit app/update) is respected.
$ErrorActionPreference = 'Stop'
New-Item -ItemType Directory -Force -Path $Diagnostics | Out-Null
# Isolate development monitors while retaining the installed monitor's mutex
# for compatibility with the existing startup entry.
$mutexName = if ($Diagnostics -match '[\\/]development[\\/]') { 'Local\TikTokArchiverCrashMonitorDevelopment' } else { 'Local\TikTokArchiverCrashMonitor' }
$mutex = New-Object System.Threading.Mutex($false, $mutexName)
try { $ownsMutex = $mutex.WaitOne(0) }
catch [System.Threading.AbandonedMutexException] { $ownsMutex = $true }
if (!$ownsMutex) { $mutex.Dispose(); exit 0 }

function Write-Record([string]$File, $Record) {
    $Record.time = (Get-Date).ToString('o')
    $path = Join-Path $Diagnostics $File
    if ((Test-Path -LiteralPath $path) -and (Get-Item -LiteralPath $path).Length -gt 10MB) {
        Move-Item -LiteralPath $path -Destination "$path.previous" -Force
    }
    $line = ConvertTo-Json -InputObject $Record -Depth 5 -Compress
    [System.IO.File]::AppendAllText($path, "$line`r`n", (New-Object System.Text.UTF8Encoding($false)))
}

function Find-Desktop {
    # Worker processes use the same EXE: exclude them and match the installed path.
    $candidate = Get-CimInstance Win32_Process -Filter "Name='tiktok-archiver-desktop.exe'" |
        Where-Object { $_.ExecutablePath -eq $Executable -and $_.CommandLine -notmatch '--archiver-(worker|monitor)' } |
        Select-Object -First 1
    if ($candidate) { Get-Process -Id $candidate.ProcessId -ErrorAction SilentlyContinue }
}

function Write-Resources($Desktop) {
    try {
        $Desktop.Refresh()
        $os = Get-CimInstance Win32_OperatingSystem
        Write-Record 'resources.jsonl' @{
            pid = $Desktop.Id; private_bytes = $Desktop.PrivateMemorySize64
            working_set_bytes = $Desktop.WorkingSet64; handles = $Desktop.HandleCount
            threads = $Desktop.Threads.Count
            system_memory_kb = $os.TotalVisibleMemorySize; free_memory_kb = $os.FreePhysicalMemory
            system_commit_limit_kb = $os.TotalVirtualMemorySize
            system_commit_used_kb = ($os.TotalVirtualMemorySize - $os.FreeVirtualMemory)
        }
    } catch { Write-Record 'lifecycle.jsonl' @{ event = 'resource_sample_failed'; error = $_.Exception.Message } }
}

try {
    if (!(Test-Path -LiteralPath $Executable)) { throw "Installed desktop not found: $Executable" }
    Write-Record 'lifecycle.jsonl' @{ event = 'monitor_started'; monitor_pid = $PID; executable = $Executable }
    $failures = 0
    $allowLaunch = $true
    while ($true) {
        $desktop = Find-Desktop
        if (!$desktop -and !$allowLaunch) {
            # Keep observing after a deliberate exit; adopt the next manual launch.
            Start-Sleep -Seconds 5
            continue
        }
        $session = Get-Date -Format 'yyyyMMdd-HHmmss-fff'
        $started = Get-Date
        if (!$desktop) {
            $startOptions = @{
                FilePath = $Executable; WorkingDirectory = (Split-Path -Parent $Executable)
                PassThru = $true; WindowStyle = 'Hidden'
                RedirectStandardOutput = (Join-Path $Diagnostics "$session.stdout.log")
                RedirectStandardError = (Join-Path $Diagnostics "$session.stderr.log")
            }
            if ($Background) { $startOptions.ArgumentList = '--background' }
            $env:RUST_BACKTRACE = 'full'
            $desktop = Start-Process @startOptions
            Write-Record 'lifecycle.jsonl' @{ event = 'desktop_launched'; pid = $desktop.Id; session = $session }
        } else {
            Write-Record 'lifecycle.jsonl' @{ event = 'desktop_adopted'; pid = $desktop.Id; session = $session }
        }
        # Keep a process handle open: its exit code remains readable after exit.
        $null = $desktop.Handle
        $dumpDir = Join-Path $Diagnostics 'dumps'
        New-Item -ItemType Directory -Force -Path $dumpDir | Out-Null
        $procDump = Join-Path $Diagnostics 'tools\procdump64.exe'
        $observer = $null
        if (Test-Path -LiteralPath $procDump) {
            $signature = Get-AuthenticodeSignature -LiteralPath $procDump
            if ($signature.Status -ne 'Valid' -or $signature.SignerCertificate.Subject -notmatch 'CN=Microsoft Corporation,') {
                throw 'ProcDump must have a valid Microsoft signature'
            }
            $observer = Start-Process -FilePath $procDump -ArgumentList @(
                '-accepteula', '-e', '-mm', '-n', '1', $desktop.Id, ('"' + $dumpDir + '"')
            ) -WindowStyle Hidden -PassThru -RedirectStandardOutput (Join-Path $Diagnostics "$session.procdump.log") `
                -RedirectStandardError (Join-Path $Diagnostics "$session.procdump-error.log")
            Write-Record 'lifecycle.jsonl' @{ event = 'crash_capture_started'; pid = $desktop.Id; observer_pid = $observer.Id }
        } else {
            Write-Record 'lifecycle.jsonl' @{ event = 'crash_capture_unavailable'; message = 'Install Microsoft ProcDump in diagnostics/tools' }
        }
        while (!$desktop.WaitForExit(30000)) {
            Write-Resources $desktop
            if ($observer -and $observer.HasExited) {
                Write-Record 'lifecycle.jsonl' @{ event = 'crash_capture_stopped'; observer_exit_code = $observer.ExitCode }
                $observer.Dispose(); $observer = $null
            }
        }
        $desktop.WaitForExit()
        $exitCode = $desktop.ExitCode
        $hex = '0x{0:X8}' -f ([long]$exitCode -band 0xffffffffL)
        $classification = if ($exitCode -eq 0) { 'clean_exit' } else { 'unexpected_exit' }
        $reason = if ($hex -eq '0xE0000008') { 'Memory allocation failure indicated; inspect dump stack and resource history' }
            elseif ($exitCode -eq 0) { 'Clean exit; may be Exit app, update, or single-instance handoff' }
            else { 'Abnormal exit; inspect stderr, Windows crash events, and dump' }
        Write-Record 'lifecycle.jsonl' @{ event = $classification; pid = $desktop.Id; exit_code = $exitCode; exit_hex = $hex; reason = $reason; session = $session }
        @{ time = (Get-Date).ToString('o'); pid = $desktop.Id; exit_code = $exitCode; exit_hex = $hex; reason = $reason; session = $session } |
            ConvertTo-Json | Set-Content -LiteralPath (Join-Path $Diagnostics 'latest-exit.json') -Encoding UTF8
        # WER records can arrive after process exit; allow up to ten seconds.
        if ($observer) { $null = $observer.WaitForExit(10000); $observer.Dispose() }
        Get-WinEvent -FilterHashtable @{ LogName = 'Application'; StartTime = $started; Id = 1000,1001,1002 } -ErrorAction SilentlyContinue |
            Where-Object Message -match 'tiktok-archiver-desktop.exe' |
            Select-Object TimeCreated,Id,Message | ConvertTo-Json -Depth 3 |
            Set-Content -LiteralPath (Join-Path $Diagnostics "$session.windows-events.json") -Encoding UTF8
        Get-WinEvent -FilterHashtable @{ LogName = 'System'; StartTime = $started; Id = 2004 } -ErrorAction SilentlyContinue |
            Select-Object TimeCreated,Id,Message | ConvertTo-Json -Depth 3 |
            Set-Content -LiteralPath (Join-Path $Diagnostics "$session.memory-events.json") -Encoding UTF8
        $desktop.Dispose()
        if ($exitCode -eq 0) {
            $allowLaunch = $false
            continue
        }
        $allowLaunch = $true
        if (((Get-Date) - $started).TotalMinutes -ge 5) { $failures = 0 }
        $failures++
        $delay = [Math]::Min(60, 5 * $failures)
        Write-Record 'lifecycle.jsonl' @{ event = 'restart_scheduled'; delay_seconds = $delay }
        Start-Sleep -Seconds $delay
    }
} catch {
    Write-Record 'lifecycle.jsonl' @{ event = 'monitor_failed'; error = $_.Exception.Message }
    throw
} finally {
    $mutex.ReleaseMutex(); $mutex.Dispose()
}
