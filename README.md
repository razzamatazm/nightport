<p align="center"><img src="docs/images/icon.png" width="128" alt="Nightport icon"></p>

# Nightport

Shows, records and replays what a USB capture card sends, on macOS and
Windows. Plug in a card, open the app, and the console's picture and sound
are on screen with as little delay as the card allows.

![Nightport waiting for a capture card](docs/images/idle.png)

- Picks the card's exact resolution and frame rate: 4K60, 1440p120 and
  1080p120 on a ShadowCast 3.
- Shows the newest frame only, so the delay never grows.
- Records the source feed at full size and rate with the hardware encoder,
  with pause and resume, a microphone mix and a webcam inset.
- Instant replay: keeps the last 15 seconds to 2 minutes in memory and saves
  them on a key.
- Never turns on a webcam by itself. With no capture card it waits.

| Capture and sound | Webcam inset and recording |
| --- | --- |
| ![Settings: capture, audio and picture](docs/images/settings.png) | ![Settings: webcam inset and recording](docs/images/settings-recording.png) |

## Download

Builds for both systems are on the
[releases page](https://github.com/razzamatazm/nightport/releases).

- **macOS 14 or later, Apple silicon:** unzip and move Nightport to
  Applications.
- **Windows 11, 64-bit:** one `.exe`, no installer.

Neither build is signed by a registered developer yet, so both systems warn
the first time. On macOS open the app once, then choose Open Anyway under
System Settings, Privacy & Security. On Windows choose More info, then Run
anyway. Until the Mac build is properly signed, macOS asks for the camera
and the microphone again after each update.

## How it works

No browser engine: capture comes straight from the system (AVFoundation, or
Media Foundation on Windows), the picture is converted and scaled on the GPU
with wgpu, audio is passed through with cpal, and recordings are made by the
hardware encoder from the same frames the screen shows. It began as a native
rewrite of the Genki Arcade web app and shares no code with it.

Runs on macOS 14 or later and on Windows 11. See "On Windows" below for what
differs there. Linux is not supported.

## Build and run

    cargo run --release          # run from a terminal
    scripts/bundle.sh --open     # macOS: build "target/Nightport.app" and launch it
    pwsh scripts/bundle.ps1 -Open  # Windows: build "target/Nightport.exe" and launch it

The toolchain is pinned to Rust 1.95 in `rust-toolchain.toml`; rustup fetches
it on first build. On Windows it also needs the C++ workload of the Visual
Studio Build Tools, for the linker.

macOS ties camera and microphone consent to the code signature.
`scripts/bundle.sh` signs with the first code-signing identity in your
keychain (or the one named in `NIGHTPORT_SIGN_ID`), with the hardened runtime
and the entitlements in `assets/entitlements.plist`, so consent is asked once
and kept across rebuilds. With no identity it falls back to an ad-hoc
signature, which asks again after every rebuild.

To get an identity: Xcode, Settings, Accounts, your Apple ID, Manage
Certificates, add "Apple Development". Check with
`security find-identity -v -p codesigning`.

## What it does differently

- Picks the device's exact format and frame rate instead of asking for a
  preset, and holds the device lock so nothing renegotiates it. 4K60,
  1440p120 and 1080p120 all work on a ShadowCast 3.
- Shows the newest frame only. Frames never queue, so latency does not grow.
- Converts YUV to RGB itself, with the matrix and range the frame is tagged
  with, at source resolution, before any scaling.
- Fixes the washed-out picture on the card's compressed (MJPEG) modes. macOS
  hands those frames over range-compressed twice; the "Auto" levels setting
  detects and undoes it. "As delivered" and "Expanded" override it.
- Audio monitoring runs at about 11 ms end to end, resampled to follow the
  output device's clock so it neither drifts nor crackles. A dropout deepens
  the buffer a step for the rest of the session. On its own it only ever
  follows a capture card's sound, never a microphone; picking an input by
  hand in Settings overrides that.
- Recordings are the source feed at source resolution and frame rate: H.264
  up to 1440p60 and 1080p120, HEVC for 1440p120 and 4K (Settings, Recording,
  Codec forces either), AAC audio. Settings, Recording, Quality sets the
  video bitrate: Standard (15 Mbps at 1080p60, 40 Mbps at 4K60), High at 1.5
  times that, Compact at 0.6 times. The webcam inset is drawn into the
  recording where it sits on screen, and a microphone can be mixed over the
  game sound (Settings, Audio, Microphone). While the settings panel is open
  a meter under the picker shows the microphone's level after its gain, so
  a silent one is caught before recording; the microphone is closed again
  when the panel closes. Effects, picture adjustments and mirror are not
  baked into recordings. Screenshots include everything.
- A recording can be paused and resumed (K, or the button beside Record).
  Only the file waits: the picture and the sound stay live. The paused
  stretch is left out of both tracks at the same instant, so the file plays
  straight through with sound and picture still together.
- Instant replay (Settings, Recording, off by default) keeps the last 15,
  30, 60 or 120 seconds of the session encoded in memory. B, the toolbar
  button or File, Save Replay writes the whole buffer to
  `Nightport Replay <date>.mp4` beside the recordings; 1, 2, 3 and 4
  write the last 15, 30, 60 and 120 seconds. A clip holds what a recording
  would: the same size, frame rate, codec, quality, levels, inset and
  microphone. Saving does not encode anything again and does not empty the
  buffer, so a second press gives an overlapping clip. A clip ends on the
  frame that was on screen at the press and starts on a keyframe, which
  come once a second, so it can be up to a second shorter than asked for.
  The notification states its real length. See "Instant replay" below for
  what it costs.
- Saves recordings to `~/Movies/Nightport` and screenshots to
  `~/Pictures/Nightport`, or to folders chosen in Settings, Folders. If a
  chosen folder is missing or cannot be written to when a save starts (a
  drive that was unplugged), the save goes to the default folder and a
  notice says so.
- Shows a picture at a shape other than the card's 16:9 (Settings, Shape).
  See "Ultrawide" below.

Dropped from the web app: analytics, the upsell and news cards, the PWA
install flow, and translations (English only).

## On Windows

Everything above and below works on Windows too, except where this section
says otherwise. Verified on Windows 11 with an RTX 3070 Ti, a Ryzen 7 5800X
and a ShadowCast 3; the numbers are in `docs/verifying.md`.

- The menu is behind the button at the left of the status bar. Its
  shortcuts use Ctrl where the Mac has Cmd, F11 is full screen, and Ctrl-Q
  or closing the window quits.
- Recordings go to `Videos\Nightport`, screenshots to
  `Pictures\Nightport`, and settings live in
  `%APPDATA%\Nightport\settings.json`.
- The compressed modes are decoded by the app itself, so their levels are
  right as delivered and there is nothing for Auto to undo.
- The replay buffer keeps every frame while a recording is written, unless
  the encoder falls behind: then it gives its turn to the recording.
- The app runs above normal priority, so that other busy programs do not
  cost it frames.
- HEVC needs an encoder in the graphics hardware. Without one, Automatic
  records H.264, and picking HEVC by hand reports that there is none.
- `Nightport.exe` is one file that needs nothing installed. It is not
  signed, so SmartScreen warns the first time it runs. There is no installer
  and no automatic update.

Not tested on Windows: a webcam (so the inset has only been run without a
picture in it), an AMD or Intel encoder, more than one display, and
Windows 10. `--latency` builds and starts but has not been measured.

## Ultrawide

The ShadowCast only sends 16:9 frames (up to 3840x2160), so a 21:9 desktop
cannot travel through it pixel for pixel. It can travel squeezed:

1. On the PC, give the capture card's display a custom resolution matching
   your monitor (3440x1440), with GPU scaling set to stretch to full screen
   rather than keep the aspect ratio. The GPU then sends the 21:9 desktop
   squeezed sideways into the card's 4K frame.
2. In the app, capture at 3840x2160 and set Shape to "Ultrawide 21:9" (or
   "Stretch to window"). Fullscreen on a 3440x1440 monitor then fills the
   panel with the right proportions.

Recordings of a reshaped picture keep the card's pixels and carry a pixel
aspect ratio, so players show them at the right shape. Screenshots are saved
at the shape shown. If the PC is left at a 16:9 resolution instead, the
picture shows with bars at the sides; nothing is cropped.

## Instant replay

While it is on and a session is live, the feed is encoded into memory.
That costs:

- Encoder time and some CPU for the whole session, not only while
  recording. On the Mac a recording made while the buffer is on costs no
  second encode: see below.
- Memory: the video bitrate times the length, at most. A minute of 4K60 at
  Standard quality is about 320 MB, a minute of 1080p60 about 120 MB, and
  two minutes of 4K60 at High about 920 MB. A still picture takes far
  less. Settings shows the figure for the mode in use.
- A selected microphone stays open for the whole session, so the buffer
  can carry it.

The buffer is emptied when the session ends, when the capture mode
changes, and when the setting is turned off. Changing the codec, the
quality or the shape starts it again; changing the length does not.

A recording and the buffer are independent: either can start and stop
without the other noticing, and pausing a recording does not pause the
buffer.

On Windows each has an encoder of its own. The buffer keeps every frame
while the hardware can carry both, and gives way to the recording when it
cannot. Its codec, quality and shape have no bearing on the recording's.

On the Mac both keep every frame at every mode. Its one hardware encoder
cannot carry two full streams of the larger pictures, so the feed is
encoded once and the compressed frames go to both the file and the
buffer. A recording therefore begins and resumes on a keyframe asked for
at that frame, which the buffer gets as well, and while the buffer is on a
recording has a keyframe every second, as the buffer does, instead of
every two.

While a recording is being written on the Mac the buffer holds the recording's
stream and no other. If the codec, the quality or the shape differ from
the buffer's at the press (they were changed in the moment before it, and
the buffer had not yet started again), the buffer is emptied and starts
again with the recording. If they are changed during a recording, the
buffer starts again as it would at any time, still holds the recording's
stream until the recording stops, and then starts once more with the new
settings.

## Keys

| Key | Action |
| --- | --- |
| Enter | Start or end the session |
| F | Fullscreen (Esc leaves) |
| , | Settings |
| I | Stats overlay |
| S | Screenshot to `~/Pictures/Nightport`, or the folder set in Settings |
| R or Space | Start or stop recording to `~/Movies/Nightport`, or the folder set in Settings |
| K | Pause or resume the recording |
| B | Save the whole replay buffer, when instant replay is on |
| 1, 2, 3, 4 | Save the last 15, 30, 60 or 120 seconds of the replay buffer |
| A | Audio on or off |
| Up / Down | Volume |
| M | Mirror |
| U | Sharpen |
| C | CRT effect |
| P | Webcam inset |

On the webcam inset: drag to move it, drag its bottom-right corner to resize,
scroll or pinch to zoom into the camera's picture, Shift-drag to slide the
picture under the frame, double-click to reset the framing. Settings, Webcam
inset, Outline switches between wide, square and circle. Recordings and
screenshots carry the inset exactly as framed.

The menu bar carries the same actions, with these shortcuts. A bare key
pressed with Cmd held does nothing unless it is listed here.

| Shortcut | Action |
| --- | --- |
| Cmd-, | Settings |
| Ctrl-Cmd-F | Enter or exit full screen |
| Cmd-S | Take a screenshot |
| Cmd-R | Start or stop recording |
| Cmd-K | Pause or resume the recording |
| Cmd-I | Stats overlay |
| Cmd-W, Cmd-Q | Close the window and quit, finishing any recording first |

Double-clicking the picture also toggles fullscreen. View, Full Screen On
picks the display fullscreen uses, whichever way it is entered; the window
goes back where it was afterwards. The choice is remembered, and while that
display is unplugged fullscreen uses the display the window is on. View,
Always on Top keeps the window above other apps' windows. When a capture card is
connected and access was granted before, capture starts as the app opens
(Settings, General turns that off).

On the Mac settings live in `~/Library/Application Support/Nightport/settings.json`.

The app was called Genki Arcade before. The first time it runs as Nightport it
takes over the settings saved under that name. Recordings and screenshots made
then stay where they are, in the `Genki Arcade` folders; new ones go to
`Nightport`. macOS sees a new app, so it asks for the camera and the microphone
once more.

## Diagnostics

These run headless and exit.

    nightport --list                         # video and audio devices, with modes
    nightport --formats shadowcast           # every format the device advertises
    nightport --snapshot out.png             # grab one frame through the full GPU path
        [--device NAME] [--mode 1920x1080@60] [--signal KEY] [--index N]
        [--levels full|limited|twice] [--matrix 601|709] [--effect crt|sharpen]
        [--describe]
    nightport --record out.mp4 [--mode ...] [--seconds N] [--mic NAME] [--aspect 43:18]
        [--codec h264|hevc] [--quality compact|high] [--pause 5:5,12:1]
    nightport --replay out.mp4 [--mode ...] [--seconds N] [--buffer N] [--last N[,N...]]
        [--with-recording rec.mp4]           # run the replay buffer, save from it, print
                                             # frames buffered and skipped; flags as --record
        [--recording-seconds N] [--recording-codec h264|hevc]
    nightport --audio-test shadowcast        # run the monitor and print buffer stats
    nightport --latency [--mode ...] [--samples N]   # time a flash through the card; needs
                                             # this computer's video output cabled into it

`scripts/check.sh` runs formatting, clippy and the tests; the pre-commit
hook (`git config core.hooksPath .githooks`) and CI run the same script, CI on
both systems for pull requests and pushes to main. Pushing a tag such as
`v0.1.0` builds both downloads and publishes a release
(`.github/workflows/release.yml`).
`docs/verifying.md` covers testing against a real card, including the
`--ui-shot` flags that drive the actual window. `NIGHTPORT_DATA_DIR` moves
settings, screenshots and recordings under one directory, and overrides the
folders chosen in Settings.

`cargo test` covers mode selection, the colour maths, the resampler, the
recording level fix, the bitrate at each quality, where a pause cuts the
picture and the sound, the order save folders resolve in, the inset's
colour conversion and placement, how an encoded frame finds the files it
is for, and the replay buffer: what it keeps, which part a save takes, and
where a clip's sound goes against its picture.

## Layout

    src/capture/     device enumeration, format choice, the capture session; jpeg.rs decodes
                     the card's compressed modes on Windows
    src/video.rs     GPU upload, colour conversion, presentation, stills
    src/shaders/     convert.wgsl (YUV to RGB), present.wgsl (scale and effects)
    src/audio.rs     low-latency passthrough
    src/encoder.rs   the Mac's hardware encoder, and the copying of its output to the files
    src/record/      recording: mod.rs (codec, bitrate, where pauses cut, microphone mix),
                     macos.rs (AVAssetWriter, the replay buffer's writers), windows/ (mod.rs
                     the recorder, picture.rs frames for the encoder, encoder.rs, sound.rs
                     AAC, mp4.rs the file)
    src/replay/      instant replay: the buffer in memory and saving from it
    src/inset/       the webcam inset as drawn into recordings
    src/app/         the UI: mod.rs (window, frame loop, hotkeys), session.rs (devices and
                     engines), saving.rs (screenshots, recordings), overlay.rs (bars, inset,
                     stats), settings_panel.rs, menu/ (the menu bar), displays/ (the
                     fullscreen display), test_hook.rs
    src/power/       keeps the display awake while live
    src/folder/      the system folder chooser
    src/settings.rs  persisted settings
    src/selftest.rs  the diagnostics above
    src/latency.rs   the loopback latency test

A folder with `macos.rs` and `windows.rs` holds the two systems' versions of
one interface; its `mod.rs` holds that interface and all they share.

## License

GPL-3.0. See `LICENSE`.
