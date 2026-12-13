# Measures the release build: binary size, time to window, and idle memory.
# Each run starts krust, waits for its "krust" window, lets it idle, reads its
# memory, then closes the window and checks that the process exits.
#
#   cargo build --release -p app
#   powershell -ExecutionPolicy Bypass -File dev/perf.ps1 [-Runs 5] [-IdleSeconds 5]
param(
    [int]$Runs = 5,
    [int]$IdleSeconds = 5,
    [string]$Exe = "target/release/krust.exe"
)
$ErrorActionPreference = 'Stop'
$exe = (Resolve-Path $Exe).Path

$results = foreach ($run in 1..$Runs) {
    $clock = [Diagnostics.Stopwatch]::StartNew()
    $p = Start-Process -FilePath $exe -PassThru
    try {
        while ($true) {
            $p.Refresh()
            if ($p.HasExited) { throw "krust exited with code $($p.ExitCode) before it showed a window" }
            if ($p.MainWindowHandle -ne 0 -and $p.MainWindowTitle -eq 'krust') { break }
            if ($clock.Elapsed.TotalSeconds -gt 30) { throw "no krust window after 30 s" }
            Start-Sleep -Milliseconds 5
        }
        $windowMs = $clock.Elapsed.TotalMilliseconds
        Start-Sleep -Seconds $IdleSeconds
        $p.Refresh()
        if ($p.HasExited) { throw "krust exited while idle, code $($p.ExitCode)" }
        $workingSet = $p.WorkingSet64
        $private = $p.PrivateMemorySize64
        $null = $p.CloseMainWindow()
        $closed = $p.WaitForExit(5000)
        [pscustomobject]@{
            Run          = $run
            WindowMs     = [math]::Round($windowMs)
            WorkingSetMB = [math]::Round($workingSet / 1MB, 1)
            PrivateMB    = [math]::Round($private / 1MB, 1)
            ExitOnClose  = $closed
        }
    }
    finally {
        if (-not $p.HasExited) { Stop-Process -Id $p.Id -Force }
    }
}

$results | Format-Table -AutoSize | Out-String | Write-Output
"binary  {0:N1} MB  {1}" -f ((Get-Item $exe).Length / 1MB), $exe
foreach ($metric in 'WindowMs', 'WorkingSetMB', 'PrivateMB') {
    $sorted = @($results | ForEach-Object { $_.$metric } | Sort-Object)
    "{0,-13} median {1}  min {2}  max {3}  ({4} runs)" -f $metric, $sorted[[int][math]::Floor(($sorted.Count - 1) / 2)], $sorted[0], $sorted[-1], $sorted.Count
}
