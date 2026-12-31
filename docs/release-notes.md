Nightport has been used with a ShadowCast 3 on macOS and Windows;
other capture cards are recognised but have had little testing.

## Live rewind

Turn on Instant replay in Settings → Recording. During capture, press
Left or J to review a copy of the replay buffer. Mark the start and end
of a clip, preview it and save it as an MP4. Capture and recording
continue while you review.

## Downloads

Live rewind uses FFmpeg and x264. Both the Mac and Windows downloads
include them under GPLv3.

- **macOS, Apple silicon, macOS 14 or later:** `Nightport-…-macos-arm64.dmg`. Open it and drag Nightport to Applications.
- **Windows 11, 64-bit:** `Nightport-…-windows-x64.exe`. One file, no installer.
- **FFmpeg and x264 source:** `Nightport-media-source.tar.gz` contains the exact sources used for both builds, the GPLv3 text and the build script.

## Opening it the first time

- **macOS:** the app is signed and checked by Apple. macOS asks once whether to open an app downloaded from the internet, and asks for the camera and the microphone the first time a capture card is used.
- **Windows:** the build is not signed yet, so SmartScreen says it protected your PC. Choose More info, then Run anyway.

Nightport asks once whether to look for newer versions every day. It is off unless you say yes, and you can change it in Settings, Updates.
[Code signing policy](https://github.com/razzamatazm/nightport/blob/main/docs/code-signing.md)

What the app does, its keys and its settings are in the [README](https://github.com/razzamatazm/nightport#readme).
