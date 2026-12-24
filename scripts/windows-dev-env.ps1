$ErrorActionPreference = 'Stop'

$env:RUSTUP_TOOLCHAIN = '1.100.0-x86_64-pc-windows-gnu'
$env:RUSTFLAGS = '-C link-self-contained=yes'
$env:CARGO_PROFILE_DEV_DEBUG = '0'

if (-not $env:GPUI_FXC_PATH) {
    $kits = @(
        (Join-Path ${env:ProgramFiles(x86)} 'Windows Kits\10\bin'),
        (Join-Path $env:ProgramFiles 'Windows Kits\10\bin')
    ) | Where-Object { $_ -and (Test-Path $_) }
    foreach ($root in $kits) {
        $fxc = Get-ChildItem -Path $root -Directory |
            Sort-Object Name -Descending |
            ForEach-Object { Join-Path $_.FullName 'x64\fxc.exe' } |
            Where-Object { Test-Path $_ } |
            Select-Object -First 1
        if ($fxc) {
            $env:GPUI_FXC_PATH = $fxc
            break
        }
    }
}

$gcc = Get-Command gcc.exe -ErrorAction SilentlyContinue
if ($gcc) {
    $ktmw = (& $gcc.Source -print-file-name=libktmw32.a 2>$null | Select-Object -First 1)
    if ($ktmw) {
        $ktmw = $ktmw.Trim()
    }
    if (-not $ktmw -or $ktmw -eq 'libktmw32.a') {
        $imports = New-Item -ItemType Directory -Force -Path target/phase0-imports
        Push-Location $imports.FullName
        try {
            & gendef.exe "$env:SystemRoot\System32\ktmw32.dll"
            if ($LASTEXITCODE -ne 0) { throw 'gendef failed' }
            & dlltool.exe --dllname ktmw32.dll --input-def ktmw32.def --output-lib libktmw32.a
            if ($LASTEXITCODE -ne 0) { throw 'dlltool failed' }
        } finally {
            Pop-Location
        }
        $env:LIBRARY_PATH = $imports.FullName
    }
}

$ar = Get-Command ar.exe -ErrorAction SilentlyContinue
if ($gcc) {
    $env:CC_x86_64_unknown_linux_gnu = $gcc.Source
}
if ($ar) {
    $env:AR_x86_64_unknown_linux_gnu = $ar.Source
}

Write-Host 'Windows development environment ready. Dot-source this script to keep the variables in the current shell.'
