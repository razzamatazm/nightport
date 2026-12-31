# Build the release program as "Nightport.exe": one file, with its icon,
# that opens no console window. The Windows counterpart of bundle.sh.
# Usage: pwsh scripts/bundle.ps1 [-Open] [-Store]
# -Store leaves out the check for updates: the Microsoft Store does that itself.
param([switch]$Open, [switch]$Store)
$ErrorActionPreference = 'Stop'
Push-Location (Join-Path $PSScriptRoot '..')
try {
    # Run the native compiler in MSYS2, leaving the application's MSVC
    # build and its PATH alone.
    $root = $env:NIGHTPORT_MSYS2 ?? 'C:\msys64'
    $bash = Join-Path $root 'usr/bin/bash.exe'
    $oldSystem, $oldHere = $env:MSYSTEM, $env:CHERE_INVOKING
    try {
        $env:MSYSTEM = 'UCRT64'
        $env:CHERE_INVOKING = '1'
        & $bash -lc 'bash scripts/build-ffmpeg.sh'
        if ($LASTEXITCODE -ne 0) { throw 'FFmpeg build failed' }
    } finally {
        $env:MSYSTEM, $env:CHERE_INVOKING = $oldSystem, $oldHere
    }
    & ./target/media/ffmpeg.exe -version | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'FFmpeg cannot run outside MSYS2' }
    # Built apart from the ordinary release build, which keeps its console for the test flags.
    $features = $Store ? @('--no-default-features', '--features', 'bundle') : @('--features', 'embed-ffmpeg')
    $previousHelper = $env:NIGHTPORT_FFMPEG
    try {
        $env:NIGHTPORT_FFMPEG = (Resolve-Path target/media/ffmpeg.exe).Path
        cargo build --release @features --target-dir target/bundle
        if ($LASTEXITCODE -ne 0) { throw 'the build failed' }
    } finally {
        $env:NIGHTPORT_FFMPEG = $previousHelper
    }
    $app = Join-Path $PWD 'target/Nightport.exe'
    Copy-Item target/bundle/release/nightport.exe $app
    Write-Output $app
    if ($Open) { Start-Process $app }
} finally {
    Pop-Location
}
