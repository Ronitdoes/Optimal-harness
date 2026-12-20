$ErrorActionPreference = 'Stop'
$workspace = & cargo metadata --format-version 1 --no-deps --locked | ConvertFrom-Json
if ($LASTEXITCODE) { throw 'Failed to load Cargo metadata' }
$libraries = @('optimal-core', 'optimal-providers', 'optimal-workspace', 'optimal-runtime')
$allowed = @{
    'optimal-core' = @()
    'optimal-providers' = @('optimal-core')
    'optimal-workspace' = @('optimal-core')
    'optimal-runtime' = @('optimal-core', 'optimal-providers', 'optimal-workspace')
    'optimal-desktop' = $libraries
    'optimal-integration' = $libraries
}
foreach ($package in $workspace.packages) {
    if (!$allowed.ContainsKey($package.name)) { throw "Missing boundary rules for $($package.name)" }
    foreach ($dependency in $package.dependencies) {
        if ($dependency.name -in $workspace.packages.name -and $dependency.name -notin $allowed[$package.name]) {
            throw "$($package.name) must not depend on $($dependency.name)"
        }
    }
}
$target = if ($IsLinux) { 'x86_64-unknown-linux-gnu' } elseif ($IsMacOS) { 'aarch64-apple-darwin' } else { 'x86_64-pc-windows-gnu' }
foreach ($package in @('optimal-core', 'optimal-runtime')) {
    $tree = & cargo tree --locked -p $package --all-features --target $target --prefix none
    if ($LASTEXITCODE) { throw "Failed to inspect $package" }
    if ($tree -match '^gpui') { throw "Unexpected GPUI dependency in $package" }
}
Write-Output 'Workspace dependency boundaries passed.'
