#Requires -Version 5.1
<#
.SYNOPSIS
  Build the unsigned Windows v0.2 NSIS setup.exe and its SHA256SUMS.

.DESCRIPTION
  Ticket 061 (SPEC §18.8). Steps:
    1. Vendor the official Wintun 0.14.1 DLL + license (verified SHA256).
    2. Build net-engine.exe for x86_64-pc-windows-msvc.
    3. Stage it as a Tauri sidecar named with the target triple; Tauri strips
       the triple when bundling, so it lands as `net-engine.exe` next to
       `p2p-net.exe`.
    4. Build the frontend and run `tauri build --target ...`.
    5. Rename the NSIS output to the documented asset name and write
       SHA256SUMS, taking the version from tauri.conf.json.

  This script does not sign the installer. SPEC §18.8.6: v0.2 is unsigned and
  the release notes must say Windows SmartScreen will show "unknown publisher".

  Run on Windows with the MSVC toolchain, Node and NSIS (Tauri downloads its
  NSIS toolchain automatically). A Linux host cannot run this script.
#>
[CmdletBinding()]
param(
  [switch]$SkipVendor
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$target = 'x86_64-pc-windows-msvc'
$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$guiDir = Join-Path $repoRoot 'gui'
$tauriDir = Join-Path $guiDir 'src-tauri'
$confPath = Join-Path $tauriDir 'tauri.conf.json'

if (-not $SkipVendor) {
  & (Join-Path $PSScriptRoot 'vendor-wintun.ps1')
  if ($LASTEXITCODE -ne 0) { throw 'Wintun vendoring failed' }
}

Write-Host "Building net-engine for $target"
Push-Location $repoRoot
try {
  & cargo build --locked --release -p net-engine --target $target
  if ($LASTEXITCODE -ne 0) { throw 'cargo build net-engine failed' }
}
finally {
  Pop-Location
}

$engineSrc = Join-Path $repoRoot "target\$target\release\net-engine.exe"
if (-not (Test-Path -LiteralPath $engineSrc -PathType Leaf)) {
  throw "net-engine.exe not found at $engineSrc"
}
$sidecarDir = Join-Path $tauriDir 'binaries'
New-Item -ItemType Directory -Force -Path $sidecarDir | Out-Null
$sidecar = Join-Path $sidecarDir "net-engine-$target.exe"
Copy-Item -LiteralPath $engineSrc -Destination $sidecar -Force
Write-Host "Staged sidecar at $sidecar"

$bundleOverlay = Join-Path $tauriDir 'tauri.bundle.conf.json'
if (-not (Test-Path -LiteralPath $bundleOverlay -PathType Leaf)) {
  throw "bundle overlay not found at $bundleOverlay"
}

Write-Host 'Building the frontend and NSIS bundle'
Push-Location $guiDir
try {
  & npm ci --no-audit --no-fund
  if ($LASTEXITCODE -ne 0) { throw 'npm ci failed' }
  & npm run build
  if ($LASTEXITCODE -ne 0) { throw 'frontend build failed' }
  & npx tauri build --target $target --config $bundleOverlay
  if ($LASTEXITCODE -ne 0) { throw 'tauri build failed' }
}
finally {
  Pop-Location
}

$bundleCandidates = @(
  (Join-Path $guiDir "target\$target\release\bundle\nsis"),
  (Join-Path $tauriDir "target\$target\release\bundle\nsis")
)
$setup = $null
foreach ($dir in $bundleCandidates) {
  if (Test-Path -LiteralPath $dir -PathType Container) {
    $setup = Get-ChildItem -LiteralPath $dir -Filter '*-setup.exe' | Select-Object -First 1
    if ($null -ne $setup) { break }
  }
}
if ($null -eq $setup) {
  throw "No NSIS setup.exe found under: $($bundleCandidates -join '; ')"
}

$version = (Get-Content -LiteralPath $confPath -Raw | ConvertFrom-Json).version
$assetName = "p2p-net-v$version-windows-x64-setup.exe"
$distDir = Join-Path $repoRoot 'dist\windows'
New-Item -ItemType Directory -Force -Path $distDir | Out-Null
$assetPath = Join-Path $distDir $assetName
Copy-Item -LiteralPath $setup.FullName -Destination $assetPath -Force

$hash = (Get-FileHash -Algorithm SHA256 -Path $assetPath).Hash.ToLowerInvariant()
$sumsPath = Join-Path $distDir 'SHA256SUMS'
# LF, not PowerShell's default CRLF, so the documented Linux
# `sha256sum -c SHA256SUMS` works too.
[System.IO.File]::WriteAllText(
    $sumsPath,
    "$hash  $assetName`n",
    [System.Text.Encoding]::ASCII
)

Write-Host "Built $assetPath"
Write-Host "Wrote $sumsPath"
Get-Content -LiteralPath $sumsPath
