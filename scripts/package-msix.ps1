# Build the package for the Microsoft Store, "target/Nightport.msix".
# It is not signed: the Store signs it. Windows will not install it as it is.
# Usage: pwsh scripts/package-msix.ps1 [-Register]
# -Register installs the unpacked files for this user, to test the app as the
# Store installs it. Needs Developer Mode. Undo it with
# Get-AppxPackage 18462Razzamatazm.Nightport | Remove-AppxPackage
param([switch]$Register)
$ErrorActionPreference = 'Stop'
Push-Location (Join-Path $PSScriptRoot '..')
try {
    $kit = Get-ChildItem "${env:ProgramFiles(x86)}\Windows Kits\10\bin\10.*\x64\makeappx.exe" |
        Sort-Object { [version]$_.Directory.Parent.Name } | Select-Object -Last 1
    if (-not $kit) { throw 'makeappx.exe not found: install the Windows SDK' }
    $makeappx = $kit.FullName
    $makepri = Join-Path $kit.DirectoryName 'makepri.exe'

    & (Join-Path $PSScriptRoot 'bundle.ps1') -Store | Out-Null

    # The Store keeps the fourth number for itself: it has to be 0.
    $line = Select-String -Path Cargo.toml -Pattern '^version = "([1-9]\d*\.\d+\.\d+)"' | Select-Object -First 1
    if (-not $line) { throw 'the Store needs a plain X.Y.Z version in Cargo.toml, 1.0.0 or later' }
    $version = "$($line.Matches[0].Groups[1].Value).0"

    $files = Join-Path $PWD 'target/msix'
    $package = Join-Path $PWD 'target/Nightport.msix'
    if (Test-Path $files) { Remove-Item -Recurse -Force $files }
    New-Item -ItemType Directory $files | Out-Null
    Copy-Item target/Nightport.exe, target/media/ffmpeg.exe, LICENSE $files
    Copy-Item -Recurse assets/msix/images $files
    (Get-Content -Raw assets/msix/AppxManifest.xml).Replace('__VERSION__', $version) |
        Set-Content -NoNewline (Join-Path $files 'AppxManifest.xml')

    # The index by which Windows finds the image for a size or a scale.
    $config = Join-Path $PWD 'target/priconfig.xml'
    & $makepri createconfig /cf $config /dq en-us /o | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'makepri createconfig failed' }
    # One package holds every scale, so the index is not split up either.
    $xml = [xml](Get-Content -Raw $config)
    $split = $xml.SelectSingleNode('//packaging')
    if ($split) { [void]$split.ParentNode.RemoveChild($split) }
    $xml.Save($config)
    & $makepri new /pr $files /cf $config /mn (Join-Path $files 'AppxManifest.xml') /of (Join-Path $files 'resources.pri') /o | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'makepri new failed' }

    & $makeappx pack /d $files /p $package /o | Out-Null
    if ($LASTEXITCODE -ne 0) { throw 'makeappx failed' }
    Write-Output "$package ($version)"
    if ($Register) { Add-AppxPackage -Register (Join-Path $files 'AppxManifest.xml') }
} finally {
    Pop-Location
}
