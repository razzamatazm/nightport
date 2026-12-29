#!/bin/sh
# Everything a change to the native app must pass: formatting, lints (with
# warnings as errors) and the unit tests. Run by the pre-commit hook and CI.
set -eu
cd "$(dirname "$0")/.."

cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test --quiet
echo "native checks passed"
