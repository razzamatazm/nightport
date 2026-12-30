#!/bin/sh
# Fetch the pinned release of Sparkle, the Mac's updater, once, and print the
# folder it is in: the framework, its licence, and the signing tools in bin/.
set -eu
cd "$(dirname "$0")/.."

version=2.10.1
sum=1a856d2a9edb8e628de88121d7be04cf0e2167f8641650b78fca00b14244cf27
dir="$PWD/target/sparkle-$version"

if [ ! -d "$dir" ]; then
    mkdir -p target
    work=$(mktemp -d "$PWD/target/sparkle.XXXXXX")
    trap 'rm -rf "$work"' EXIT
    curl -fsSL -o "$work/sparkle.tar.xz" \
        "https://github.com/sparkle-project/Sparkle/releases/download/$version/Sparkle-$version.tar.xz"
    echo "$sum  $work/sparkle.tar.xz" | shasum -a 256 -c - >&2
    mkdir "$work/files"
    tar -xJf "$work/sparkle.tar.xz" -C "$work/files"
    mv "$work/files" "$dir"
fi
echo "$dir"
