[CmdletBinding()]
param(
    [string] $IsccPath = 'ISCC.exe',
    [switch] $Offline
)

$ErrorActionPreference = 'Stop'
$repo = Split-Path -Parent $PSScriptRoot
$compiler = (Get-Command $IsccPath -CommandType Application -ErrorAction Stop).Source

Push-Location -LiteralPath $repo
try {
    $toolchain = & rustc -vV
    if ($LASTEXITCODE -ne 0 -or $toolchain -notcontains 'release: 1.100.0' -or
        $toolchain -notcontains 'host: x86_64-pc-windows-gnu') {
        throw 'Use Rust 1.100.0 for x86_64-pc-windows-gnu. See docs/phase-0.md.'
    }

    $cargoOptions = @('--locked')
    if ($Offline) { $cargoOptions += '--offline' }
    $metadata = & cargo metadata @cargoOptions --format-version 1 --no-deps
    if ($LASTEXITCODE -ne 0) { throw 'Cargo could not read the release version.' }
    $metadata = $metadata | ConvertFrom-Json
    $version = ($metadata.packages | Where-Object name -eq 'optimal-cli').version
    if ($version -notmatch '^(\d+\.\d+\.\d+)(?:[-+][0-9A-Za-z.+-]+)?$') {
        throw 'The release requires a valid Cargo package version.'
    }
    $numericVersion = $Matches[1]

    $executables = @{}
    & cargo build @cargoOptions --release -p optimal-cli -p optimal-desktop --features optimal-cli/service --bins --message-format=json-render-diagnostics |
        ForEach-Object {
            $message = $_ | ConvertFrom-Json
            if ($message.reason -eq 'compiler-artifact' -and $message.executable) {
                $executables[$message.target.name] = $message.executable
            }
            if ($message.reason -eq 'compiler-message' -and $message.message.rendered) {
                [Console]::Error.Write($message.message.rendered)
            }
        }
    if ($LASTEXITCODE -ne 0) { throw 'The Windows release build failed.' }

    $cli = $executables['optimal']
    $desktop = $executables['optimal-desktop']
    foreach ($target in @('optimal', 'optimal-desktop')) {
        $binary = $executables[$target]
        $expectedSubsystem = if ($target -eq 'optimal-desktop') { 2 } else { 3 }
        if (!$binary -or !(Test-Path -LiteralPath $binary -PathType Leaf)) {
            throw 'Cargo did not produce both release binaries.'
        }
        $stream = [IO.File]::OpenRead($binary)
        $reader = [IO.BinaryReader]::new($stream)
        try {
            $stream.Position = 0x3c
            $peOffset = $reader.ReadUInt32()
            $stream.Position = $peOffset
            if ($reader.ReadUInt32() -ne 0x4550 -or $reader.ReadUInt16() -ne 0x8664) {
                throw "Cargo produced a binary that is not Windows x64: $binary"
            }
            $optionalHeader = $peOffset + 24
            $stream.Position = $optionalHeader
            if ($reader.ReadUInt16() -ne 0x20b) { throw "Expected a PE32+ executable for $target." }
            $stream.Position = $optionalHeader + 68
            if ($reader.ReadUInt16() -ne $expectedSubsystem) {
                throw "Unexpected Windows subsystem for $target. Expected $expectedSubsystem."
            }
        } finally {
            $reader.Dispose()
        }
    }

    $cliHash = (Get-FileHash -LiteralPath $cli -Algorithm SHA256).Hash.ToLowerInvariant()
    $desktopHash = (Get-FileHash -LiteralPath $desktop -Algorithm SHA256).Hash.ToLowerInvariant()
    $payloadId = $cliHash.Substring(0, 12) + $desktopHash.Substring(0, 12)
    $dist = (New-Item -ItemType Directory -Force -Path (Join-Path $repo 'target/dist')).FullName
    $script = Join-Path $PSScriptRoot 'optimal.iss'
    & $compiler "/O$dist" "/DOptVersion=$version" "/DOptNumericVersion=$numericVersion" `
        "/DOptPayloadId=$payloadId" "/DOptCliPath=$cli" "/DOptDesktopPath=$desktop" `
        "/DOptCliHash=$cliHash" "/DOptDesktopHash=$desktopHash" $script
    if ($LASTEXITCODE -ne 0) { throw 'Inno Setup could not build the installer.' }

    $name = "optimal-$version-windows-x64-setup.exe"
    $installer = Join-Path $dist $name
    $hash = (Get-FileHash -LiteralPath $installer -Algorithm SHA256).Hash.ToLowerInvariant()
    Set-Content -LiteralPath "$installer.sha256" -Value "$hash  $name" -Encoding ascii
    Write-Output $installer
    Write-Output "$installer.sha256"
} finally {
    Pop-Location
}
