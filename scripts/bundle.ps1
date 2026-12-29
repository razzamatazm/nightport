# Build the release program as "Genki Arcade.exe": one file, with its icon,
# that opens no console window. The Windows counterpart of bundle.sh.
# Usage: pwsh scripts/bundle.ps1 [-Open]
param([switch]$Open)
$ErrorActionPreference = 'Stop'
Push-Location (Join-Path $PSScriptRoot '..')
try {
    # Built apart from the ordinary release build, which keeps its console for the test flags.
    cargo build --release --features bundle --target-dir target/bundle
    if ($LASTEXITCODE -ne 0) { throw 'the build failed' }
    $app = Join-Path $PWD 'target/Genki Arcade.exe'
    Copy-Item target/bundle/release/arcade.exe $app
    Write-Output $app
    if ($Open) { Start-Process $app }
} finally {
    Pop-Location
}
