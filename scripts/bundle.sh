#!/bin/sh
# Build the release binary and wrap it as "Genki Arcade.app".
# Usage: scripts/bundle.sh [--open]
set -eu
cd "$(dirname "$0")/.."

cargo build --release

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
app="target/Genki Arcade.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
cp target/release/arcade "$app/Contents/MacOS/arcade"
sed "s/__VERSION__/$version/g" assets/Info.plist > "$app/Contents/Info.plist"

iconset=$(mktemp -d)/AppIcon.iconset
mkdir -p "$iconset"
for size in 16 32 128 256 512; do
    sips -z $size $size assets/icon.png --out "$iconset/icon_${size}x${size}.png" >/dev/null
    sips -z $((size * 2)) $((size * 2)) assets/icon.png --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/AppIcon.icns"

# Sign with a real identity when there is one: macOS then remembers camera
# and microphone consent across rebuilds. ARCADE_SIGN_ID names the identity.
# Otherwise a development identity is preferred over a distribution one: the
# first identity listed changes as certificates are added, a change of
# identity makes macOS ask for consent again, and signing with a key not yet
# approved for codesign waits on a keychain prompt. With no identity, the
# signature is ad-hoc and every rebuild asks for access again.
identities=$(security find-identity -v -p codesigning | sed -n 's/.*"\(.*\)"$/\1/p')
identity=${ARCADE_SIGN_ID:-$(printf '%s\n' "$identities" | grep -m1 '^Apple Development' || printf '%s\n' "$identities" | head -1)}
if [ -n "$identity" ]; then
    codesign --force --options runtime --entitlements assets/entitlements.plist --sign "$identity" "$app"
    echo "signed as: $identity"
else
    codesign --force --sign - "$app" >/dev/null 2>&1
    echo "signed ad-hoc (no signing identity found)"
fi

echo "$PWD/$app"
if [ "${1:-}" = "--open" ]; then
    open "$app"
fi
