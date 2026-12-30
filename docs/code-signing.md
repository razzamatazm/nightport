# Code signing policy

| Download | Signed by |
| --- | --- |
| macOS `.dmg` | The maintainer's Apple Developer ID, and notarised by Apple |
| Microsoft Store | Microsoft |
| Windows `.exe` | Not signed yet |

We plan to sign the Windows `.exe` through the SignPath Foundation's program
for open source projects. Once it accepts Nightport, this applies: Free code
signing provided by [SignPath.io](https://signpath.io), certificate by
[SignPath Foundation](https://signpath.org).

## What gets signed

Only builds of the source in this repository. The Windows program is built by
[GitHub Actions](../.github/workflows/release.yml) from a version tag, and each
release is approved by hand before it is signed.

## Roles

- Committers and reviewers: [razzamatazm](https://github.com/razzamatazm)
- Approvers: [razzamatazm](https://github.com/razzamatazm)

Changes from anyone else are reviewed by a committer before they are merged.

## Privacy

See the [privacy policy](privacy.md). Nightport does not transfer any
information to other systems unless the user asks it to check for updates.

## Removing Nightport

Windows: delete the `.exe`, and the `Nightport` folder in `%APPDATA%` for its
settings. Mac: delete the app, and the `Nightport` folder in
`~/Library/Application Support`. Recordings and screenshots stay.
