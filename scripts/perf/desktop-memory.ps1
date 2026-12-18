# PowerShell 7 on Windows. Each run owns only the process tree it launches.
param(
    [string]$Optimal = "$env:LOCALAPPDATA\Programs\Optimal\optimal-desktop.exe",
    [string]$ElectronApp = "$env:LOCALAPPDATA\Programs\Antigravity IDE\Antigravity IDE.exe",
    [int]$Pairs = 4,
    [string]$Output = "target/perf/desktop-memory.csv"
)
$ErrorActionPreference = 'Stop'
if (Test-Path -LiteralPath $Output) { throw "Choose a new output path." }
foreach ($exe in $Optimal,$ElectronApp) {
    if (!(Test-Path -LiteralPath $exe -PathType Leaf)) { throw "Missing $exe" }
    Get-FileHash -LiteralPath $exe | Select-Object Hash
}
function Measure-WindowMemory([string]$App, [int]$Pair) {
    $profileDir = [System.IO.Directory]::CreateTempSubdirectory("optimal-ram-").FullName
    $instance = 'ram' + [guid]::NewGuid().ToString('N').Substring(0,12)
    if ($App -eq 'Optimal') {
        $exe = $Optimal
        $options = @('--data-dir', ('"' + $profileDir + '"'), '--instance', $instance)
    } else {
        $exe = $ElectronApp
        $options = @('--new-window', ('--user-data-dir="' + $profileDir + '"'), ('--extensions-dir="' + $profileDir + '\extensions"'), '--disable-extensions', '--disable-updates', '--disable-telemetry', '--skip-welcome', '--skip-release-notes')
    }
    $proc = Start-Process -FilePath $exe -ArgumentList $options -WorkingDirectory $profileDir -PassThru -WindowStyle Hidden
    try {
        $clock = [Diagnostics.Stopwatch]::StartNew()
        foreach ($second in 15,20,25) {
            Start-Sleep -Milliseconds ([Math]::Max(0, [int]($second*1000 - $clock.ElapsedMilliseconds)))
            $proc.Refresh()
            if ($proc.HasExited) { throw "$App closed before the sample" }
            $all = Get-CimInstance Win32_Process -Property ProcessId,ParentProcessId,Name
            $ids = @($proc.Id)
            do {
                $extra = @($all | Where-Object { $_.ParentProcessId -in $ids -and $_.ProcessId -notin $ids } | Select-Object -ExpandProperty ProcessId)
                $ids += $extra
            } while ($extra.Count)
            $counters = @(Get-CimInstance Win32_PerfFormattedData_PerfProc_Process | Where-Object { $_.IDProcess -in $ids })
            $names = @($all | Where-Object { $_.ProcessId -in $ids } | Select-Object -ExpandProperty Name)
            if ($counters.Count -ne $ids.Count -or $proc.HasExited) { throw "Incomplete $App process sample" }
            if ($App -eq 'Optimal' -and @($names | Where-Object { $_ -in 'optimal.exe','optimal-desktop.exe' }).Count -ne 1) { throw 'Expected one Optimal process'  }
            $row = [pscustomobject]@{
                App=$App; Pair=$Pair; Second=$second; Processes=$ids.Count
                PrivateMiB=[Math]::Round(($counters | Measure-Object WorkingSetPrivate -Sum).Sum/1MB,2)
                Window=($proc.MainWindowHandle -ne 0)
                Names=($names -join '|')
            }
            $row | Export-Csv -Path $Output -Append -NoTypeInformation
            Write-Host "$App $Pair $second s $($row.PrivateMiB) MiB $($row.Processes) processes, window $($row.Window)"
        }
    } finally {
        if (!$proc.HasExited) { $proc.Kill($true); $proc.WaitForExit(5000) | Out-Null }
        $proc.Dispose()
    }
}
foreach ($pair in 1..$Pairs) {
    $order = if ($pair % 2) { 'Optimal','Antigravity IDE' } else { 'Antigravity IDE','Optimal' }
    foreach ($app in $order) { Measure-WindowMemory $app $pair }
}
