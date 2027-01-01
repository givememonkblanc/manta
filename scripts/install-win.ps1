# Zero-dependency Windows installer for Manta CLI, Hub, and Node.
# Requires only Rust (cargo) installed natively on Windows.
# Usage: powershell -ExecutionPolicy Bypass -File .\scripts\install-win.ps1

param([switch]$WithIDE)
$ErrorActionPreference = 'Stop'

if ($WithIDE) {
    # The IDE installer selects its tested CLI pair, even when standalone CLI is newer.
    Invoke-RestMethod 'https://raw.githubusercontent.com/givememonkblanc/manta-ide/main/install.ps1' | Invoke-Expression
    return
}

$RepoRoot = Split-Path -Parent $PSScriptRoot
$BinDir = Join-Path $env:USERPROFILE '.local\bin'

Write-Host "[manta] Building release binaries (manta, pado, manta-hub, manta-node)..." -ForegroundColor Cyan
Push-Location $RepoRoot
try {
    cargo build --release --locked --bin pado --bin manta --bin manta-hub --bin manta-node
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build failed with exit code $LASTEXITCODE"
    }
} finally {
    Pop-Location
}

New-Item -ItemType Directory -Force -Path $BinDir | Out-Null

$ReleaseDir = Join-Path $RepoRoot 'target\release'
if ((& "$ReleaseDir/pado.exe" --version) -ne ("pado " + (& "$ReleaseDir/manta.exe" ide-info | ConvertFrom-Json).version)) {
    throw 'Manta and Pado versions differ'
}
$Pairs = @(
    @{ Src = 'pado.exe';           Dst = @('pado.exe') },
    @{ Src = 'manta.exe';          Dst = @('manta.exe') },
    @{ Src = 'manta-hub.exe';  Dst = @('manta-hub.exe') },
    @{ Src = 'manta-node.exe'; Dst = @('manta-node.exe') }
)

foreach ($p in $Pairs) {
    $srcPath = Join-Path $ReleaseDir $p.Src
    if (-not (Test-Path $srcPath)) {
        throw "Expected binary not found: $srcPath"
    }
    foreach ($dstName in $p.Dst) {
        Copy-Item -Force $srcPath (Join-Path $BinDir $dstName)
    }
}

$CurrentUserPath = [Environment]::GetEnvironmentVariable('Path', 'User')
$PathEntries = @()
if ($CurrentUserPath) {
    $PathEntries = $CurrentUserPath.Split(';') | Where-Object { $_ -and $_.Trim() -ne '' }
}
if (-not ($PathEntries -contains $BinDir)) {
    $NewPath = (($PathEntries + $BinDir) -join ';')
    [Environment]::SetEnvironmentVariable('Path', $NewPath, 'User')
    Write-Host "[manta] Added $BinDir to User PATH." -ForegroundColor Green
}

Write-Host "[manta] Installed manta.exe, pado.exe, manta-hub.exe, manta-node.exe to $BinDir" -ForegroundColor Green
Write-Host "[manta] Open a new PowerShell window and run 'manta' or 'manta-node --hub ws://<hub-ip>:7700/ws/node --name win-pc'." -ForegroundColor Cyan
