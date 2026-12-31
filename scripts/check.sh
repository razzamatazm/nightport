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
echo "native checks passed"
