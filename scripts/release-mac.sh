#!/bin/sh
# Build the Mac download: Nightport.app signed with a Developer ID, notarised
# by Apple, in a disk image with a shortcut to Applications.
# Usage: scripts/release-mac.sh [--upload]
#
# Needs a "Developer ID Application" certificate in the keychain and Apple's
# notary login saved once under the name "nightport":
#   xcrun notarytool store-credentials nightport --apple-id <id> --team-id <team>
# It also needs the key that signs updates, in the keychain under the account
# "nightport". See "Updates" in docs/reference.md.
# NIGHTPORT_NOTARY_PROFILE names another saved login.
# --upload puts the image on the GitHub release for this version, in place of
# any Mac download already there, with the feed that tells copies of the app
# already out about it.
set -eu
cd "$(dirname "$0")/.."

profile=${NIGHTPORT_NOTARY_PROFILE:-nightport}
identity=$(security find-identity -v -p codesigning | sed -n 's/.*"\(Developer ID Application.*\)"$/\1/p' | head -1)
if [ -z "$identity" ]; then
    echo "no Developer ID Application certificate in the keychain" >&2
    exit 1
fi

# An update signed with any key but the app's own is refused by every copy out there.
tools="$(scripts/sparkle.sh)/bin"
key=$("$tools/generate_keys" --account nightport -p || true)
if [ -z "$key" ] || ! grep -qF "<string>$key</string>" assets/Info.plist; then
    echo "the key for updates in the keychain is missing or is not the one in assets/Info.plist" >&2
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

# The feed Sparkle reads: always the one on the latest release, about that
# release alone. Written last, since stapling changes the image. The signature
# comes as the two attributes the enclosure needs, edSignature and length.
signature=$("$tools/sign_update" --account nightport "$image")
releases="https://github.com/razzamatazm/nightport/releases"
cat > target/appcast.xml <<XML
<?xml version="1.0" encoding="utf-8"?>
<rss version="2.0" xmlns:sparkle="http://www.andymatuschak.org/xml-namespaces/sparkle">
    <channel>
        <title>Nightport</title>
        <item>
            <title>Nightport $version</title>
            <link>$releases/tag/v$version</link>
            <sparkle:version>$version</sparkle:version>
            <sparkle:shortVersionString>$version</sparkle:shortVersionString>
            <sparkle:fullReleaseNotesLink>$releases/tag/v$version</sparkle:fullReleaseNotesLink>
            <sparkle:minimumSystemVersion>14.0</sparkle:minimumSystemVersion>
            <pubDate>$(LC_ALL=C date -u '+%a, %d %b %Y %H:%M:%S +0000')</pubDate>
            <enclosure url="$releases/download/v$version/$(basename "$image")" type="application/octet-stream" $signature />
        </item>
    </channel>
</rss>
XML
xmllint --noout target/appcast.xml

if [ "${1:-}" = "--upload" ]; then
    tag="v$version"
    # The image first: the feed must never point at a file that is not there.
    gh release upload "$tag" "$image" --clobber
    gh release upload "$tag" target/appcast.xml --clobber
    for old in $(gh release view "$tag" --json assets --jq '.assets[].name' | grep 'macos-arm64\.zip$' || true); do
        gh release delete-asset "$tag" "$old" --yes
    done
fi
