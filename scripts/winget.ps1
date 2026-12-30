# Write the winget manifests for a published release to target/winget, and
# validate them. They are for a pull request to microsoft/winget-pkgs.
# Usage: pwsh scripts/winget.ps1 [-Version X.Y.Z]
# The version is the one in Cargo.toml unless given. Needs the GitHub CLI.
param([string]$Version)
$ErrorActionPreference = 'Stop'
Push-Location (Join-Path $PSScriptRoot '..')
try {
    if (-not $Version) {
        $Version = (Select-String -Path Cargo.toml -Pattern '^version = "(.*)"' | Select-Object -First 1).Matches[0].Groups[1].Value
    }
    $repo = 'razzamatazm/nightport'
    $file = "Nightport-v$Version-windows-x64.exe"
    $release = gh release view "v$Version" --repo $repo --json 'assets,publishedAt' | ConvertFrom-Json -DateKind String
    if ($LASTEXITCODE -ne 0) { throw "no release v$Version" }
    $asset = $release.assets | Where-Object name -eq $file
    if (-not $asset) { throw "release v$Version has no $file" }
    $hash = $asset.digest -replace '^sha256:', ''
    if ($hash -notmatch '^[0-9a-f]{64}$') { throw 'GitHub gave no SHA-256 for the download' }

    $id = 'Razzamatazm.Nightport'
    # The layout of the winget-pkgs repository, ready to copy into it.
    $dir = Join-Path $PWD "target/winget/manifests/r/Razzamatazm/Nightport/$Version"
    New-Item -ItemType Directory -Force $dir | Out-Null
    $schema = '1.28.0'
    $write = {
        param($name, $type, $body)
        $text = "# yaml-language-server: `$schema=https://aka.ms/winget-manifest.$type.$schema.schema.json`n`n" +
            "PackageIdentifier: $id`nPackageVersion: $Version`n$body`nManifestType: $type`nManifestVersion: $schema`n"
        Set-Content -NoNewline -Path (Join-Path $dir $name) -Value $text.Replace("`r`n", "`n")
    }
    & $write "$id.yaml" 'version' 'DefaultLocale: en-US'
    & $write "$id.installer.yaml" 'installer' @"
InstallerType: portable
MinimumOSVersion: 10.0.22000.0
Commands:
- nightport
ReleaseDate: $($release.publishedAt.Substring(0, 10))
Installers:
- Architecture: x64
  InstallerUrl: https://github.com/$repo/releases/download/v$Version/$file
  InstallerSha256: $($hash.ToUpper())
"@
    & $write "$id.locale.en-US.yaml" 'defaultLocale' @"
PackageLocale: en-US
Publisher: Razzamatazm
PublisherUrl: https://github.com/razzamatazm
PublisherSupportUrl: https://github.com/$repo/issues
PrivacyUrl: https://github.com/$repo/blob/main/docs/privacy.md
PackageName: Nightport
PackageUrl: https://github.com/$repo
License: GPL-3.0-only
LicenseUrl: https://github.com/$repo/blob/v$Version/LICENSE
ShortDescription: Low-latency viewer and recorder for USB capture cards, with instant replay.
Moniker: nightport
Tags:
- capture-card
- game-capture
- instant-replay
- recorder
ReleaseNotesUrl: https://github.com/$repo/releases/tag/v$Version
"@
    winget validate --manifest $dir
    if ($LASTEXITCODE -ne 0) { throw 'winget does not accept the manifests' }
    Write-Output $dir
} finally {
    Pop-Location
}
