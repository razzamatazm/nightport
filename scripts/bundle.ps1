# Build the release program as "Nightport.exe": one file, with its icon,
# that opens no console window. The Windows counterpart of bundle.sh.
# Usage: pwsh scripts/bundle.ps1 [-Open] [-Store]
# -Store leaves out the check for updates: the Microsoft Store does that itself.
param([switch]$Open, [switch]$Store)
$ErrorActionPreference = 'Stop'
Push-Location (Join-Path $PSScriptRoot '..')
try {
    # Built apart from the ordinary release build, which keeps its console for the test flags.
    $features = $Store ? @('--no-default-features') : @()
    cargo build --release @features --features bundle --target-dir target/bundle
    if ($LASTEXITCODE -ne 0) { throw 'the build failed' }
    $app = Join-Path $PWD 'target/Nightport.exe'
    Copy-Item target/bundle/release/nightport.exe $app
    Write-Output $app
    if ($Open) { Start-Process $app }
} finally {
    Pop-Location
}
