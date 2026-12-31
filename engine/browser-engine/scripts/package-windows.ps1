param(
    [string]$Out = '',
    [ValidateSet('combined', 'cef', 'wrapper')]
    [string]$Component = 'combined',
    [string]$SignThumbprint = $env:OPTIMAL_SIGN_THUMBPRINT,
    [string]$SignTimestampUrl = 'http://timestamp.digicert.com'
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
$SearchRoots = @($Release)
if ($env:CEF_PATH) { $SearchRoots += $env:CEF_PATH }
$SearchRoots += (Join-Path $Engine 'target\cef')
$SearchRoots += (Join-Path $Engine 'target\release\build')

$CefDll = $null
foreach ($root in $SearchRoots) {
    if ($root -and (Test-Path -LiteralPath $root -PathType Container)) {
        $CefDll = Get-ChildItem -Path $root -Recurse -Filter 'libcef.dll' -File -ErrorAction SilentlyContinue |
            Select-Object -First 1 -ExpandProperty FullName
        if ($CefDll) { break }
    }
}
if (-not $CefDll) { throw "Could not locate libcef.dll under: $($SearchRoots -join ', ')" }
$CefDir = Split-Path -Parent $CefDll
Write-Output "Using CEF runtime dir: $CefDir"

$Stage = Join-Path $Out 'stage-windows-x64'
$Bundle = Join-Path $Stage 'browser-engine'
if (Test-Path -LiteralPath $Stage) { Remove-Item -Recurse -Force -LiteralPath $Stage }
New-Item -ItemType Directory -Force -Path $Bundle | Out-Null

if ($Component -in @('combined', 'cef')) {
    foreach ($item in @('libcef.dll', 'chrome_elf.dll', 'dxcompiler.dll', 'dxil.dll', 'resources.pak', 'icudtl.dat', 'chrome_100_percent.pak', 'chrome_200_percent.pak', 'v8_context_snapshot.bin', 'snapshot_blob.bin', 'vk_swiftshader.dll', 'vk_swiftshader_icd.json', 'vulkan-1.dll', 'd3dcompiler_47.dll', 'libEGL.dll', 'libGLESv2.dll', 'CREDITS.html', 'LICENSE.txt')) {
        $src = Join-Path $CefDir $item
        if (Test-Path -LiteralPath $src -PathType Leaf) {
            Copy-Item -LiteralPath $src -Destination (Join-Path $Bundle $item)
        }
    }
    $Locales = Join-Path $CefDir 'locales'
    if (Test-Path -LiteralPath $Locales -PathType Container) {
        Copy-Item -Recurse -LiteralPath $Locales -Destination (Join-Path $Bundle 'locales')
    }
}

if ($Component -in @('combined', 'wrapper')) {
    $Bootstrap = Join-Path $CefDir 'bootstrap.exe'
    $DllSrc = Join-Path $Release 'optimal_browser_engine.dll'
    $ExeDst = Join-Path $Bundle 'optimal-browser-engine.exe'
    if ((Test-Path -LiteralPath $Bootstrap -PathType Leaf) -and (Test-Path -LiteralPath $DllSrc -PathType Leaf)) {
        Copy-Item -LiteralPath $Bootstrap -Destination $ExeDst
        Copy-Item -LiteralPath $DllSrc -Destination (Join-Path $Bundle 'optimal-browser-engine.dll')
    } else {
        Copy-Item -LiteralPath (Join-Path $Release 'optimal-browser-engine.exe') -Destination $ExeDst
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
        & $editbin /NOLOGO /STACK:8388608 $ExeDst
        if ($LASTEXITCODE -ne 0) { throw 'editbin failed' }
    }
}

if ($SignThumbprint) {
    $signtool = (Get-Command signtool.exe -ErrorAction SilentlyContinue).Source
    if (-not $signtool) {
        $signtool = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin" -Recurse -Filter 'signtool.exe' -ErrorAction SilentlyContinue |
            Where-Object { $_.FullName -like '*\x64\signtool.exe' } |
            Sort-Object FullName -Descending | Select-Object -First 1 -ExpandProperty FullName
    }
    if (-not $signtool) { throw 'SignThumbprint set but signtool.exe not found' }
    $ToSign = @('optimal-browser-engine.exe', 'optimal-browser-engine.dll', 'chrome_elf.dll') |
        ForEach-Object { Join-Path $Bundle $_ } |
        Where-Object { Test-Path -LiteralPath $_ -PathType Leaf }
    foreach ($pe in $ToSign) {
        & $signtool sign /sha1 $SignThumbprint /fd SHA256 /tr $SignTimestampUrl /td SHA256 $pe
        if ($LASTEXITCODE -ne 0) { throw "signtool failed on $pe" }
    }
}

$Required = switch ($Component) {
    'combined' { @('optimal-browser-engine.exe', 'libcef.dll', 'chrome_elf.dll', 'icudtl.dat') }
    'cef' { @('libcef.dll', 'chrome_elf.dll', 'icudtl.dat') }
    'wrapper' { @('optimal-browser-engine.exe') }
}
foreach ($required in $Required) {
    if (-not (Test-Path -LiteralPath (Join-Path $Bundle $required) -PathType Leaf)) {
        throw "Missing required staged runtime file: $required"
    }
}

$ArchiveName = switch ($Component) {
    'combined' { "optimal-browser-engine-$EngineVersion-windows-x64.tar.zst" }
    'cef' { "optimal-cef-$CefVersion-windows-x64.tar.zst" }
    'wrapper' { "optimal-browser-wrapper-$EngineVersion-windows-x64.tar.zst" }
}
$ArchivePath = Join-Path $Out $ArchiveName
if (Test-Path -LiteralPath $ArchivePath) { Remove-Item -Force -LiteralPath $ArchivePath }
& "$env:SystemRoot\System32\tar.exe" --format ustar --zstd -cf $ArchivePath -C $Stage 'browser-engine'
if ($LASTEXITCODE -ne 0) { throw 'tar failed' }

$Size = (Get-Item -LiteralPath $ArchivePath).Length
if ($Component -ne 'wrapper' -and $Size -lt 20000000) { throw "Packaged archive unexpectedly small: $Size bytes" }
$Sha256 = (Get-FileHash -LiteralPath $ArchivePath -Algorithm SHA256).Hash.ToLowerInvariant()
Set-Content -LiteralPath "$ArchivePath.sha256" -Value "$Sha256  $ArchiveName" -Encoding ascii

$Entry = @{
    'windows-x64' = @{
        url = $ArchiveName
        size = $Size
        sha256 = $Sha256
    }
}
$Index = @{
    schema = 1
    artifact = 'optimal-browser-engine'
    engine_version = $EngineVersion
    cef_version = $CefVersion
    targets = @{}
    cef_targets = @{}
    wrapper_targets = @{}
}
if ($Component -eq 'combined') { $Index.targets = $Entry }
elseif ($Component -eq 'cef') { $Index.cef_targets = $Entry }
else { $Index.wrapper_targets = $Entry }
$Index | ConvertTo-Json -Depth 5 | Set-Content -LiteralPath (Join-Path $Out 'index.json') -Encoding utf8
Write-Output "$ArchivePath ($Size bytes)"
Write-Output "sha256 $Sha256"
