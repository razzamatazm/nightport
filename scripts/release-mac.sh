#!/bin/sh
# Build the Mac download: Nightport.app signed with a Developer ID, notarised
# by Apple, in a disk image with a shortcut to Applications.
# Usage: scripts/release-mac.sh [--upload]
#
# Needs a "Developer ID Application" certificate in the keychain and Apple's
# notary login saved once under the name "nightport":
#   xcrun notarytool store-credentials nightport --apple-id <id> --team-id <team>
# NIGHTPORT_NOTARY_PROFILE names another saved login.
# --upload puts the image on the GitHub release for this version, in place of
# any Mac download already there.
set -eu
cd "$(dirname "$0")/.."

profile=${NIGHTPORT_NOTARY_PROFILE:-nightport}
identity=$(security find-identity -v -p codesigning | sed -n 's/.*"\(Developer ID Application.*\)"$/\1/p' | head -1)
if [ -z "$identity" ]; then
    echo "no Developer ID Application certificate in the keychain" >&2
    exit 1
fi

NIGHTPORT_SIGN_ID="$identity" scripts/bundle.sh

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
app="target/Nightport.app"
image="target/Nightport-v$version-macos-arm64.dmg"
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# Apple's answer is asked for the app first and fixed to it, so that a copy
# dragged out of the image opens with no network to ask over.
ditto -c -k --keepParent "$app" "$work/Nightport.zip"
xcrun notarytool submit "$work/Nightport.zip" --keychain-profile "$profile" --wait
xcrun stapler staple "$app"

mkdir "$work/image"
ditto "$app" "$work/image/Nightport.app"
ln -s /Applications "$work/image/Applications"
rm -f "$image"
hdiutil create -quiet -volname Nightport -srcfolder "$work/image" -format UDZO "$image"
codesign --force --timestamp --sign "$identity" "$image"
xcrun notarytool submit "$image" --keychain-profile "$profile" --wait
xcrun stapler staple "$image"

spctl --assess --type open --context context:primary-signature --verbose "$image"
echo "$PWD/$image"

if [ "${1:-}" = "--upload" ]; then
    tag="v$version"
    gh release upload "$tag" "$image" --clobber
    for old in $(gh release view "$tag" --json assets --jq '.assets[].name' | grep 'macos-arm64\.zip$' || true); do
        gh release delete-asset "$tag" "$old" --yes
    done
fi
