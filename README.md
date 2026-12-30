# ![Nightport](docs/images/nightport.png)

Play your console on your Mac or Windows PC with a USB capture card.
Nightport gives you low-latency video and audio, records gameplay, and
takes screenshots. Turn on instant replay to save up to the last two
minutes of play with one key.

[**Download Nightport**](https://github.com/razzamatazm/nightport/releases) · [First launch help](docs/release-notes.md#opening-it-the-first-time)

- **macOS 14 or later** (Apple silicon) — Open the `.dmg` and drag Nightport to Applications.
- **Windows 11** (64-bit) — Run the `.exe`. No installer needed.

## Get playing

Connect your console to the capture card over HDMI, plug the card into
your computer over USB, then open Nightport. Allow camera and microphone
access for the card’s video and audio. If the picture doesn’t appear,
press `Enter` to start capture or `,` to pick your card in Settings.

Tested with the ShadowCast 3 at 4K60, 1440p120, and 1080p120. Other USB
capture cards haven’t had much testing yet.

## Keyboard shortcuts

| Key | Action |
| --- | --- |
| `Enter` | Start or stop live capture |
| `F` or double-click | Toggle full screen |
| `Esc` | Close Settings or leave full screen |
| `,` | Open or close Settings |
| `R` or `Space` | Start or stop recording |
| `K` | Pause or resume recording while the game stays live |
| `S` | Take a screenshot |
| `B` | Save the entire instant replay |
| `1` / `2` / `3` / `4` | Save the last 15 / 30 / 60 / 120 seconds |
| `A` | Mute or unmute game audio |
| `↑` / `↓` | Raise or lower the volume |
| `P` | Show or hide your webcam inset |
| `M` | Mirror the picture |
| `U` | Toggle sharpening |
| `C` | Toggle the CRT effect |
| `I` | Show or hide stats |

## Save a replay

Turn on **Settings → Recording → Instant replay** before you play and
choose how much to keep. For example, pick 30 seconds and press `B` after
a close finish. Nightport saves an MP4 even if you never pressed Record.

Replay is off by default. If you select a microphone, replay captures it
while you play, even when recording is paused.

## Where files go

Recordings and replays go to `Movies/Nightport` on Mac or `Videos\Nightport`
on Windows. Screenshots go to the Nightport folder in Pictures. Change
either location in **Settings → Folders**.

## Updates

Nightport does not look for updates unless you say so. It asks once whether
to check every day, and you can change that or check now in **Settings →
Updates**. On a Mac the update can install itself; on Windows the notice
links to the download. The Microsoft Store updates its own version.

[Ultrawide setup](docs/reference.md#ultrawide) · [Build from source](docs/reference.md#build-and-run) · [Diagnostics](docs/reference.md#diagnostics) · [Privacy](docs/privacy.md) · [Code signing policy](docs/code-signing.md) · [GPL-3.0](LICENSE)
