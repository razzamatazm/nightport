# Coding standards, native app

Read during review. Formatting, lints and safety comments on `unsafe` are
enforced by `scripts/check.sh`; this file holds only what a linter cannot
judge.

## One source of framing for screen and file

Anything drawn over or into the picture reaches the viewer three ways: the
screen (`shaders/present.wgsl`), screenshots (`video::capture_still`) and
recordings (`inset/`, on the CPU). All three must take their geometry from
the same function and the same settings, as `video::crop_window` and
`App::pip_fractions` do for the inset. A change that adjusts one path and not
the others is a defect, even when the screen looks right.

## The capture queue is the hot path

The recorder's `SampleTap::video` and `SampleTap::audio` run on the capture
card's queue once per frame or audio block, up to 120 times a second at 4K.
(The webcam's tap, `InsetFeed`, runs at the webcam's 30 and is not held to
this.) Work added there needs a measured frame count
from a ten-second 4K60 and 1440p120 recording (see `docs/verifying.md`), with
zero skipped frames. Per-frame allocation and anything that can block on the
UI thread do not belong there.

The recorder feeds two consumers from that queue: the recording and the
replay buffer. The levels fix, the inset copy and the microphone mix are
done once per frame or block for both (`Recorder::fix_levels`,
`with_inset`, `mix`; on Windows `Recorder::prepare` and `audio`). Work that should reach files belongs there, not in
one consumer, or the two drift.

When a recording pauses, stops or is cut short is decided once for both
systems, in `RecorderOn` (`src/record/mod.rs`), and tested there on a made up
platform. The frame path of each system calls it (`check_shape`, `follow`,
`cut_short`) and does not repeat it.

The picture is encoded once for both. The Mac's one hardware encoder
cannot carry two full streams of the larger pictures, so a recording and
the replay buffer share a `Feed` (`src/encoder.rs`) and each only packages
its compressed frames. The two are never on an encoder each: a recording
that asks for a different stream from the buffer's takes the buffer with
it (`Recorder::open_recording`, `open_replay`). A change to the
encoder's load, or to what runs on its output thread (`Feed::open`'s
callback, `Track::offer`), needs the frame counts above with the buffer on
and a recording running, and neither may skip a frame.

Nothing on the capture queue waits for the encoder. It makes its caller
wait once it holds fourteen frames, so frames go to it through the feed's
own queue and thread (`Feed::encode`), and an encoder is opened on a
thread of its own, never on the queue. An encoder is not left idle while
it has a recording either: it falls behind when frames come again.

A compressed frame leans on the one before it. A writer that misses one
takes nothing until the next keyframe (`Gate`), and a frame handed to the
encoder comes back later, on another thread, so what it is for goes in
with it (`Route`) and is never read from the recorder's state when it
comes out.

Write to the encoder's pixel buffers; do not read them back. Reading a
plane the pool handed out cost 100 ns a pixel on the 4:2:0 path, 10 ms a
frame for a small inset. Blend against the source frame or skip the read
when the new pixel is opaque, as `inset::put` does.

## Nothing that matters inside a log call

The `log` macros evaluate their arguments only when that level is on. A call
with an effect in there runs in a test with `RUST_LOG` set and not in the app:
that is how resuming a recording was once lost. Do the work first and log
what it returned.

## The displayed frame is not the recorder's to change

The buffer handed to `SampleTap::video` goes on to the screen. The one
in-place edit is the levels fix, which the recorder reports back so the
screen decodes it correctly. Anything else drawn for the file goes on a copy
from the encoder's pool.

On Windows a frame cannot be written at all once it is shared, and the
recorder makes its own copy in the encoder's format.

## Colour claims come with numbers

A change to levels, matrices or chroma handling states the measured error
against the uncompressed feed (method in `docs/verifying.md`), not a
description of how it looks.

## Test runs stay out of the user's files

Hooks and self-tests write under `NIGHTPORT_DATA_DIR` or a path given on the
command line, never the user's Movies, Pictures or settings.
