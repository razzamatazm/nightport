#!/bin/sh
# Build the release binary and wrap it as "Nightport.app".
# Usage: scripts/bundle.sh [--open]
set -eu
cd "$(dirname "$0")/.."

scripts/build-ffmpeg.sh
cargo build --release --features bundle

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
app="target/Nightport.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources" "$app/Contents/Frameworks"
cp target/release/nightport "$app/Contents/MacOS/nightport"
helper="$app/Contents/MacOS/ffmpeg"
cp target/media/ffmpeg "$helper"
cp LICENSE "$app/Contents/Resources/FFmpeg-GPL.txt"
sed "s/__VERSION__/$version/g" assets/Info.plist > "$app/Contents/Info.plist"

# Every size is drawn for itself: the small ones leave out detail.
iconutil -c icns assets/AppIcon.iconset -o "$app/Contents/Resources/AppIcon.icns"

# Sparkle finds and installs updates. Its XPC services are only for sandboxed
# apps, which this is not.
sparkle=$(scripts/sparkle.sh)
framework="$app/Contents/Frameworks/Sparkle.framework"
ditto "$sparkle/Sparkle.framework" "$framework"
rm -rf "$framework/XPCServices" "$framework/Versions/B/XPCServices"
cp "$sparkle/LICENSE" "$app/Contents/Resources/Sparkle-LICENSE.txt"

# Sign with a real identity when there is one: macOS then remembers camera
# and microphone consent across rebuilds. NIGHTPORT_SIGN_ID names the identity.
# Otherwise a development identity is preferred over a distribution one: the
# first identity listed changes as certificates are added, a change of
# identity makes macOS ask for consent again, and signing with a key not yet
# approved for codesign waits on a keychain prompt. With no identity, the
# signature is ad-hoc and every rebuild asks for access again.
identities=$(security find-identity -v -p codesigning | sed -n 's/.*"\(.*\)"$/\1/p')
identity=${NIGHTPORT_SIGN_ID:-$(printf '%s\n' "$identities" | grep -m1 '^Apple Development' || printf '%s\n' "$identities" | head -1)}
if [ -n "$identity" ]; then
    # Apple notarises only a signature that carries its own timestamp.
    case "$identity" in
        "Developer ID"*) stamp=--timestamp ;;
        *) stamp=--timestamp=none ;;
    esac
    codesign --force "$stamp" --options runtime --sign "$identity" "$helper"
    # From the inside out: each signature covers the ones within it. The
    # hardened runtime only loads a framework signed by the app's own team.
    for part in Versions/B/Autoupdate Versions/B/Updater.app ""; do
        codesign --force "$stamp" --options runtime --sign "$identity" "$framework/$part"
    done
    codesign --force "$stamp" --options runtime --entitlements assets/entitlements.plist --sign "$identity" "$app"
    echo "signed as: $identity"
else
    codesign --force --sign - "$helper"
    for part in Versions/B/Autoupdate Versions/B/Updater.app ""; do
        codesign --force --sign - "$framework/$part" >/dev/null 2>&1
    done
    codesign --force --sign - "$app" >/dev/null 2>&1
    echo "signed ad-hoc (no signing identity found)"
fi

codesign --verify --deep --strict "$app"
"$helper" -version >/dev/null
echo "$PWD/$app"
if [ "${1:-}" = "--open" ]; then
    open "$app"
fi
