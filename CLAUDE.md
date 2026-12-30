# Nightport

Rust capture app for macOS and Windows.

- Check before finishing a change: `scripts/check.sh` (also the pre-commit hook).
- Verifying on real hardware, the `--ui-shot` test flags, and the ShadowCast's
  quirks: `docs/verifying.md`. Read it before testing capture, audio or
  recording, or when a picture looks washed out or a frame rate looks wrong.
- A change to shared code has to build on both systems. From either, lint the
  other with `cargo clippy --all-targets --target` and `aarch64-apple-darwin`
  or `x86_64-pc-windows-msvc`, in a `CARGO_TARGET_DIR` of its own.
- Keyboard shortcuts are in `README.md`. Build instructions, diagnostics flags and module layout are in `docs/reference.md`.
- Review rules: `CODING_STANDARDS.md`.
- Issues: GitHub Issues on `razzamatazm/nightport`.
- Releases: bump `version` in `Cargo.toml`, then push a tag `vX.Y.Z`.
  `.github/workflows/release.yml` publishes the release with the Windows
  download. Notes come from `docs/release-notes.md`. The Mac download is
  made on a Mac that holds the Developer ID certificate: once the release
  exists, run `scripts/release-mac.sh --upload` from the tagged commit. Do it
  soon: until then the Mac app's check for updates finds no feed. Then
  `scripts/winget.ps1` writes the winget manifests.
