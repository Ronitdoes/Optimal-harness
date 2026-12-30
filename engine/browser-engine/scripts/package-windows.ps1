param(
    [string]$Out = ''
)
$ErrorActionPreference = 'Stop'
$Engine = Split-Path -Parent $PSScriptRoot
if (-not $Out) { $Out = Join-Path $Engine 'target\dist' }
New-Item -ItemType Directory -Force -Path $Out | Out-Null

$Protocol = Get-Content -Raw (Join-Path $Engine 'src\protocol.rs')
$EngineVersion = [int][regex]::Match($Protocol, 'pub const ENGINE_VERSION: u32 = (\d+);').Groups[1].Value
$Lock = Get-Content -Raw (Join-Path $Engine 'Cargo.lock')
$CefVersion = [regex]::Match($Lock, 'name = "cef-dll-sys"\r?\nversion = "[^"]+\+([^"]+)"').Groups[1].Value
if (-not $EngineVersion -or -not $CefVersion) { throw 'Missing ENGINE_VERSION or cef-dll-sys version.' }

$Release = Join-Path $Engine 'target\release'
$Stage = Join-Path $Out 'stage-windows-x64'
$Bundle = Join-Path $Stage 'browser-engine'
if (Test-Path -LiteralPath $Stage) { Remove-Item -Recurse -Force -LiteralPath $Stage }
New-Item -ItemType Directory -Force -Path $Bundle | Out-Null

$Exe = Join-Path $Bundle 'optimal-browser-engine.exe'
Copy-Item -LiteralPath (Join-Path $Release 'optimal-browser-engine.exe') -Destination $Exe
foreach ($pattern in @('*.dll', '*.pak', '*.dat', '*.bin')) {
    Get-ChildItem -Path $Release -Filter $pattern -File -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -ne 'optimal_browser_engine.dll' } |
        Copy-Item -Destination $Bundle
}
$Locales = Join-Path $Release 'locales'
if (Test-Path -LiteralPath $Locales -PathType Container) {
    Copy-Item -Recurse -LiteralPath $Locales -Destination (Join-Path $Bundle 'locales')
}

$editbin = (Get-Command editbin.exe -ErrorAction SilentlyContinue).Source
if (-not $editbin) {
    $vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
    if (Test-Path -LiteralPath $vswhere) {
        $vs = & $vswhere -latest -products * -property installationPath | Select-Object -First 1
        if ($vs) {
            $editbin = Get-ChildItem "$vs\VC\Tools\MSVC" -Recurse -Filter 'editbin.exe' -ErrorAction SilentlyContinue |
                Sort-Object FullName -Descending | Select-Object -First 1 -ExpandProperty FullName
        }
    }
}
if ($editbin) {
    & $editbin /NOLOGO /STACK:8388608 $Exe
    if ($LASTEXITCODE -ne 0) { throw 'editbin failed' }
}

$ArchiveName = "optimal-browser-engine-$EngineVersion-windows-x64.tar.zst"
$ArchivePath = Join-Path $Out $ArchiveName
if (Test-Path -LiteralPath $ArchivePath) { Remove-Item -Force -LiteralPath $ArchivePath }
& "$env:SystemRoot\System32\tar.exe" --format ustar --zstd -cf $ArchivePath -C $Stage 'browser-engine'
if ($LASTEXITCODE -ne 0) { throw 'tar failed' }

$Size = (Get-Item -LiteralPath $ArchivePath).Length
$Sha256 = (Get-FileHash -LiteralPath $ArchivePath -Algorithm SHA256).Hash.ToLowerInvariant()
Set-Content -LiteralPath "$ArchivePath.sha256" -Value "$Sha256  $ArchiveName" -Encoding ascii

$Index = @{
    schema = 1
    artifact = 'optimal-browser-engine'
    engine_version = $EngineVersion
    cef_version = $CefVersion
    targets = @{
        'windows-x64' = @{
            url = $ArchiveName
            size = $Size
            sha256 = $Sha256
        }
    }
}
$Index | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $Out 'index.json') -Encoding utf8
Write-Output "$ArchivePath ($Size bytes)"
Write-Output "sha256 $Sha256"
