# Zero-dependency Windows installer for Manta CLI, Hub, and Node.
# Requires only Rust (cargo) installed natively on Windows.
# Usage: powershell -ExecutionPolicy Bypass -File .\scripts\install-win.ps1

$ErrorActionPreference = 'Stop'

$RepoRoot = Split-Path -Parent $PSScriptRoot
$BinDir = Join-Path $env:USERPROFILE '.local\bin'

Write-Host "[manta] Building release binaries (rustcode, rustcode-hub, rustcode-node)..." -ForegroundColor Cyan
Push-Location $RepoRoot
try {
    cargo build --release --bin rustcode --bin rustcode-hub --bin rustcode-node
    if ($LASTEXITCODE -ne 0) {
        throw "cargo build failed with exit code $LASTEXITCODE"
    }
} finally {
    Pop-Location
}

New-Item -ItemType Directory -Force -Path $BinDir | Out-Null

$ReleaseDir = Join-Path $RepoRoot 'target\release'
$Pairs = @(
    @{ Src = 'rustcode.exe';      Dst = @('manta.exe', 'rustcode.exe') },
    @{ Src = 'rustcode-hub.exe';  Dst = @('manta-hub.exe', 'rustcode-hub.exe') },
    @{ Src = 'rustcode-node.exe'; Dst = @('manta-node.exe', 'rustcode-node.exe') }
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

Write-Host "[manta] Installed manta.exe, manta-hub.exe, manta-node.exe to $BinDir" -ForegroundColor Green
Write-Host "[manta] Open a new PowerShell window and run 'manta' or 'manta-node --hub ws://<hub-ip>:7700/ws/node --name win-pc'." -ForegroundColor Cyan
