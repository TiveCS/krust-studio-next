# Measures the table browser on the release build: memory at idle, after
# opening big_table, and after scrolling through its first rows, plus the
# page read times the status line reports.
#
#   cargo build --release -p app
#   powershell -ExecutionPolicy Bypass -File dev/perf-browse.ps1 [-Runs 3] [-Rows 100000]
#
# Each run starts krust on a temporary config folder that holds one
# connection to the dev Postgres, with its password in Windows Credential
# Manager. The script removes both when it ends. It drives the window
# through Windows UI Automation and posts wheel messages to the window, so
# it does not move the pointer or need the window in front.
param(
    [int]$Runs = 3,
    [int]$Rows = 100000,
    # Rows per wheel message. Smaller steps read more of the pages on the way.
    [int]$Step = 250,
    [int]$IdleSeconds = 5,
    [string]$Exe = "target/release/krust.exe"
)
$ErrorActionPreference = 'Stop'
$exe = (Resolve-Path $Exe).Path
Add-Type -AssemblyName UIAutomationClient, UIAutomationTypes
Add-Type @"
using System;
using System.Runtime.InteropServices;
public static class KrustPerfWin {
    [DllImport("user32.dll")]
    public static extern bool PostMessage(IntPtr hWnd, uint msg, IntPtr wParam, IntPtr lParam);
}
"@

$UIA = [System.Windows.Automation.AutomationElement]
$Descendants = [System.Windows.Automation.TreeScope]::Descendants

# Finds an element by its accessible name. The root is fetched again on each
# try: one fetched before the app builds its accessibility tree stays empty.
function Find-Named($hwnd, [string]$name, [int]$timeoutMs = 30000) {
    $condition = New-Object System.Windows.Automation.PropertyCondition($UIA::NameProperty, $name)
    $clock = [Diagnostics.Stopwatch]::StartNew()
    while ($clock.ElapsedMilliseconds -lt $timeoutMs) {
        $element = $UIA::FromHandle($hwnd).FindFirst($Descendants, $condition)
        if ($element) { return $element }
        Start-Sleep -Milliseconds 100
    }
    $names = @($UIA::FromHandle($hwnd).FindAll($Descendants, [System.Windows.Automation.Condition]::TrueCondition) |
        ForEach-Object { $_.Current.Name } | Where-Object { $_ } | Select-Object -First 40)
    throw "no element named '$name' after $timeoutMs ms; the window shows: $($names -join ' | ')"
}

# The grid status line, such as "Rows 1–30 of about 1,000,000  ·  last page 38 ms".
function Get-Status($hwnd) {
    $root = $UIA::FromHandle($hwnd)
    $condition = New-Object System.Windows.Automation.PropertyCondition(
        $UIA::ControlTypeProperty, [System.Windows.Automation.ControlType]::StatusBar)
    foreach ($element in $root.FindAll($Descendants, $condition)) {
        $name = $element.Current.Name
        if ($name -like 'Rows *' -or $name -like 'No rows*') { return $name }
    }
    return ''
}

function First-Row([string]$status) {
    if ($status -match '^Rows ([\d,]+)') { return [int]($Matches[1] -replace ',', '') }
    return 0
}

function Last-Page-Ms([string]$status) {
    if ($status -match 'last page (\d+) ms') { return [int]$Matches[1] }
    return $null
}

# The center of an element, in screen pixels.
function Center($element) {
    $rect = $element.Current.BoundingRectangle
    return @{ X = [int]($rect.X + $rect.Width / 2); Y = [int]($rect.Y + $rect.Height / 2) }
}

function Pack([int]$low, [int]$high) {
    return [IntPtr](($high -shl 16) -bor ($low -band 0xFFFF))
}

# One wheel message over the grid. `notches` of 120 each; negative scrolls down.
function Wheel($hwnd, $screen, [int]$notches) {
    $delta = 120 * $notches
    $wParam = [IntPtr]([int64]($delta -band 0xFFFF) -shl 16)
    [void][KrustPerfWin]::PostMessage($hwnd, 0x020A, $wParam, (Pack $screen.X $screen.Y)) # WM_MOUSEWHEEL
}

function Memory($process) {
    $process.Refresh()
    return [pscustomobject]@{
        WorkingSetMB = [math]::Round($process.WorkingSet64 / 1MB, 1)
        PrivateMB    = [math]::Round($process.PrivateMemorySize64 / 1MB, 1)
    }
}

$id = 'c-perf'
$account = "${id}:password"
$credential = "$account.krust"
$config = Join-Path $env:TEMP ("krust-perf-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory $config | Out-Null
@"
{ "version": 1, "connections": [ { "id": "$id", "name": "perf", "color": "blue", "icon": "database",
  "config": { "kind": "postgres", "host": "127.0.0.1", "port": 15432, "user": "krust",
              "database": "krust", "tls": "prefer" } } ] }
"@ | Set-Content -Encoding ascii (Join-Path $config 'connections.json')
& cmdkey.exe "/generic:$credential" "/user:$account" "/pass:krust-dev" | Out-Null

$previous = $env:KRUST_CONFIG_DIR
$env:KRUST_CONFIG_DIR = $config
try {
    # Some starts never expose an accessibility tree to UI Automation; such a
    # run fails at its first lookup and the script starts another.
    $results = New-Object System.Collections.Generic.List[object]
    $run = 0
    while ($results.Count -lt $Runs -and $run -lt 2 * $Runs + 2) {
        $run++
        $p = Start-Process -FilePath $exe -PassThru
        try {
            $clock = [Diagnostics.Stopwatch]::StartNew()
            while ($true) {
                $p.Refresh()
                if ($p.HasExited) { throw "krust exited with code $($p.ExitCode)" }
                if ($p.MainWindowHandle -ne 0 -and $p.MainWindowTitle -eq 'krust') { break }
                if ($clock.Elapsed.TotalSeconds -gt 30) { throw "no krust window after 30 s" }
                Start-Sleep -Milliseconds 20
            }
            $hwnd = $p.MainWindowHandle
            # Idle before any UI Automation call: a client turns on the
            # accessibility tree, which costs memory of its own.
            Start-Sleep -Seconds $IdleSeconds
            $idle = Memory $p
            Write-Host "run ${run}: idle $($idle.WorkingSetMB) MB working set"

            $connect = Find-Named $hwnd 'Connect' 15000
            $connect.GetCurrentPattern([System.Windows.Automation.InvokePattern]::Pattern).Invoke()
            $item = Find-Named $hwnd 'big_table'
            $item.GetCurrentPattern([System.Windows.Automation.SelectionItemPattern]::Pattern).Select()
            $null = Find-Named $hwnd '~1,000,000 rows'
            $clock.Restart()
            while ((First-Row (Get-Status $hwnd)) -lt 1) {
                if ($clock.Elapsed.TotalSeconds -gt 30) { throw "the grid did not show rows; status '$(Get-Status $hwnd)'" }
                Start-Sleep -Milliseconds 50
            }
            Start-Sleep -Seconds 2
            $opened = Memory $p
            Write-Host "run ${run}: big_table open, $($opened.WorkingSetMB) MB working set"

            # Scroll down in steps of about $Step rows until the first visible
            # row passes $Rows, letting each step's page arrive.
            $screen = Center (Find-Named $hwnd 'public.big_table')
            $notches = 1
            $pageTimes = New-Object System.Collections.Generic.List[int]
            $first = 1
            $clock.Restart()
            while ($first -lt $Rows) {
                Wheel $hwnd $screen (-$notches)
                Start-Sleep -Milliseconds 60
                $status = Get-Status $hwnd
                $now = First-Row $status
                $ms = Last-Page-Ms $status
                if ($null -ne $ms) { $pageTimes.Add($ms) }
                # Calibrate: grow the wheel step until one message moves about $Step rows.
                if ($now -gt $first -and ($now - $first) -lt $Step / 2) { $notches = [math]::Min($notches * 2, 4096) }
                $first = [math]::Max($first, $now)
                if ($clock.Elapsed.TotalMinutes -gt 10) { throw "scrolling took over 10 minutes (row $first)" }
            }
            $scrollSeconds = [math]::Round($clock.Elapsed.TotalSeconds, 1)
            Start-Sleep -Seconds 3
            $scrolled = Memory $p
            $finalStatus = Get-Status $hwnd

            $null = $p.CloseMainWindow()
            $closed = $p.WaitForExit(5000)
            $sorted = @($pageTimes | Sort-Object)
            $results.Add([pscustomobject]@{
                Run             = $run
                IdleWS          = $idle.WorkingSetMB
                IdlePrivate     = $idle.PrivateMB
                OpenWS          = $opened.WorkingSetMB
                OpenPrivate     = $opened.PrivateMB
                ScrolledWS      = $scrolled.WorkingSetMB
                ScrolledPrivate = $scrolled.PrivateMB
                # The P4 limit: memory after the scroll stays under 2 times
                # idle, measured in the same run.
                WSGrowth        = [math]::Round($scrolled.WorkingSetMB / $idle.WorkingSetMB, 2)
                PrivateGrowth   = [math]::Round($scrolled.PrivateMB / $idle.PrivateMB, 2)
                ScrollSeconds   = $scrollSeconds
                PageMsMedian    = if ($sorted.Count) { $sorted[[int][math]::Floor(($sorted.Count - 1) / 2)] } else { $null }
                PageMsMax       = if ($sorted.Count) { $sorted[-1] } else { $null }
                Samples         = $sorted.Count
                Status          = $finalStatus
                ExitOnClose     = $closed
            })
        }
        catch {
            # One failed run does not stop the others; it has no numbers.
            Write-Host "run ${run} failed: $_"
        }
        finally {
            if (-not $p.HasExited) { Stop-Process -Id $p.Id -Force }
        }
    }
}
finally {
    $env:KRUST_CONFIG_DIR = $previous
    & cmdkey.exe "/delete:$credential" | Out-Null
    Remove-Item -Recurse -Force $config
}

$results | Format-List | Out-String | Write-Output
foreach ($metric in 'IdleWS', 'IdlePrivate', 'OpenWS', 'OpenPrivate', 'ScrolledWS', 'ScrolledPrivate', 'WSGrowth', 'PrivateGrowth', 'PageMsMedian') {
    $sorted = @($results | ForEach-Object { $_.$metric } | Sort-Object)
    if (-not $sorted.Count) { continue }
    "{0,-16} median {1}  min {2}  max {3}  ({4} runs)" -f $metric, $sorted[[int][math]::Floor(($sorted.Count - 1) / 2)], $sorted[0], $sorted[-1], $sorted.Count
}
$over = @($results | Where-Object { $_.WSGrowth -ge 2 -or $_.PrivateGrowth -ge 2 })
if ($results.Count) {
    "Memory limit (under 2 x idle of the same run): {0} of {1} runs pass" -f ($results.Count - $over.Count), $results.Count
}
