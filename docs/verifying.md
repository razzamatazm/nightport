# Verifying on real hardware

Unit tests cover the maths. Capture, audio and recording are verified against
a connected card with the flags below. All of them write to paths you give or
to a scratch directory, never the user's Movies, Pictures or settings.

## Headless checks

These are listed in `README.md` under Diagnostics: `--list`, `--formats`,
`--snapshot`, `--record`, `--audio-test`. Use `--snapshot` to judge a picture
and `--record` to judge the encoder.

    target/release/arcade --record /tmp/x.mp4 --mode 3840x2160@60 --seconds 10
    scripts/verify-recording.sh /tmp/x.mp4 /tmp/x-frame.png

`--record` prints frames taken and skipped. Zero skipped over ten seconds is
the bar. The first 0.2 seconds are writer start-up, so short clips read a few
frames low.

## Driving the real window: `--ui-shot`

    target/release/arcade --ui-shot OUT.png [flags]

Opens the app, waits four seconds, saves the window contents to OUT.png and
quits. Settings start from defaults and are not saved; output goes to
`$ARCADE_DATA_DIR`, or `$TMPDIR/arcade-test` when unset. Each saved file is
printed as `saved PATH`.

| Flag | Effect |
| --- | --- |
| `--rec` | Record about 1.8 s and take a screenshot, through the same code as the buttons. Prints frames recorded and skipped, and frames the capture dropped. |
| `--rec-seconds N` | Lengthen that recording. |
| `--1080`, `--1440`, `--4k` | Capture resolution (1440p picks 120 fps, 4K picks 60). |
| `--pip` | Webcam inset on. Needed to test the inset in recordings. |
| `--circle`, `--square` | Inset outline. `--circle` also zooms 2.2x off-centre. |
| `--ultrawide` | Shape set to 21:9. |
| `--mic NAME` | Mix a microphone into the recording. |
| `--h264`, `--hevc` | Force the recording codec (the Codec setting). |
| `--settings`, `--stats`, `--idle` | Settings panel open, stats overlay on, do not start capture. |
| `--crt`, `--sharpen` | Effect. |

Mouse and keyboard input cannot be driven this way. Say so when a change
depends on it.

Measured on a ShadowCast 3 with a PS5 source, ten-second recordings:

| Mode | Plain | Wide inset | Circle inset |
| --- | --- | --- | --- |
| 1440p120 (HEVC) | 1197 written, 0 skipped | 1197, 0 | 1198, 0 |
| 4K60 (HEVC) | 600, 0 | 600, 0 | 600, 0 |

The file opens 12 to 80 ms after the press: the recorder learns the sound's
format while idle and warms the encoder once per frame size when capture
starts. Without the warm-up the first open in a process takes 140 to 700 ms.
`RUST_LOG=arcade=info` prints both times; `arcade=debug` prints the time of
every skipped frame.

`--rec` also takes a screenshot about two seconds before the recording
ends. Skips that cluster there come from the screenshot, not the start:
1440p120 as H.264 lost 19 frames to it, which is why that mode records as
HEVC.

Both tracks end within 0.05 s of each other at every size.

The uncompressed 1080p "120" mode follows the source's rate, which wanders
between about 90 and 115 on a PS5 menu. Do not use it to compare frame
counts between runs.

In zsh, pass flags as separate words. A variable holding several
(`$args`) is passed as one word and silently ignored.

## Permissions

A binary run from a terminal borrows the terminal app's camera and
microphone consent. The bundle (`scripts/bundle.sh`) asks for its own, tied to
its signature.

## Things that look like bugs and are not

- **"Cannot Use ShadowCast 3"** on the idle screen means another process has
  the card open, usually a copy of this app left running
  (`pgrep -fl arcade`). Ask before closing it: it may be the user's session.
- **Exact digital silence** (-91 dB, peak 0.0000) from an input means the
  device is sending nothing: a console sitting on a silent menu, the MacBook's
  built-in microphone with the lid closed, a muted headset. A live microphone
  always shows room noise. Test the microphone mix with a webcam's microphone.
- **A "120 fps" mode measuring 60** is the source's own rate. The card's
  uncompressed modes pass the source rate through; its compressed modes emit
  a steady 120 by repeating frames.
- **1440p60 uncompressed measuring about 54** is the USB link, not the app.

## ShadowCast 3 on macOS

- The card's MJPEG modes are listed as `420v`, the same code as its
  uncompressed 4:2:0 modes. The second format entry with the same size and
  code is the MJPEG one (`capture/macos.rs`, `modes_of`). Only these reach
  1440p120 and 4K60.
- Frames from those modes come out of the system decoder range-compressed
  twice, about 15 code values washed out, and carry no colour matrix tag.
  Uncompressed frames are tagged. `levels_for` uses the missing tag to apply
  `Levels::LimitedTwice`; recordings get the same fix on the CPU.
- H.264 hardware encoding skips about 7% of frames at 4K60, and a burst of
  frames at 1440p120 when a screenshot is saved. With Codec on Automatic, recordings
  above 300 million pixels a second (`needs_hevc` in `src/record.rs`) use HEVC,
  which skips none.

## Measuring colour error

Grab the same static picture with `--snapshot` in an uncompressed mode and in
the mode under test, then compare the means of 16x16 pixel blocks. Two grabs
of the same mode differ by about 0.08 of a code value; uncompressed YUY2
against NV12 by 0.09; corrected MJPEG by 0.4 to 0.7. An uncorrected MJPEG
frame is off by about 15.
