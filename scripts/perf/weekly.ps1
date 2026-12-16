param([string]$Baseline = "target/perf/baseline.json")
$ErrorActionPreference = "Stop"
Push-Location (Resolve-Path (Join-Path $PSScriptRoot "../.."))
try {
    $options = @()
    if (Test-Path -LiteralPath $Baseline) { $options = @("--baseline", $Baseline) }
    python -B scripts/perf/run.py @options
    $firstExit = $LASTEXITCODE
    $incomplete = $firstExit -in 3, 4
    if ($firstExit -in 2, 4) {
        python -B scripts/perf/run.py @options --out target/perf/repeat
        if ($LASTEXITCODE -notin 0, 2, 3, 4) { throw "Repeat failed correctness checks" }
        $incomplete = $incomplete -or ($LASTEXITCODE -in 3, 4)
        $first = Get-Content target/perf/latest/alerts.json -Raw | ConvertFrom-Json
        $second = Get-Content target/perf/repeat/alerts.json -Raw | ConvertFrom-Json
        $confirmed = @($first | Where-Object { $_ -in $second })
        if ($confirmed.Count) { throw "Confirmed performance regressions in $confirmed" }
        Write-Output "No repeatable regressions. Keeping the previous baseline."
        $global:LASTEXITCODE = 0
    } elseif ($firstExit -in 0, 3) {
        # The regression baseline uses only complete, verified Optimal trials.
        Copy-Item -LiteralPath target/perf/latest/results.json -Destination $Baseline
    } else {
        throw "Incomplete Optimal results. Review target/perf/latest/results.json"
    }
    if ($incomplete) { throw "Reference comparison incomplete. Check the leaderboard and results.json." }
} finally {
    Pop-Location
}
