#!/bin/sh
# Everything a change to the native app must pass: formatting, lints (with
# warnings as errors) and the unit tests. Run by the pre-commit hook and CI.
set -eu
cd "$(dirname "$0")/.."

cargo fmt --check
cargo clippy --all-targets -- -D warnings
# The Microsoft Store's build, which leaves out the check for updates.
cargo clippy --all-targets --no-default-features --features bundle -- -D warnings
# Compile the portable Windows helper without updates or a real FFmpeg build.
NIGHTPORT_FFMPEG="$PWD/Cargo.toml" cargo clippy --all-targets --no-default-features --features embed-ffmpeg -- -D warnings
cargo test --quiet
# Live rewind's tests against a real FFmpeg: decoding, seeking and export.
# They are marked ignored because they need more than the bundled helper
# has: test sources, libx264, AAC and ffprobe. Try all of it before running.
if command -v ffprobe >/dev/null 2>&1 &&
    ffmpeg -v error -f lavfi -i testsrc2=duration=0.1 -f lavfi -i anullsrc -t 0.1 \
        -c:v libx264 -c:a aac -f null - >/dev/null 2>&1; then
    cargo test --quiet -- --ignored rewind::media
else
    echo "skipped Live rewind's FFmpeg tests: they need ffprobe and an ffmpeg with lavfi, libx264 and AAC on PATH"
fi
echo "native checks passed"
