# Verifying on real hardware

Unit tests cover the maths. Capture, audio and recording are verified against
a connected card with the flags below. All of them write to paths you give or
to a scratch directory, never the user's Movies, Pictures or settings.

## Headless checks

These are listed in the [diagnostics reference](reference.md#diagnostics): `--list`, `--formats`,
`--snapshot`, `--record`, `--replay`, `--audio-test`. Use `--snapshot` to
judge a picture, `--record` to judge the encoder and `--replay` to judge the
replay buffer (see "Instant replay" below).

    target/release/nightport --record /tmp/x.mp4 --mode 3840x2160@60 --seconds 10
    scripts/verify-recording.sh /tmp/x.mp4 /tmp/x-frame.png

`--record` prints frames taken and skipped. Zero skipped over ten seconds is
the bar. The first 0.2 seconds are writer start-up, so short clips read a few
frames low.

## Driving the real window: `--ui-shot`

    target/release/nightport --ui-shot OUT.png [flags]

Opens the app, saves the window contents to OUT.png after four seconds and
quits. Longer scripts extend the run. The window gets at least a quarter
second to redraw after the last input. Settings start from defaults and
are not saved. Output goes to
`$NIGHTPORT_DATA_DIR`, or `$TMPDIR/nightport-test` when unset. Each saved file is
printed as `saved PATH`, and each notice the window shows as `notice: TEXT`.

| Flag | Effect |
| --- | --- |
| `--rec` | Record about 1.8 s and take a screenshot, through the same code as the buttons. Prints frames recorded and skipped, and frames the capture dropped. |
| `--rec-seconds N` | Lengthen that recording. |
| `--pause AT:FOR[,AT:FOR]` | Pause that recording AT seconds in, for FOR seconds, through the same call as the K key and the toolbar button. A pause that outlasts the recording stops it while paused. Also works with `--record`. |
| `--rec-leave` | Leave the recording running when the window is saved, so the shot shows it recording or paused. Quitting finishes the file. |
| `--set NAME=VALUE` | Set any saved setting, see below. Repeatable. |
| `--1080`, `--1440`, `--4k` | Capture resolution and rate (1440p picks 120 fps, 4K picks 60). |
| `--circle` | Inset as a circle, zoomed 2.2x off-centre. |
| `--mic NAME` | Select the microphone with NAME in its name: mixed into the recording, and metered while the settings panel is open. |
| `--mic-meter` | Print whether the microphone is open at the end, and the loudest level its meter showed. |
| `--settings-close` | Close the open panel a second before the end. The meter's microphone should close with it. |
| `--replay-save AT[:LAST][,...]` | Save a replay AT seconds into the run, through the same call as the keys, the toolbar button and the menu: the last LAST seconds (as the 1 to 4 keys), or the whole buffer when LAST is left out (as B). The run lengthens to fit, and with `--rec` the recording sits at the end of it. |
| `--use-folders` | Let the folder settings take effect, to test them. The test directory then stands in for the default folders, so a fallback still lands in scratch space. Only pass scratch paths. |
| `--mixer` | Mixer open. One panel is open at most: of `--mixer`, `--settings`, `--shortcuts` and `--rebind` the last one wins. With `--idle` and `--mic NAME` it meters the microphone. |
| `--settings`, `--idle` | Settings panel open, do not start capture. |
| `--shortcuts` | Keyboard shortcuts panel open. |
| `--rebind LABEL` | The same, waiting for new keys in place of the first shortcut of the action the panel calls LABEL, such as `"Take a screenshot"`. |
| `--press KEYS[,KEYS...]` | Hand the app key presses, half a second apart from the first second on, named as in the settings file: `R`, `Shift+J`, `Cmd+J`, `Comma`. They start inside the app, so they skip the Mac's menu bar: one that a menu item carries does nothing. |
| `--settings-scroll N` | Scroll the settings panel down N points, to see its lower sections. |
| `--update-found VERSION` | Show the notice of a newer version. Test runs never look for one. |
| `--update-ask` | Show the question a first launch asks about the daily check for updates. |
| `--click X,Y[/X,Y...]` | Click at those points of the window, one every half second from the first second on. Keep the real mouse off the window. |
| `--hover X,Y` | Rest the pointer at that point of the window, in points from the top left, two seconds before the picture. For tooltips. Keep the real mouse off the window: it takes over. |
| `--menu-dump` | Print the menu bar as built: every title, shortcut, check mark and disabled item. |
| `--menu-click PATH` | Choose a menu item as a click would, for example `"View>Stats"`. The application menu is `App`. Repeatable; they run 1.5 s apart from the first second, and the run lengthens to fit them. |
| `--window-info` | Print the window's size, position, display and level before each menu click and before the picture is saved. |
| `--keep-settings` | Load and save settings as a normal launch does, to test what a relaunch remembers. Use with `NIGHTPORT_DATA_DIR`. `--set` and the other flags that set something still apply, and are saved. The two folder settings are not kept, so that `--use-folders` only writes where the command says. |

`--set` takes the name a setting has in `settings.json` (the fields of
`Settings` in `src/settings.rs`) and its value as written there:

    --set codec=h264 --set quality=high         one of a list; the first letter may be small
    --set replay_on=true --set replay_seconds=30
    --set recordings_dir="/tmp/My clips"        text needs no quotes of its own
    --set mic_device=null                       nothing chosen
    --set 'shortcuts={"record": ["F9"]}'        anything nested, as JSON

A new setting can be set this way as soon as it is saved. The ones used most:

| Setting | Effect |
| --- | --- |
| `pip_on=true` | Webcam inset on. Needed to test the inset in recordings. |
| `pip_shape=square` | Inset outline. |
| `aspect=ultrawide` | Shape set to 21:9. |
| `effect=crt`, `effect=sharpen` | Effect. |
| `show_stats=true` | Stats overlay on. |
| `mic_gain=X` | The Mic level setting. |
| `codec=h264`, `codec=hevc` | Force the recording codec. |
| `quality=compact`, `quality=high` | The Quality setting. |
| `replay_on=true` | Instant replay. The run prints what the buffer took, skipped and holds at the end. |
| `replay_seconds=N` | Its Length setting: 15, 30, 60 or 120. Others go to one of these. |
| `recordings_dir=PATH`, `screenshots_dir=PATH` | The two folder settings. Ignored, as in any test run, unless `--use-folders` is given. |

`--set` is applied after the other flags, in the order given, except that
`--mic` picks its microphone last. An unknown setting or flag, or a value
of the wrong kind, is reported before the window opens, and the run ends
with exit code 2. A run goes on without a microphone when none has the
name `--mic` gives, and without a recording when no picture comes for
`--rec`, and says so.

Mouse input cannot be driven this way, `--press` does not test the system's
own handling of a key, and the saved picture is
the window, not the menu bar. `--menu-click` runs an item's action without
opening the menu, so it does not prove a shortcut reaches the item. Say so
when a change depends on any of these.

Fullscreen on a chosen display, from another display and back:

    target/release/nightport --ui-shot /tmp/x.png --idle --window-info \
        --menu-click "View>Full Screen On>NAME" \
        --menu-click "View>Enter Full Screen" --menu-click "View>Exit Full Screen"

The third line printed should show the window at the display's full size,
and the last the frame it started with. macOS refuses fullscreen to an app
it will not bring to the front, which includes every app while the screen
is locked: the window then moves to the display, stays its own size, and is
put back three seconds later.

Measured on a ShadowCast 3 with a PS5 source, ten-second recordings:

| Mode | Plain | Wide inset | Circle inset |
| --- | --- | --- | --- |
| 1440p120 (HEVC) | 1197 written, 0 skipped | 1197, 0 | 1198, 0 |
| 4K60 (HEVC) | 600, 0 | 600, 0 | 600, 0 |

The file opens 12 to 80 ms after the press: the recorder learns the sound's
format while idle and warms the encoder once per frame size when capture
starts. Without the warm-up the first open in a process takes 140 to 700 ms.
`RUST_LOG=nightport=info` prints both times; `nightport=debug` prints the time of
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
(`$args`) is passed as one word, which the window refuses as an unknown flag
and the headless checks silently ignore.

## Instant replay

Give `--replay` a fresh output path. It refuses to replace an existing clip.

    target/release/nightport --replay /tmp/r.mp4 --mode 3840x2160@60 --seconds 70 --buffer 60
    scripts/verify-recording.sh /tmp/r.mp4 /tmp/r-frame.png

`--replay` runs the buffer for `--seconds`, then saves from it and prints
the clip's length, the frames the buffer took and the frames its encoder
skipped. `--buffer` is the Length setting. `--last 15,30,all` saves several
tails one after another, each to its own file. `--with-recording PATH` makes
a normal recording around the save, starting five seconds before it and
ten seconds long (`--recording-seconds N` changes that, and `--pause
AT:FOR` pauses it, timed from its start; `--recording-codec h264|hevc`
gives it a codec the buffer does not have), and prints that recording's
frames taken and skipped. Zero skipped is the bar for the recording and
for the buffer alike: on the Mac the two share one encoder
(`src/encoder.rs`). On Windows each has its own, and a second line gives the
frames the buffer left to the recording because the hardware was behind.
`RUST_LOG=nightport=info` prints where each clip and each recording starts on
the capture clock, and whether a recording went on the buffer's encoder or
one of its own. On the Mac it should say the buffer's.

In the window, `--set replay_on=true` with `--replay-save` exercises the same call
the keys make, and `--menu-click "File>Save the Whole Replay"` the menu item:

    target/release/nightport --ui-shot /tmp/x.png --4k --set replay_on=true --set replay_seconds=60 \
        --rec --rec-seconds 10 --replay-save 125:all,128:15,131:30,134:120

What a clip should be: within a second under the length asked for and never
over it, ending on the frame current at the press; the size, frame rate,
codec and pixel shape a recording would have; both tracks ending within
0.05 s of each other.

Measured on a ShadowCast 3 showing its own "No HDMI Signal" picture, which
it delivers at 41 to 60 frames a second in the 4K60 mode and at the full
rate in the others (M2 Pro):

| Run | Result |
| --- | --- |
| Window, 1080p120, Length 60, 140 s session, inset and microphone on | B at 125 s: 59.60 s. 1: 14.60 s. 2: 29.60 s. 4: 59.60 s, "all the replay buffer held". 16110 frames buffered, 0 skipped |
| Headless, Length 15, save all, 1080p60 | 14.78 s, 887 frames, 60.00 fps, 0 skipped |
| The same at 1440p120 | 14.72 s, 1752 frames, 118.98 fps, 0 skipped |
| The same at 4K60 | 14.67 s, 676 frames at the 46 delivered, 0 skipped |
| 4K60 with `--aspect 43:18` | pixel shape 43:32, shown at 43:18, as a recording |

The last frame of each clip against the last frame of a recording of the
same picture: mean difference 0.000 code values at all three sizes, black
at 0 and white at 255.

A 30 second recording with the buffer on (Length 30) and a replay of the
whole buffer saved five seconds into it, against the same recording with
the buffer off. PS5 menu as the source. The clip's rate is that of its
frames across all 30 seconds, the recorded stretch included:

| Mode | Buffer on: written, skipped | Buffer off: written, skipped | Clip |
| --- | --- | --- | --- |
| 1080p60 | 1793, 0 | 1780, 0 | 29.72 s, 59.87 fps |
| 1080p120 (the source's rate, about 105) | 3099, 0 | 3194, 0 | 29.70 s, 105.39 fps |
| 1440p60 (about 58 over USB) | 1745, 0 | 1755, 0 | 29.32 s, 58.19 fps |
| 1440p120, twice | 3601, 0 and 3550, 0 | 3581, 0 and 3494, 0 | 29.68 s, 120.00 fps and 29.74 s, 119.93 fps |
| 4K60, twice | 1781, 0 and 1792, 0 | 1784, 0 and 1793, 0 | 29.45 s, 58.98 fps and 29.60 s, 59.93 fps |

The build before the shared encoder wrote 1791 at 4K60 and 3584 at
1440p120 with the buffer off, in the same session. The capture dropped no
frames in any of these. A recording with the buffer on ran 29.98 to 30.00
s and one with it off 29.80 to 29.92 s: alone, it begins once its own
encoder has opened, a tenth of a second after the press. In every file
the sound spans the picture to within 0.08 s. In each clip the frame the
recording began on is a keyframe, between the buffer's own once a second,
and the recording's file opens on that same frame.

These were taken on a Mac that was busy with other things (load average
12 to 17 on ten cores), and it shows: a run in five has a few gaps of two
or three frame times where the capture delivered late, in this build and
the one before alike. Count skipped frames, which are the encoder's, and
compare against the other build in the same session before blaming a gap
on a change.

The recording and the buffer keep every frame because the feed is encoded
once for both. Before that each had an encoder session of its own, and the
one hardware encoder on this Mac could not carry two: with the buffer
taking every frame, a 4K60 recording skipped 100 of 530 frames, 1440p120
320 of 1197, 1080p120 221 of 1198 and 1440p60 29 of 600. Asking either
session to favour speed, or giving the two different codecs, changed
nothing. A recording that asks for a different stream from the buffer's
gets an encoder of its own and the buffer starts again on it (see the
README); the log says so. With the buffer on HEVC and `--recording-codec
h264` at 4K60 the log read "replay buffer starts again: the recording asks
for a different stream", the clip saved during the recording was H.264,
and the buffer started again on HEVC when the recording stopped. That
recording skipped 24 of 586 frames: H.264 does not keep up at 4K60, which
is why Auto picks HEVC there.

The encoder holds one to four frames when it keeps pace and up to ten in
its first second. A busy picture costs it more than a frame's time for a
second or two (10 ms for one frame in two at 1440p120 on the PS5 menu),
and it then falls a dozen frames behind and works them off. It takes
fourteen and makes its caller wait for room, so the feed keeps a queue of
its own in front of it and skips only when 0.4 s of frames are waiting
(`BEHIND_SECONDS` in `src/encoder.rs`). Skipping at twelve frames lost 5
to 21 frames in 30 seconds of 1440p120 where the build before lost none,
and letting the capture queue wait on the encoder lost one frame in eight
and up to 0.8 s of sound for a second at a time. With the feeding thread
held up for a third of a second on purpose, 43 frames waited at 1440p120
and none were skipped.

An encoder left idle falls behind for a second when frames come again.
That is why a paused recording with the buffer off still feeds its
encoder, on frames that go nowhere.

`cargo test --release -- --ignored --nocapture
one_encoder_feeds_a_recording_and_the_replay_buffer` runs the same
arrangement with no card: twelve seconds of 4K60 noise, a recording from
3 s to 10 s paused for a second, and a clip cut across its end. It counts
the frames in both files and checks the recording plays straight through
its pause.

Thirty seconds of the buffer alone, no recording, against the build
before the shared encoder (user plus system CPU, and the most memory
held):

| Mode | This build | Before |
| --- | --- | --- |
| 4K60 | 8.67 and 8.60 s, 249 and 252 MB | 8.98 and 9.22 s, 256 and 239 MB |
| 1440p120 | 11.11 and 11.06 s, 293 and 220 MB | 10.86 and 10.96 s, 194 and 255 MB |

With the setting off no second encoder is opened (the log shows only the
recorder's warm-up). The window figures here are from before the shared
encoder: a 14 second 4K window run with a recording used 4.64 and 4.66 s
of CPU against 4.63 and 4.61 s for the build before the buffer existed,
and 5.30 s with the buffer on.

### Memory

The buffer holds its Length and up to three seconds more, and stops
growing there. `cargo test --release -- --ignored --nocapture
the_replay_buffer_stops_growing` feeds 150 seconds of 4K60 noise, which
makes the encoder spend all its bitrate, through the buffer's writer with
the Length at 60:

| Seconds in | Held |
| --- | --- |
| 30 | 147.8 MB |
| 60 | 298.9 MB |
| 70 | 317.9 MB |
| 100 | 316.5 MB |
| 140 | 316.3 MB |

So about 320 MB for a minute of 4K60 at Standard quality, which is the
bitrate (5 MB a second) times 63 seconds. The card's still picture took
1.2 MB for 15 seconds of 4K60, and a 1080p120 session with the webcam
inset 77 MB for 60 seconds.

### Sound against picture

Mix a ticking microphone in, as under "Pause and resume" below, and make a
recording around the save:

    RUST_LOG=nightport=info target/release/nightport --replay /tmp/r.mp4 --seconds 14 --buffer 15 \
        --last 5,all --mic blackhole --with-recording /tmp/rec.mp4

The log gives the capture clock time each file starts at. A click's time
in a file plus that start, modulo 100 ms, must be the same in the clip and
in the recording. Decode with `-af aresample=async=1:first_pts=0` so that a
track that starts late is padded rather than moved.

| Run | Recording | Clips |
| --- | --- | --- |
| 1080p60, last 5 s and all | 71.07 ms | 71.05, 71.10 ms |
| 1440p120, last 15 s and all | 80.97 ms | 81.02, 80.99 ms |
| 4K60, the same | 78.21 ms | 78.20, 78.18 ms |
| 4K60, last 5 s and all, with the picture and the sound in writers of their own | 71.75 ms | 71.66, 71.72 ms |
| The same on the shared encoder with its queue, twice | 4.80 and 2.81 ms | 4.75, 4.35 and 2.85, 2.91 ms |
| 1440p120, the same, twice | 3.66 and 96.70 ms | 3.50, 3.77 and 96.62, 97.10 ms |
| Window, 1080p120, five clips of 15 to 60 s | 23.55 ms | 23.72 to 23.73 ms |

The buffer keeps its picture and its sound in two writers, because one
writer will not make fragments from a picture it is handed compressed and
a sound it compresses itself ("AVAssetWriter does not support encoding of
audio track and passthrough of video track at same time for file type
profile MPEG4AppleHLS"). The clip's sound is placed from the start times
written in the first fragment of each (`sound_ahead` in `src/replay/macos.rs`).
Read back through AVFoundation alone, each track of a scratch file counts
from zero and the sound lands up to 20 ms from the picture; with the final
file's time scale left at 600 it lands up to 1.7 ms early.

Compare a recording with its own clips, never with another run. A
recording made with the buffer off, under the same clicks seconds later,
read 5.5 to 7.9 ms from the one made with it on, earlier in three pairs
and later in the fourth: each run opens the microphone afresh, and its
blocks are 5.3 ms long.

A paused recording with the buffer on, 4K60, fifteen runs: the sound cut
matched the picture cut to 0.2 ms in twelve, read 0.5 and 1.5 ms off in
two, and one run lost frames at the join. The clip saved after the resume
plays straight through the paused stretch, clicks 100 ms apart.

A buffer once opened with no sound track for good: its wait for the
sound's format ran from when the setting was switched on, before the
device opens, and a 4K picture could then arrive after the wait and before
the first sound. Two clips in about twenty paused 4K60 runs came out
silent that way. The wait now runs from the first frame, and a buffer
that still opens without sound starts again when the format arrives. It
did not happen again in 22 runs, which at that rate is suggestive and not
proof.

A clip that begins where the buffer began is missing its first click:
that is the microphone's resampler filling, as at the start of a
recording, and it is in the fragments before any save. In the 140 second
window run one click 1.9 s after the first save was lost from the
microphone's track in every clip that covered it. The capture's own sound
does not pass through that resampler. If it shows up again, look at the
microphone's buffer while a save is writing.

### What a test cannot reach

The B and 1 to 4 keys and the toolbar button were not pressed by any of
this: `--replay-save` enters at the function they call. Whether a clip
plays in QuickTime Player with sound and picture together was checked by
decoding with ffmpeg and by the click measurement, not by watching it.

## Pause and resume

`--pause AT:FOR` pauses a test recording, with `--record` or with
`--ui-shot --rec`. Run it with `RUST_LOG` unset first, as the app runs:
resuming once worked only with the log at info, because the call that
ends a pause sat in the arguments of a log line, and every measurement
here was made with the log on. Then `RUST_LOG=nightport=info` prints how
much each pause left out of the picture, and `nightport=debug` where the
sound was cut on either side.

    env -u RUST_LOG target/release/nightport --record /tmp/p.mp4 --mode 1920x1080@60 \
        --seconds 8 --pause 2:2,5:1.5
    scripts/verify-recording.sh /tmp/p.mp4

That recording should be about 4.5 s long in both tracks. With the log
quiet, on a ShadowCast 3 with a PS5 (issue #18):

| Recording, pauses of 2 s and 1.5 s in 8 s | Before the fix: picture, sound | After: picture, sound |
| --- | --- | --- |
| `--record` 1080p60, twice | 7.98 s, 2.03 s and 8.00 s, 2.03 s | 4.25 s, 4.29 s and 4.50 s, 4.52 s |
| `--record` 4K60, twice | 8.00 s, 2.03 s (once) | 4.48 s, 4.52 s and 4.50 s, 4.54 s |
| Window, `--1080 --rec --rec-seconds 8` | 7.93 s, 1.75 s | 4.48 s, 4.52 s |

Before the fix nothing after the first pause was cut and the sound stopped
there for good: a ticking microphone gave 19 clicks, all in the first two
seconds. After it the same 4K60 recording had 45 clicks 100 ms apart
through both joins (pauses of 2.0000 s and 1.5000 s leave nothing over a
whole click). No frames were skipped in the runs above. The Mac was busy
during these (load average 12 to 17), and one 1080p60 run with the
microphone skipped two frames and dropped clicks. The fix does not touch
that path, and the same recording made again with the log at info had
its sound cut 1.3 and 2.5 ms from its picture where an unloaded Mac gives
0.03 ms (the table below).

To measure whether the sound was cut where the picture was, give the
recording a microphone that ticks: play a click every 100 ms into a
loopback device and mix that device in.

    ffmpeg -f lavfi -i "aevalsrc='if(lt(mod(n\,4800)\,24)\,0.8*sin(2*PI*2000*t)\,0)':s=48000:d=40" \
        -ac 2 -f audiotoolbox -audio_device_index N - &
    RUST_LOG=nightport=info target/release/nightport --record /tmp/p.mp4 --mode 1920x1080@60 \
        --seconds 15 --pause 5:5 --mic blackhole

In the file the clicks stay 100 ms apart except across a join, where the
spacing shows how much sound was cut, modulo 100 ms. That must equal what
the log says was left out of the picture, modulo 100 ms. Do not pass `-re`
to ffmpeg: it then feeds the device unevenly and the clicks drift by a few
milliseconds over a pause.

Measured on a ShadowCast 3, sound cut against picture cut at each join:

| Recording | Frames written, skipped | File length | Picture cut | Sound cut (mod 100 ms) |
| --- | --- | --- | --- | --- |
| 1080p60, 5 s, pause 5 s, 5 s | 600, 0 | 10.04 s | 5.0167 s | 16.67 ms |
| 1080p60, pauses of 2.03 s and 1.47 s | 510, 0 | 8.57 s | 2.0333 s, 1.4667 s | 33.35 ms, 66.67 ms |
| 1080p120, three pauses of one to three frames | 711, 0 | 5.97 s | 16.7, 25.0, 16.7 ms | 16.67, 25.00, 16.67 ms |
| 4K60, 5 s, pause 5 s, 5 s | 491, 0 | 10.12 s | 5.0000 s | 97.56 ms |
| 4K60, pauses of 2 s and 1.5 s | 469, 0 | 8.69 s | 1.9833 s, 1.4833 s | 83.31 ms, 83.31 ms |

That is within 0.03 ms in every run but one: the 4K60 run with the long
pause read 2.4 ms short, and its clicks sat 100.02 ms apart, so the
microphone's own resampler was drifting in that run. The frame interval
across each join is one frame, the same as anywhere else in the file.
Stopping while paused gave a whole file at both sizes (5.07 s at 1080p60,
5.06 s at 4K60), as did quitting while paused.

The 4K60 counts are low because the card had no HDMI signal and the Mac
was busy during these runs: the card delivered 45 to 56 frames a second,
to this build and to the one before it alike (460 and 491 frames in ten
seconds unpaused, against 452 and 490), and the encoder skipped none.
1440p120 unpaused wrote 1178 and 1188 frames with none skipped, against
1183 and 1188 before. Repeat the 4K60 row with a console at 60 Hz when
one is connected; it should read 600.

On this card the sound for a moment arrives before its picture, by a few
blocks at 1080p60 and more at 4K60. The recorder holds each block until
the picture has passed it (`Writer::hold` in `src/record/macos.rs`), because
only then is it known whether a pause falls inside it. Cutting sound as
it arrives put the cut up to 9 ms from the picture's.

To test the microphone meter against a known level, play a tone into a
loopback device (BlackHole here) and pick that device as the microphone:

    ffmpeg -re -f lavfi -i "sine=frequency=440:sample_rate=48000,volume=0.8" -ac 2 \
        -f audiotoolbox -audio_device_index N - &
    target/release/nightport --ui-shot /tmp/m.png --settings --idle --mic blackhole \
        --set mic_gain=2 --mic-meter

`ffmpeg -f lavfi -i sine -f audiotoolbox -list_devices true -` lists the
device numbers. That tone read 0.0354, 0.0707 and 0.1414 at gains of 0.5, 1
and 2. The microphone indicator in the menu bar cannot be read from a test:
`--mic-meter` reports that the app closed its stream, not what macOS shows.

## A card unplugged mid-recording

No flag does this: start a long window recording and pull the cable.

    RUST_LOG=nightport=info target/release/nightport --ui-shot /tmp/x.png --1080 --rec --rec-seconds 50

The run should print `notice: Capture stopped: The device was
disconnected`, then the recording as saved, and the picture should be the
card's again once it is plugged back in. On a Mac with a ShadowCast 3,
unplugged ten seconds in: the notice, a file of 8.27 s with 8.17 s of
sound that plays, another camera two seconds later (the Device setting
was Auto), and the card again a second after the cable went back.

Before the Mac reported the unplugging itself, the device watcher moved
the session to the next camera a second later with the recording still
running, and the file was never finished ("moov atom not found").

## Permissions

A binary run from a terminal borrows the terminal app's camera and
microphone consent. The bundle (`scripts/bundle.sh`) asks for its own, tied to
its signature.

## Things that look like bugs and are not

- **"Cannot Use ShadowCast 3"** on the idle screen means another process has
  the card open, usually a copy of this app left running
  (`pgrep -fl nightport`). Ask before closing it: it may be the user's session.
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
- Fed a 1080p signal at 120 Hz, the compressed modes deliver 44 fps at
  1440p120 and 20 fps at 4K60. At 60 Hz in they deliver the full rate. A Mac
  cabled into the card defaults to 120 Hz.
- H.264 hardware encoding skips about 7% of frames at 4K60, and a burst of
  frames at 1440p120 when a screenshot is saved. With Codec on Automatic, recordings
  above 300 million pixels a second (`needs_hevc` in `src/record/mod.rs`) use HEVC,
  which skips none.

## ShadowCast 3 on Windows

Measured on Windows 11 with an RTX 3070 Ti, a Ryzen 7 5800X and a PS5 at
60 Hz as the source.

- `--formats` lists each signal under its own name, so none has to be told
  apart by its place in the list:

  | Signal | Largest and fastest |
  | --- | --- |
  | YUY2, uncompressed 4:2:2 | 720p120, 1080p60, 1440p50, 4K25 |
  | NV12, uncompressed 4:2:0 | 1080p120, 1440p60, 4K30 |
  | MJPG, compressed 4:2:2 | 720p120, 1080p120, 1440p120, 4K60 |

  So 4K60 and 1440p120 are reached compressed, and 1080p120 either way.
- Windows adds NV12 modes of its own that are its decoder at work on the
  MJPG ones. `device_modes` in `src/capture/windows.rs` leaves them out.
- MJPEG does **not** arrive range-compressed twice. The app decodes it
  itself (`src/capture/jpeg.rs`), black reads 16, and the levels
  are right as they come (figures below). The modes are tagged as full range, which
  is wrong and is ignored for a capture card. Frames are marked as not
  decoded by the system, so Auto has nothing to undo.
- A "120" uncompressed mode follows the source's rate, as on the Mac.

Ten-second recordings, sound included:

| Mode | Signal | Frames written, skipped |
| --- | --- | --- |
| 1080p60 | YUY2 | 600, 0 |
| 1080p120 (source at 60 Hz) | NV12 | 675, 0 |
| 1440p120 | MJPEG | 1195, 0 |
| 4K60 | MJPEG | 598, 0 |
| 4K60 with the replay buffer on, two replays saved | MJPEG | 600, 0; the buffer skipped 0 |

| 1440p120 with the replay buffer on, one replay saved | MJPEG | 1200, 0; the buffer skipped 0 |

The capture dropped no frame in the plain runs or the last. With recording,
buffer and two saves at 4K60 it dropped 1 of 1127.

Colour, mean difference over blocks of 16x16 pixels in RGB code values, on a
picture that did not move. ffmpeg read the same modes raw, and its frames
were converted apart from the app:

| Mode | Two grabs | App against ffmpeg, same mode | App against YUY2 | ffmpeg against YUY2 |
| --- | --- | --- | --- | --- |
| YUY2 1080p60 | 0.04 | 0.15 | | |
| NV12 1080p120 | 0.06 | 0.09 | 0.35 | 0.41 |
| MJPEG 1080p60 | 0.06 | 0.19 | 0.40 | 0.36 |
| MJPEG 1440p120 | 0.04 | | 0.39 | |
| MJPEG 4K60 | 0.06 | 0.09 | 0.70 | 0.63 |

So what separates the modes is in what the card sends. NV12 is further from
YUY2 than the 0.09 measured on the Mac, in ffmpeg's reading as in the app's.

What to know before changing the encoder (`src/record/windows/`):

- Opening one takes 100 to 460 ms, the second time as well as the first, so
  there is no warm-up. Frames wait in memory meanwhile, for up to a second.
- An encoder left to itself manages 93 fps at 4K, and two at once 53 each.
  Above 300 million pixels a second it is told to hurry
  (`CODECAPI_AVEncCommonQualityVsSpeed`), which gives 171, and 114 each.
- Microsoft's AAC encoder adds no delay of its own but its first packet does
  not decode whole. It is given one packet of silence, which the file's edit
  list cuts.
- With twenty busy processes on sixteen threads the app used to get 9 frames
  a second at 4K60. It now runs above normal priority and gets 60.

The tests that need the encoder:

    NIGHTPORT_TEST_OUT=C:/scratch cargo test --release -- --ignored record::windows

`flashes_and_clicks` leaves two files, one for each codec, with a pause cut
out. Flashes belong on frames 60, 90 and 150 and clicks on samples 48000,
72000 and 120000; both files read exactly that. Once, in the first runs and
with a compiler on every core, this group ended in an access violation that
165 random recordings and repeated runs under load did not bring back. The
likeliest cause is the program ending while an encoder was still being shut
down, which `wait_until_finished` now waits for. If it returns, get a stack.

Picture against sound, end to end: 98 presses on the PS5's home screen in a
65 second recording at 1080p60. The click began a median 42.6 ms after the
first frame in which the highlight moved, half of them between 39.3 and
49.7 ms, with 2 ms between the first third and the last. That includes
whatever the console itself puts between the two, which this cannot tell
apart; the flash and click test above shows that the recorder adds none.

Sound in a replay clip against a recording of the same moment, by
correlation: within 20 samples (0.4 ms).

## Other capture cards

Only the ShadowCast 3 has been run. What differs in others, and how far it
has been checked:

- **Being taken for a card.** `capture::is_capture_card` goes by the name,
  and by the USB maker for MacroSilicon chips, which are in most cards sold
  without a well-known name. A card taken for a webcam has to be
  picked in Settings, gets no sound by itself, and has its MJPEG read as
  full-range BT.601. The other way round matters too: with no card connected
  the app waits for one, and never turns on a webcam nobody picked. The names
  tested are ones their owners reported, not cards we had.
- **Its sound.** On Windows the sound input is the one in the same container
  as the picture, and only failing that the one with the same name. Many
  cards name the two parts differently. `a_cards_picture_and_sound_are_one_unit`
  checks the lookup on any device this computer has ever had connected; it
  passes on a ShadowCast 3. On the Mac the name is all that is used.
- **MJPEG without restart markers.** One such frame cannot be shared between
  cores, so on Windows several are decoded side by side.
  `rate_of_jpegs` prints the rate. On a Ryzen 7 5800X, with frames made by
  ffmpeg, against one at a time (`RAYON_NUM_THREADS=1`):

  | Frame | One at a time | Side by side |
  | --- | --- | --- |
  | 1080p, 273 KB | 245 fps | 695 fps |
  | 1440p, 447 KB | 143 fps | 403 fps |
  | 4K, 907 KB | 67 fps | 189 fps |

  `recording_beside_jpegs` runs the same at 60 a second with a recorder's
  conversion beside it. With 4K frames of 2.1 MB none of 600 was lost, on 16
  threads or on 4, and the conversion took 1.8 ms, 8.4 at worst. The decoding
  has threads of its own for this: on the shared ones, a conversion could
  wait 50 ms for a whole frame to be decoded.

- **Colour.** Cards differ in what they put in their MJPEG. Settings, Levels
  overrides the range.

## Measuring latency

`--latency` times a flash from this Mac's screen through the card and back
into the app. It opens a window, so it is not headless.

1. Cable this Mac's HDMI or USB-C video output into the card's input, with
   the card on USB as usual. The card then shows up as one more display in
   System Settings, Displays (as "HDMI TO USB"). Leave it extended, not
   mirrored, and set it to 1920x1080 at 60 Hz. macOS picks 120 Hz by default,
   and at 120 Hz in the card's compressed modes deliver 44 fps (1440p120) and
   20 fps (4K60) instead of their full rate. The test prints a warning when
   the delivered rate is that far off.
2. Close any copy of the app that has the card open.
3. Run one mode at a time:

       target/release/nightport --latency --mode 1920x1080@60 --signal yuvs
       target/release/nightport --latency --mode 1920x1080@60 --signal 420v
       target/release/nightport --latency --mode 2560x1440@120
       target/release/nightport --latency --mode 3840x2160@60

Every display goes black, each flashes white in turn until the capture sees
one, and that display then flips between black and white 100 times
(`--samples N` changes that) at random intervals of 250 to 650 ms. It prints
minimum, median, 95th percentile and maximum, and exits with code 2 if no
display reaches the card.

Each sample runs from the moment the app draws the flip to the arrival of
the first captured frame whose centre shows it. That covers macOS
compositing the flip and scanning it out (zero to one refresh of the looped
display, so the spread is at least that wide), the card, USB, and for the
MJPEG modes the system decoder. It leaves out the app's own upload and draw,
which the stats overlay reports, and the viewer's panel. Compare modes on
the median, with the looped display at the same refresh rate for each run.

Measured on a ShadowCast 3 from an M2 Pro's HDMI output at 1080p60, 200
flips a run, two runs each, in milliseconds:

| Capture mode | Min | Median | p95 |
| --- | --- | --- | --- |
| 1080p60 uncompressed 4:2:2 (YUY2) | 22, 25 | 41.9, 40.1 | 52, 62 |
| 1080p60 uncompressed 4:2:0 (NV12) | 34, 36 | 49.7, 48.4 | 64, 72 |
| 1440p120 MJPEG | 35, 37 | 59.5, 61.2 | 101, 89 |
| 4K60 MJPEG | 30, 31 | 53.4, 53.6 | 85, 88 |

Medians repeat within 2 ms. The maximum is not worth comparing: single
samples reached 110 to 240 ms in every mode. About 8 ms of each median is
the wait for the looped display's next 60 Hz refresh, which a console
source does not add. So the compressed modes cost roughly 12 to 20 ms over
uncompressed 1080p60, and 4:2:0 costs 8 ms over 4:2:2 at the same size. The
card has no MJPEG mode at 1080p60 and no uncompressed mode at 1440p120 or
4K60, so the two cannot be compared at one size and rate. 4K60 delivered 55
to 56 fps during the test against 60 in `--snapshot`; the flashing windows
were competing with the decoder.

For the part the loop cannot see, film the source screen and the app's
window side by side with a phone at 240 frames a second while the source
shows a running millisecond timer, and read the difference between the two
off single frames. That is good to about 4 ms and includes both panels.

## Measuring colour error

Grab the same static picture with `--snapshot` in an uncompressed mode and in
the mode under test, then compare the means of 16x16 pixel blocks. Two grabs
of the same mode differ by about 0.08 of a code value; uncompressed YUY2
against NV12 by 0.09; corrected MJPEG by 0.4 to 0.7. An uncorrected MJPEG
frame is off by about 15.

### Live rewind without a card

Start with one static frame of SMPTE HD bars at 1920×1080, limited-range
BT.709, 8-bit 4:2:0. Repeat it for a second at 30 fps and encode it once
as a stand-in for the buffer. A pixel shape of 9:10 gives a 16:10 preview
at 1280×800 and makes any reset to square pixels easy to spot in ffprobe.
Seek to frame 12 and export the next half second.

| Picture | Mean absolute difference from the uncompressed bars, RGB code values |
| --- | ---: |
| Buffer at 0.4 s | 0.031 |
| First frame of the exported clip | 0.039 |
| Preview, bilinear alone | 1.231 |
| Preview, full horizontal chroma interpolation with left-sited samples | 0.052 |

Convert the raw frame and both decoded files with the limited-range
BT.709 coefficients from `video.rs` and chroma positions from
`convert.wgsl`. For the preview, compare the helper's RGB bytes with
the same raw frame reduced by the four bilinear taps in `present.wgsl`.
This models the live picture in NumPy. Using the same FFmpeg scaler for
the reference would hide its rounding error. Average each channel in
complete 16×16 blocks (leave out the bottom eight rows at 1080), then
average the absolute differences over blocks and channels.

Both probes printed `sample_aspect_ratio=9:10|color_range=tv|color_space=bt709|color_transfer=bt709|color_primaries=bt709`.
The preview was byte-identical with range and matrix set explicitly.
The helper reads those from the tagged movie. The RGB pipe has no tags.
Nightport sets the display shape through the preview dimensions.

Run in Bash from the repository root on a Mac. The bundled helper
(8.1.4) does the seek, scale and export with the arguments from
`src/app/rewind/media.rs`. Stop the preview pipe after one frame.
Use a full FFmpeg and ffprobe (9.0.2 here) for the pattern, tags and raw
decodes, and Python 3 with NumPy for the comparison.

```bash
set -eu
scripts/build-ffmpeg.sh
helper="$PWD/target/media/ffmpeg"
cd "$(mktemp -d "$PWD/target/rewind-colour.XXXXXX")"
export NIGHTPORT_DATA_DIR="$PWD"

ffmpeg -v error -f lavfi -i smptehdbars=s=1920x1080:r=30 -frames:v 1 -pix_fmt yuv420p -f rawvideo feed.yuv
ffmpeg -v error -stream_loop -1 -f rawvideo -pixel_format yuv420p -video_size 1920x1080 -framerate 30 -i feed.yuv \
    -frames:v 30 -vf setsar=9/10,setparams=range=tv:colorspace=bt709:color_primaries=bt709:color_trc=bt709 \
    -c:v libx264 -threads 2 -bf 0 -crf 18 buffer.mp4

rewind_frame() {
    "$helper" -noaccurate_seek -nostdin -v error -ss 0.4 -i buffer.mp4 -an \
        -vf "tpad=stop_mode=clone:stop=-1,fps=30:start_time=0,scale=1280:800:flags=$1" \
        -pix_fmt rgb24 -frames:v 1 -f rawvideo pipe:1
}
flags=bilinear+full_chroma_int:in_h_chr_pos=0
rewind_frame bilinear > old.rgb
rewind_frame "$flags" > preview.rgb
rewind_frame "${flags}:in_range=tv:in_color_matrix=bt709" > explicit.rgb
cmp preview.rgb explicit.rgb

"$helper" -nostdin -v error -ss 0.4 -i buffer.mp4 -y -t 0.5 -map 0:v:0 -map '0:a:0?' \
    -c:v libx264 -preset veryfast -crf 18 -c:a aac -b:a 192k -movflags +faststart clip.mp4
for f in buffer.mp4 clip.mp4; do
    echo "$f"
    ffprobe -v error -select_streams v:0 -show_entries \
        stream=sample_aspect_ratio,color_range,color_space,color_transfer,color_primaries -of compact=p=0 "$f"
done
ffmpeg -v error -ss 0.4 -i buffer.mp4 -frames:v 1 -pix_fmt yuv420p -f rawvideo buffer.yuv
ffmpeg -v error -i clip.mp4 -frames:v 1 -pix_fmt yuv420p -f rawvideo clip.yuv

python3 - <<'PY'
import numpy as np

def sample(image, x, y):
    def linear(a, pos):
        pos = pos.clip(0, len(a)-1)
        i = pos.astype(int)
        f = (pos-i)[:, None, None]
        return (1-f)*a[i] + f*a[(i+1).clip(max=len(a)-1)]
    rows = linear(image, y)
    return linear(rows.swapaxes(0, 1), x).swapaxes(0, 1)

def rgb(path):
    raw = np.fromfile(path, 'u1').astype(float)
    y = (raw[:1920*1080].reshape(1080, 1920)-16)/219
    uv = (raw[1920*1080:].reshape(2, 540, 960).transpose(1, 2, 0)-128)/224
    u, v = sample(uv, np.arange(1920)/2, np.arange(1080)/2-0.25).transpose(2, 0, 1)
    r, b = y+1.5748*v, y+1.8556*u
    g = (y-0.2126*r-0.0722*b)/0.7152
    return (255*np.stack([r, g, b], axis=2)).clip(0, 255).round()

def blocks(image):
    h, w, _ = image.shape
    return image[:h//16*16].reshape(h//16, 16, w//16, 16, 3).mean(axis=(1, 3))

feed = rgb('feed.yuv')
for path in ['buffer.yuv', 'clip.yuv']:
    print(path, abs(blocks(rgb(path))-blocks(feed)).mean())
preview = sum(sample(feed, (np.arange(1280)+x)*1920/1280-0.5, (np.arange(800)+y)*1080/800-0.5)
              for x in (0.25, 0.75) for y in (0.25, 0.75))/4
for path in ['old.rgb', 'preview.rgb']:
    actual = np.fromfile(path, 'u1').reshape(800, 1280, 3)
    print(path, abs(blocks(actual)-blocks(preview.round())).mean())
PY
```

The card check is still open on both platforms. Hold the source still,
take a snapshot in an uncompressed mode and save the same picture
through Live rewind.
Keep the pinned `buffer.mp4` before leaving review. Probe it and the
export as above, and compare the preview and decoded clip with the
snapshot at matching sizes. Check the live window alongside the preview.
The bars do not exercise the card, hardware encoder or display.
