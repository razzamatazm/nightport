# Genki Arcade, native

Rust capture app for macOS. The web app in the parent directory is separate
and shares no code.

- Check before finishing a change: `scripts/check.sh` (also the pre-commit hook).
- Verifying on real hardware, the `--ui-shot` test flags, and the ShadowCast's
  quirks: `docs/verifying.md`. Read it before testing capture, audio or
  recording, or when a picture looks washed out or a frame rate looks wrong.
- Build, keys, diagnostics flags, module layout: `README.md`.
- Review rules: `CODING_STANDARDS.md`.
