#!/usr/bin/env bash
# Build a self-contained, local-files-only rewind helper. On Windows run
# from MSYS2 UCRT64. No Homebrew or MSYS2 DLLs may ship with the result.
set -euo pipefail
cd "$(dirname "$0")/.."
rev=b35605ace3ddf7c1a5d67a2eb553f034aef41d55
version=8.1.4
src="$PWD/target/media-src"
out="$PWD/target/media"
mkdir -p "$src" "$out"
case $(uname -s) in
    Darwin) export MACOSX_DEPLOYMENT_TARGET=14.0; exe=ffmpeg; jobs=$(sysctl -n hw.ncpu); hash=(shasum -a 256); extra=(--extra-ldflags=-mmacosx-version-min=14.0) ;;
    UCRT*|MINGW*|MSYS*) exe=ffmpeg.exe; jobs=$(nproc); hash=(sha256sum); extra=(--extra-ldflags=-static) ;;
    *) echo 'Use macOS or MSYS2 UCRT64' >&2; exit 1 ;;
esac

fetch() {
    local file="$src/$1" digest=$2 url=$3
    if [[ ! -f "$file" ]] || [[ $("${hash[@]}" "$file" | cut -d' ' -f1) != "$digest" ]]; then
        curl -fsSL --retry 3 "$url" -o "$file.part"
        [[ $("${hash[@]}" "$file.part" | cut -d' ' -f1) == "$digest" ]] || { echo "Wrong checksum for $1" >&2; exit 1; }
        mv "$file.part" "$file"
    fi
}
fetch ffmpeg.tar.xz 8155bdaf6640bfcec206d543a152832d1737a225eb64edf7d9e4f912f0f04bac \
    "https://ffmpeg.org/releases/ffmpeg-$version.tar.xz"
fetch x264.tar.gz cd71a7515b0e9a012e1ac9b1f8415bebcaf6fc97d4db32286642ac4c0fbe24f9 \
    "https://code.videolan.org/videolan/x264/-/archive/$rev/x264-$rev.tar.gz"

# Ship the exact sources and build recipe alongside the downloads.
tar czf target/Nightport-media-source.tar.gz scripts/build-ffmpeg.sh LICENSE target/media-src/ffmpeg.tar.xz target/media-src/x264.tar.gz
key=$("${hash[@]}" scripts/build-ffmpeg.sh | cut -d' ' -f1)
if [[ -x "$out/$exe" && -f "$out/$key.built" ]]; then exit 0; fi
work=$(mktemp -d /tmp/nightport-media.XXXXXXXX)
trap 'rm -rf "$work"' EXIT
cd "$work"
tar xzf "$src/x264.tar.gz"
tar xJf "$src/ffmpeg.tar.xz"
cd "x264-$rev"
./configure --prefix="$work/local" --enable-static --disable-cli --disable-opencl --bit-depth=8 --chroma-format=420
make -j"$jobs" install
cd "$work/ffmpeg-$version"
export PKG_CONFIG_PATH="$work/local/lib/pkgconfig"
./configure --disable-autodetect --disable-network --disable-doc --disable-debug \
    --disable-everything --disable-ffprobe --disable-ffplay --disable-avdevice \
    --enable-static --disable-shared --enable-gpl --enable-version3 --enable-libx264 \
    --pkg-config-flags=--static --enable-protocol=file,pipe --enable-demuxer=mov \
    --enable-muxer=mp4,rawvideo,pcm_s16le --enable-parser=h264,hevc,aac \
    --enable-decoder=h264,hevc,aac --enable-encoder=libx264,aac,rawvideo,pcm_s16le \
    --enable-filter=scale,format,fps,tpad,aresample,aformat,trim,atrim \
    "${extra[@]}"
make -j"$jobs" "$exe"
if [[ "$exe" == ffmpeg.exe ]]; then
    if objdump -p "$exe" | grep -Ei 'DLL Name: (libgcc|libwinpthread|libstdc|msys-|libx264)'; then
        echo "FFmpeg requires an external runtime" >&2
        exit 1
    fi
else
    if otool -L "$exe" | grep -Ev '^ffmpeg:|^[[:space:]]+/(usr/lib|System/Library)/'; then
        echo "FFmpeg requires a non-system library" >&2
        exit 1
    fi
fi
cp "$exe" "$out/$exe"
"$out/$exe" -version
rm -f "$out"/*.built
touch "$out/$key.built"
