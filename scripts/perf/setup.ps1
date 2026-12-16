# Pinned Windows CLI releases, installed locally without altering user profiles.
$ErrorActionPreference = "Stop"
$root = Resolve-Path (Join-Path $PSScriptRoot "../..")
$tools = Join-Path $root "target/perf/tools"
New-Item -ItemType Directory -Force -Path $tools | Out-Null
npm.cmd install --prefix $tools --no-audit --no-fund --ignore-scripts --no-save "@earendil-works/pi-coding-agent@1.6.0" "@opencode/cli-windows-x64@2.4.1"
if ($LASTEXITCODE -ne 0) { throw "npm install failed" }
$release = Invoke-RestMethod -Uri "https://build.stencil.so/api/products/omp/versions/19.1.1/windows-x86_64"
$sha = "4e18f472975bb87f9b1992f1d5981b9a1403fd559cdb3eb96f1f1a7d709096ef"
if ($release.build.version -ne "19.1.1" -or $release.file.sha256 -ne $sha -or $release.download -notlike "https://*") {
    throw "Unexpected OMP release"
}
$file = Join-Path $tools "omp.exe"
Invoke-WebRequest -Uri $release.download -OutFile "$file.download" -TimeoutSec 600
if ((Get-FileHash -LiteralPath "$file.download").Hash -ne $sha) { throw "OMP checksum mismatch" }
Move-Item -LiteralPath "$file.download" -Destination $file -Force
