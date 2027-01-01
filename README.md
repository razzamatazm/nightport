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

## Keyboard shortcuts

Press `?` in the app, or click the keyboard button in the toolbar, to see
every shortcut. Click one there to change it. These are the defaults:

| Key | Action |
| --- | --- |
| `Enter` | Start or stop live capture |
| `F` or double-click | Toggle full screen |
| `Esc` | Close the open panel, as a click outside it does, leave Live rewind, or leave full screen |
| `,` | Open or close Settings |
| `R` or `Space` | Start or stop recording |
| `K` | Pause or resume recording while the game stays live |
| `S` | Take a screenshot |
| `←` or `J` | Review the last play with Live rewind |
| `B` | Save the entire instant replay |
| `1` / `2` / `3` / `4` | Save the last 15 / 30 / 60 / 120 seconds |
| `V` | Open or close the mixer: game volume and microphone level |
| `A` | Mute or unmute game audio |
| `↑` / `↓` | Raise or lower the volume |
| `P` | Show or hide your webcam inset |
| `M` | Mirror the picture |
| `U` | Toggle sharpening |
| `C` | Toggle the CRT effect |
| `I` | Show or hide stats |
| `?` | Show and change the keyboard shortcuts |

## Save a replay

Turn on **Settings → Recording → Instant replay** before you play and
choose how much to keep. For example, pick 30 seconds and press `B` after
a close finish. Nightport saves an MP4 even if you never pressed Record.

Replay is off by default. If you select a microphone, replay captures it
while you play, even when recording is paused.

## Live rewind

With instant replay on, press **←** or **J**, click the rewind button,
or choose **File → Live Rewind**. Nightport opens a paused copy of the
buffer ten seconds before its end. The game keeps running in the small
live view. Drag it, close it with **×**, or press **L** to hide or
restore it. This view and the controls stay out of recordings.

Live game sound is muted during review. You hear the replay while it
plays and silence while it’s paused. Press **Esc** to return to live play.

These are the default review keys. Change them under **While reviewing**
in the **?** panel.

- Drag the timeline, press **←** or **J** to go back ten seconds, or
  press **→** to go forward ten seconds. **Space** plays or pauses.
  **, / .** step one frame. Click the speed to cycle through 1×, 2×,
  ¼× and ½×.
- Press **I** at the start of a clip and **O** at the end, or drag the
  gold handles. **V** previews your selection and **X** clears it.
  Click **Save** to export the selection to your recordings folder.
  The default is up to 15 seconds ending at the playhead.
- The timeline stays fixed while you review it. Recording (**R**) and
  screenshots (**S**) still use live capture. Replay saves (**B** and
  **1–4**) use the rolling buffer. Nightport refuses these saves while
  it writes the review copy. If you see “Still saving the last replay”,
  try again when “Preparing replay…” disappears.

Nightport downloads use only the included FFmpeg for Live rewind. If
the helper is missing, reinstall Nightport.

## Where files go

Recordings and replays go to `Movies/Nightport` on Mac or `Videos\Nightport`
on Windows. Screenshots go to the Nightport folder in Pictures. Change
either location in **Settings → Folders**.

Live rewind puts a copy of the buffer in `nightport-rewind-*/buffer.mp4`
in the system temporary folder. It removes the copy after review and
export finish. On Mac, making the copy also uses temporary picture and
sound files (`nightport-replay-*.mp4`). Portable Windows extracts
`nightport-ffmpeg-*/ffmpeg.exe` there once and removes it on quit.
A crash can leave these files behind. Test runs use `NIGHTPORT_DATA_DIR`
for these files, or `nightport-test` in system temp for `--ui-shot` without it.

Saved clips go to the recordings folder. Nightport reserves each recording,
replay or clip name with a hidden `.Nightport …mp4.lock` folder containing
a locked `nightport.owner` file. On the first save to a recordings folder
each session, Nightport clears abandoned reservations in the background.
Empty markers from older versions stay in place.
Clip exports also write `.nightport-export-*.mp4` beside a matching `.lock` file.
The next export to that folder removes abandoned pairs and leaves active exports alone.

[Ultrawide setup](docs/reference.md#ultrawide) · [Build from source](docs/reference.md#build-and-run) · [Diagnostics](docs/reference.md#diagnostics) · [Privacy](docs/privacy.md) · [Code signing policy](docs/code-signing.md) · [GPL-3.0](LICENSE)
