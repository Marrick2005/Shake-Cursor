# Measure a separate, short-lived release instance. No global changes, no
# keyboard registration, no simulated input, and no interaction with other apps.
param([ValidateRange(5, 600)][int]$Seconds = 60)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $PSScriptRoot
$built = Join-Path $root 'target\release\ShakeCursor.exe'
if (-not (Test-Path -LiteralPath $built)) { throw 'Run cargo build --release first.' }
$folder = Join-Path $root 'target\qa\idle'
$settings = Join-Path $folder 'ShakeCursor'
[void](New-Item -ItemType Directory -Force -Path $settings)
$exe = Join-Path $folder 'ShakeCursor.exe'
Copy-Item -LiteralPath $built -Destination $exe
$ini = "[General]" + [Environment]::NewLine + "keyboard=false" + [Environment]::NewLine
$ini += "[Motion]" + [Environment]::NewLine + "window_ms=200" + [Environment]::NewLine + "reversals=8"
[IO.File]::WriteAllText((Join-Path $settings 'settings.ini'), $ini)
$saved = $env:LOCALAPPDATA
$process = $null
try {
    $env:LOCALAPPDATA = $folder
    $process = Start-Process -FilePath $exe -ArgumentList '--tray' -WindowStyle Hidden -PassThru
    if ($process.WaitForExit(3000)) { throw 'Tray instance exited. Close any other ShakeCursor instance before measuring.' }
    $process.Refresh()
    $start = $process.TotalProcessorTime.TotalSeconds
    $watch = [Diagnostics.Stopwatch]::StartNew()
    $samples = while ($watch.Elapsed.TotalSeconds -lt $Seconds) {
        if ($process.WaitForExit(1000)) { throw 'Process exited during measurement' }
        $process.Refresh()
        [pscustomobject]@{
            Second = [math]::Round($watch.Elapsed.TotalSeconds, 3)
            ThreadCount = $process.Threads.Count
            Handles = $process.HandleCount
            PrivateKiB = [int]($process.PrivateMemorySize64 / 1KB)
            WorkingKiB = [int]($process.WorkingSet64 / 1KB)
            CpuSeconds = [math]::Round($process.TotalProcessorTime.TotalSeconds - $start, 5)
        }
    }
    $samples | Export-Csv -LiteralPath (Join-Path $folder 'idle.csv')
    $samples | Select-Object -First 1
    $samples | Select-Object -Last 1
    $used = $process.TotalProcessorTime.TotalSeconds - $start
    $singleCore = 100 * $used / $watch.Elapsed.TotalSeconds
    "CPU, one logical core = {0:N4}%, system = {1:N4}%" -f $singleCore, ($singleCore / [Environment]::ProcessorCount)
    "Peak private KiB = {0}" -f ($samples | Measure-Object -Property PrivateKiB -Maximum).Maximum
} finally {
    if ($null -ne $process -and -not $process.HasExited) {
        $stop = Start-Process -FilePath $exe -ArgumentList '--quit', $process.Id -WindowStyle Hidden -PassThru -Wait
        if (-not $process.WaitForExit(5000)) { Write-Warning "Normal exit timed out for PID $($process.Id)" }
    }
    $env:LOCALAPPDATA = $saved
}
