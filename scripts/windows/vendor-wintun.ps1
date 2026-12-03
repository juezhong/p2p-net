#Requires -Version 5.1
<#
.SYNOPSIS
  Vendor the official Wintun 0.14.1 AMD64 DLL and its Prebuilt Binaries License.

.DESCRIPTION
  p2p-net does not commit the Wintun binary or license text (ticket 061,
  SPEC §18.5.1/§18.8.3). This script downloads the official release ZIP,
  verifies the archive SHA256, extracts the AMD64 DLL and license, verifies
  the DLL SHA256, and copies both next to the Tauri configuration so the
  bundler can package them. It never invents or edits either file.

  Run from anywhere; paths are resolved relative to the repository root.
#>
[CmdletBinding()]
param(
  [string]$Version = '0.14.1'
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

# Official release archive and the two independent hashes (SPEC §18.5.1):
#  - the ZIP is what we download and verify as a whole;
#  - the extracted DLL is what the runtime verifies at load time.
$zipSha256 = '07c256185d6ee3652e09fa55c0b673e2624b565e02c4b9091c79ca7d2f24ef51'
$dllSha256 = 'e5da8447dc2c320edc0fc52fa01885c103de8c118481f683643cacc3220dafce'
$url = "https://www.wintun.net/builds/wintun-$Version.zip"

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$outDir = Join-Path $repoRoot 'gui\src-tauri\third-party'

function Assert-Sha256 {
  param(
    [Parameter(Mandatory = $true)][string]$Path,
    [Parameter(Mandatory = $true)][string]$Expected,
    [Parameter(Mandatory = $true)][string]$Label
  )

  $actual = (Get-FileHash -Algorithm SHA256 -Path $Path).Hash.ToLowerInvariant()
  if ($actual -ne $Expected.ToLowerInvariant()) {
    throw "$Label SHA256 mismatch: expected $Expected, got $actual (refusing to package an unofficial file)"
  }
  Write-Host "$Label SHA256 OK: $actual"
}

$workDir = Join-Path ([System.IO.Path]::GetTempPath()) ("p2p-net-wintun-" + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $workDir | Out-Null

try {
  $zipPath = Join-Path $workDir "wintun-$Version.zip"
  Write-Host "Downloading $url"
  Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $zipPath
  Assert-Sha256 -Path $zipPath -Expected $zipSha256 -Label "wintun-$Version.zip"

  $extractDir = Join-Path $workDir 'extract'
  Expand-Archive -Path $zipPath -DestinationPath $extractDir -Force

  $dllPath = Join-Path $extractDir 'wintun\bin\amd64\wintun.dll'
  $licensePath = Join-Path $extractDir 'wintun\LICENSE.txt'
  if (-not (Test-Path -LiteralPath $dllPath -PathType Leaf)) {
    throw "The official archive did not contain wintun/bin/amd64/wintun.dll"
  }
  if (-not (Test-Path -LiteralPath $licensePath -PathType Leaf)) {
    throw "The official archive did not contain wintun/LICENSE.txt"
  }
  Assert-Sha256 -Path $dllPath -Expected $dllSha256 -Label 'wintun.dll (amd64)'

  New-Item -ItemType Directory -Force -Path $outDir | Out-Null
  Copy-Item -LiteralPath $dllPath -Destination (Join-Path $outDir 'wintun.dll') -Force
  Copy-Item -LiteralPath $licensePath -Destination (Join-Path $outDir 'wintun-LICENSE.txt') -Force

  $copiedDll = Join-Path $outDir 'wintun.dll'
  Assert-Sha256 -Path $copiedDll -Expected $dllSha256 -Label 'vendored wintun.dll'
  Write-Host "Vendored Wintun $Version into $outDir"
}
finally {
  Remove-Item -Recurse -Force -LiteralPath $workDir -ErrorAction SilentlyContinue
}
