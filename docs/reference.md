# Nightport reference

[Getting started and keyboard shortcuts](../README.md)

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
    pwsh scripts/package-msix.ps1  # Windows: build "target/Nightport.msix" for the Microsoft Store

The toolchain is pinned to Rust 1.95 in `rust-toolchain.toml`; rustup fetches
it on first build. On Windows it also needs the C++ workload of the Visual
Studio Build Tools, for the linker.

The packaging scripts build FFmpeg 8.1.4 with libx264 from checksum-pinned
sources. The first build needs internet access. On macOS install pkg-config
and the Xcode command line tools. On Windows install MSYS2 UCRT64 with
`make diffutils tar gzip xz curl nasm mingw-w64-ucrt-x86_64-gcc mingw-w64-ucrt-x86_64-pkgconf`.
Set `NIGHTPORT_MSYS2` if MSYS2 is outside `C:\msys64`.

The Mac app signs the helper inside Contents/MacOS. The portable Windows
executable extracts its embedded helper into a separate temporary directory
on the first review, reuses it across reviews and removes it on quit.
The Store package includes the helper beside the app.
For unbundled Cargo runs, put FFmpeg on PATH or beside the executable.

The [release downloads](https://github.com/razzamatazm/nightport/releases)
include `Nightport-media-source.tar.gz` with FFmpeg and x264 sources,
the GPLv3 text and the build script. Extract it and run
`bash scripts/build-ffmpeg.sh` from the extracted directory to rebuild.

macOS ties camera and microphone consent to the code signature.
`scripts/bundle.sh` signs with the first code-signing identity in your
keychain (or the one named in `NIGHTPORT_SIGN_ID`), with the hardened runtime
and the entitlements in `assets/entitlements.plist`, so consent is asked once
and kept across rebuilds. With no identity it falls back to an ad-hoc
signature, which asks again after every rebuild.

To get an identity: Xcode, Settings, Accounts, your Apple ID, Manage
Certificates, add "Apple Development". Check with
`security find-identity -v -p codesigning`.

The download on the releases page is made by `scripts/release-mac.sh`: it
signs with a "Developer ID Application" certificate, has Apple notarise the
app, and packs it in a disk image with a shortcut to Applications.

The Microsoft Store package is `Nightport.exe` with the manifest and tile
images in `assets/msix`. It needs the Windows SDK. The package is not signed:
the Store signs it, and until then Windows will not install it. To try the app
the way the Store installs it, turn on Developer Mode and add `-Register`.
The package's version is the one in `Cargo.toml` with `.0` added. A version
installed from the Store keeps its settings in the package's own folder, and
Windows removes them with the app; recordings and screenshots stay.

## Updates

`src/updates/` is the only code that uses the network, and it does nothing
until the user presses "Check now" or turns on the daily check. The app asks
about the daily check once, above the dock; Settings has the same switch.
It is behind the `updates` feature, on by default. `package-msix.ps1` builds
without it, since the Microsoft Store does the updating.

- Windows asks GitHub's API for the latest release and links to its page.
- macOS uses [Sparkle](https://sparkle-project.org), which `bundle.sh` puts in
  the app at the version pinned in `scripts/sparkle.sh`. It reads
  `appcast.xml` from the latest release. A daily check only puts a notice in
  Settings; Sparkle's window opens when the user asks. A relaunch waits for a
  recording or replay to finish saving, and the app says that it does.
  `cargo run` has no bundle, so no updates.

Neither sees pre-releases. Sparkle installs only what is signed with the key
whose public half is `SUPublicEDKey` in `assets/Info.plist`. The private half
is in the keychain of the Mac that makes releases, under the account
`nightport`. Back it up with `target/sparkle-*/bin/generate_keys --account
nightport -x FILE`, kept somewhere private, and restore it with `-f FILE`.

After a release, `pwsh scripts/winget.ps1` writes and validates the manifests
for [winget](https://github.com/microsoft/winget-pkgs) in `target/winget`.

## Capture and recording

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
  game sound (the mixer, or Settings, Audio, Microphone). "Webcam's mic"
  is the microphone of whichever camera the inset uses, and stays in use
  with the inset hidden. While the mixer or the settings panel is open
  a meter shows the microphone's level after its gain, so
  a silent one is caught before recording; the microphone is closed again
  when the panel closes. The mixer's game fader and mute act on the
  speakers alone, and its mic fader and mute on recordings and replays
  alone, also while one is running. Effects, picture adjustments and mirror are not
  baked into recordings. Screenshots include everything.
- A recording can be paused and resumed (K, or the button beside Record).
  Only the file waits: the picture and the sound stay live. The paused
  stretch is left out of both tracks at the same instant, so the file plays
  straight through with sound and picture still together.
- Instant replay (Settings, Recording, off by default) keeps the last 15,
  30, 60 or 120 seconds of the session encoded in memory. B, the toolbar
  button or File, Save the Whole Replay writes the whole buffer to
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

## On Windows

Verified on Windows 11 with an RTX 3070 Ti, a Ryzen 7 5800X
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

## Live rewind

Press Left or J, or choose File → Live Rewind, to pin a copy of the
current replay buffer. The ordinary replay writer creates an MP4 in a
temporary directory. The deck scrubs that copy while the live feed
continues to the recorder and the movable monitor. The monitor and deck
are display-only. The usual webcam inset and microphone settings still
apply to the buffered movie.

Review uses the included FFmpeg helper. The preview scales to at most 1280 pixels
wide and steps at the capture mode’s nominal frame rate. During review
the monitor mutes live game sound and plays only the replay. Pausing
the replay silences the monitor. Recordings keep their live sound.

Playback changes pitch with speed. Save re-encodes the
selected interval at source resolution with libx264 and AAC so the
start can fall between keyframes. Allow space for the snapshot and the
output file. The ordinary B and number-key saves still copy the original
compressed frames directly. They share the replay writer with Live rewind,
so a save requested while it writes the review copy is refused.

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

## Controls and settings

On the webcam inset: drag to move it, drag its bottom-right corner to resize,
scroll or pinch to zoom into the camera's picture, Shift-drag to slide the
picture under the frame, double-click to reset the framing. Settings, Webcam
inset, Outline switches between wide, square and circle. Recordings and
screenshots carry the inset exactly as framed.

Open the shortcuts panel with `?`, the toolbar's keyboard button, Help
in the menu, or Settings, General. Click a shortcut and press the new
keys, or click + to add another, up to three for an action. Keys that
already did something else move to the new action. Their old place is outlined
in red until it is given new keys or the panel closes. Cmd-Q, Cmd-W, Cmd-H,
Cmd-M, Tab, Esc and the copy, cut and paste keys cannot be given out. On the
Mac a menu item shows the first of its shortcuts that has Cmd in it. The
settings file holds only what was changed, under `shortcuts`.

The **While reviewing** group applies when Live rewind is open and no
panel or menu covers it. Some defaults do two jobs. For example, Space
controls recording during live play and playback during review. Changing
one row leaves the other alone. Giving Space to a third action moves it
from both rows. Esc closes a panel first, then leaves review, then exits
full screen.

The Mac menu bar uses these shortcuts by default. A bare key pressed
with Cmd held does nothing unless it is listed here.

| Shortcut | Action |
| --- | --- |
| Cmd-, | Settings |
| Ctrl-Cmd-F | Enter or exit full screen |
| Cmd-S | Take a screenshot |
| Cmd-R | Start or stop recording |
| Cmd-K | Pause or resume the recording |
| Cmd-I | Stats |
| Cmd-/ | Keyboard shortcuts |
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
`v1.0.0` builds the Windows download and publishes a release
(`.github/workflows/release.yml`).
`docs/verifying.md` covers testing against a real card, including the
`--ui-shot` flags that drive the actual window, and `--set NAME=VALUE`, which
gives such a run any saved setting. `NIGHTPORT_DATA_DIR` moves
settings, screenshots and recordings under one directory, and overrides the
folders chosen in Settings.

`cargo test` covers mode selection, the colour maths, the resampler, the
recording level fix, the bitrate at each quality, where a pause cuts the
picture and the sound, the order save folders resolve in, the inset's
colour conversion and placement, how an encoded frame finds the files it
is for, the flags and timing of a test run, and the replay buffer: what it
keeps, which part a save takes, and where a clip's sound goes against its
picture.

## Layout

    src/capture/     device enumeration, format choice, the capture session; jpeg.rs decodes
                     the card's compressed modes on Windows
    src/video.rs     GPU upload, colour conversion, presentation, stills
    src/shaders/     convert.wgsl (YUV to RGB), present.wgsl (scale and effects)
    src/audio.rs     low-latency passthrough and clip playback during Live rewind
    src/encoder.rs   the Mac's hardware encoder, and the copying of its output to the files
    src/record/      recording: mod.rs (codec, bitrate, where pauses cut, microphone mix),
                     macos.rs (AVAssetWriter, the replay buffer's writers), windows/ (mod.rs
                     the recorder, picture.rs frames for the encoder, encoder.rs, sound.rs
                     AAC, mp4.rs the file),
                     shown.rs (the buffer's tape as the Windows UI reads it)
    src/replay/      instant replay: the buffer in memory and saving from it
    src/inset/       the webcam inset as drawn into recordings
    src/app/         the UI: mod.rs (window, frame loop, hotkeys), choice.rs (which device,
                     mode and sound should run), session.rs (keeps the engines in step with
                     that), microphone.rs (who has the microphone), saving.rs
                     (screenshots, recordings), overlay.rs (bars, inset, stats), tip.rs
                     (tooltips), panel.rs (which panel is open), mixer.rs, settings_panel.rs,
                     shortcuts_panel.rs, menu/ (the menu bar), displays/ (the fullscreen
                     display), test_script.rs (what a test run's flags ask for, and
                     when), test_hook.rs (carries it out)
    src/app/rewind/mod.rs    Live rewind controls, timeline and clip selection
    src/app/rewind/media.rs  FFmpeg helper, picture and sound decoding, clip export
    src/power/       keeps the display awake while live
    src/folder/      the system folder chooser
    src/updates/     the check for a newer version
    src/settings.rs  persisted settings
    src/shortcuts.rs every action: whether it is available now, its name, its keys, and the user's changes
    src/selftest.rs  the diagnostics above
    src/latency.rs   the loopback latency test

A folder with `macos.rs` and `windows.rs` holds the two systems' versions of
one interface; its `mod.rs` holds that interface and all they share.
