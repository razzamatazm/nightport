//! Recording to MP4 with the hardware encoder, and the replay buffer's
//! encoder beside it.
//!
//! The recorder sits on the capture queue and is given the session's own
//! frames and sound, so the file carries the device's frames and timestamps
//! with no trip through the screen. Sound and picture share one clock, which
//! keeps them locked.
//!
//! A pause leaves a stretch of that clock out of the file. Both tracks are
//! cut at the same two instants (the first frame not written and the first
//! frame written again) and everything after is moved earlier by the length
//! of the cut, so the file plays straight through with the tracks still
//! locked. See `Timeline`.
//!
//! What a file holds, how it is timed and when it begins and ends is decided
//! here, once, in `RecorderOn`. Each platform supplies a `System`: how it
//! opens its encoders and packages what they make (`Platform`), and the
//! frame and sound paths, which call back here for what the two share.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use crate::audio::MicSource;
use crate::inset::{InsetFeed, InsetSpec};
use crate::replay::Held;
use crate::settings::{Codec, LevelsMode, Quality};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::*;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

/// An instant or a length of time on the capture clock, as the platform
/// counts it. Exact, where seconds in floating point are not.
pub trait Time: Copy {
    const ZERO: Self;
    fn seconds(self) -> f64;
    fn plus(self, other: Self) -> Self;
    fn minus(self, other: Self) -> Self;
    fn is_zero(self) -> bool;
}

/// One stretch of a recording between pauses.
#[derive(Clone, Copy)]
struct Span<T> {
    /// Where it begins and ends on the capture clock, in seconds. The end
    /// is infinite until a pause sets it.
    from: f64,
    to: f64,
    /// Paused time before it: how much earlier its samples sit in the file.
    cut: T,
}

/// The stretches of the capture clock a recording keeps. Pictures and sound
/// are both placed by it, which is what holds them together across a pause:
/// a frame or a sample is in the file if its time falls inside a span, and
/// is moved earlier by that span's `cut`.
///
/// Sound reaches the recorder a little after the picture it belongs to, so
/// by the time a block arrives the recording may have been paused, or
/// paused and resumed. The spans are kept so that the block is still cut
/// where the picture was.
pub struct Timeline<T> {
    spans: Vec<Span<T>>,
    /// Time of the first frame left out, while paused.
    paused_at: Option<T>,
}

/// Part of a block of sound that belongs in the file.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Piece {
    first: usize,
    count: usize,
    /// Index of the span it falls in.
    span: usize,
}

impl<T: Time> Timeline<T> {
    fn new(start: T) -> Self {
        // Room for a few pauses up front, so the capture queue rarely allocates for one.
        let mut spans = Vec::with_capacity(16);
        spans.push(Span { from: start.seconds(), to: f64::INFINITY, cut: T::ZERO });
        Self { spans, paused_at: None }
    }

    fn last(&self) -> Span<T> {
        self.spans[self.spans.len() - 1]
    }

    fn paused(&self) -> bool {
        self.paused_at.is_some()
    }

    /// Stop keeping at `at`, the time of the first frame left out.
    fn pause(&mut self, at: T) {
        if self.paused_at.is_none() {
            let last = self.spans.len() - 1;
            self.spans[last].to = at.seconds();
            self.paused_at = Some(at);
        }
    }

    /// Keep again from `at`, the time of the first frame written after the
    /// pause. Returns how much was left out, in seconds.
    fn resume(&mut self, at: T) -> f64 {
        let Some(paused_at) = self.paused_at.take() else {
            return 0.0;
        };
        let left_out = at.minus(paused_at);
        let cut = self.last().cut.plus(left_out);
        self.spans.push(Span { from: at.seconds(), to: f64::INFINITY, cut });
        left_out.seconds()
    }

    /// Pause or resume at `at`, the time of the frame in hand, if `paused`
    /// is not how things stand. Returns how much a resume left out, in
    /// seconds.
    ///
    /// The frame path asks this of every frame. It once ended a pause from
    /// inside the arguments of a log line, which are left alone unless
    /// somebody is listening: with the log quiet no pause ever ended.
    fn follow(&mut self, paused: bool, at: T) -> Option<f64> {
        match (paused, self.paused()) {
            (true, false) => {
                self.pause(at);
                None
            }
            (false, true) => Some(self.resume(at)),
            _ => None,
        }
    }

    /// Where a frame taken at `pts` goes in the file. The Mac's writers are
    /// handed the cut instead, since their frames come back from the
    /// encoder on another thread.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    fn place(&self, pts: T) -> T {
        let cut = self.last().cut;
        if cut.is_zero() {
            return pts;
        }
        pts.minus(cut)
    }

    /// The parts of a block of `samples` at `rate`, starting at `starts`,
    /// that fall inside spans. Edges round the same way at both ends of a
    /// pause, so what is cut from the sound is the length of the pause to
    /// within a sample.
    fn pieces(&self, starts: f64, samples: usize, rate: f64, mut each: impl FnMut(Piece)) {
        let index = |time: f64| (((time - starts) * rate - 1e-6).ceil().max(0.0) as usize).min(samples);
        let ends = starts + samples as f64 / rate;
        // The newest span is nearly always the one, so look from that end,
        // then hand the pieces over oldest first: the file wants its sound in order.
        let first = self.spans.iter().rposition(|s| s.to <= starts).map_or(0, |i| i + 1);
        for (span, s) in self.spans.iter().enumerate().skip(first) {
            if s.from >= ends {
                break;
            }
            let (first, end) = (index(s.from), index(s.to));
            if end > first {
                each(Piece { first, count: end - first, span });
            }
        }
    }
}

/// What a recording should hold besides the picture.
#[derive(Default)]
pub struct Options {
    /// Carry the capture device's sound.
    pub with_audio: bool,
    pub fps: f64,
    /// Microphone to mix over that sound.
    pub mic: Option<MicSource>,
    /// Shape the picture is shown at, when not the shape of its pixels.
    pub display_aspect: Option<f64>,
    pub codec: Codec,
    pub quality: Quality,
}

/// What the replay buffer holds. A change to anything but the length
/// starts the buffer again, since one stream cannot change its encoding
/// part way.
#[derive(Clone, PartialEq, Debug)]
pub struct ReplayOptions {
    /// The most a save can give: one of `replay::LENGTHS`.
    pub seconds: u32,
    pub with_audio: bool,
    pub fps: f64,
    pub display_aspect: Option<f64>,
    pub codec: Codec,
    pub quality: Quality,
}

impl ReplayOptions {
    fn same_stream(&self, other: &Self) -> bool {
        Self { seconds: other.seconds, ..self.clone() } == *other
    }
}

/// About how many bytes a full replay buffer of `seconds` holds at most:
/// the video bitrate over its length and the few fragments kept beyond
/// it, with the sound. A still picture takes far less.
pub fn replay_bytes(w: usize, h: usize, fps: f64, codec: Codec, quality: Quality, seconds: u32) -> f64 {
    let hevc = uses_hevc(codec, w, h, fps);
    let bits = f64::from(bitrate(w, h, fps, hevc, quality)) + 192_000.0;
    bits / 8.0 * (f64::from(seconds) + 3.0)
}

/// Wall-clock time a recording has run, less its pauses. For the timer on
/// screen; the file is timed by the capture clock.
struct Stopwatch {
    since: Instant,
    paused: Duration,
    paused_at: Option<Instant>,
}

impl Stopwatch {
    fn start() -> Self {
        Self { since: Instant::now(), paused: Duration::ZERO, paused_at: None }
    }

    fn pause(&mut self) {
        self.paused_at.get_or_insert_with(Instant::now);
    }

    fn resume(&mut self) {
        if let Some(at) = self.paused_at.take() {
            self.paused += at.elapsed();
        }
    }

    /// Time recorded so far. Pauses are not counted.
    fn elapsed(&self) -> Duration {
        let until = self.paused_at.unwrap_or_else(Instant::now);
        until.duration_since(self.since).saturating_sub(self.paused)
    }
}

/// How long a stopped recording waits for its sound to reach the last frame.
const AUDIO_CATCH_UP: Duration = Duration::from_millis(1200);

/// Told how a file came out: where it is once it plays, or why there is none.
pub type Done = Box<dyn FnOnce(Result<PathBuf, String>) + Send>;

/// What a platform supplies to the recorder: how it opens, shares and feeds
/// its encoders and packages what comes out. When to do any of that, and
/// what becomes of a recording that is paused, stopped or cut short, is
/// decided once, in `RecorderOn`.
///
/// These are called with the recorder's locks held, `finish`, `close` and
/// `save` excepted: only those three may wait for an encoder or the disk.
pub trait Platform: Sized + Send + Sync + 'static {
    type Time: Time;
    /// What frames must have in common to go into one file.
    type Shape: Copy + PartialEq;
    /// A file being written.
    type Recording: Send;
    /// A recording's encoder while it opens on another thread.
    type Opening: Send;
    /// The replay buffer while it runs.
    type Buffer: Send;
    /// A replay buffer while it opens on another thread.
    type BufferOpening: Send;
    /// What a replay buffer has kept, for the UI to ask after and save from.
    type Tape: Send + Sync;
    /// Whether the program must not end while an encoder is being shut down.
    const CLOSE_BEFORE_EXIT: bool;

    fn shape(recording: &Self::Recording) -> Self::Shape;
    fn timeline(recording: &mut Self::Recording) -> &mut Timeline<Self::Time>;
    /// A pause has just ended in the timeline, for a platform that has to
    /// tell its encoder.
    fn resumed(_: &mut Self::Recording) {}
    /// Why nothing more can be written, once that is so.
    fn failure(recording: &Self::Recording) -> Option<String>;
    /// No more frames will come.
    fn end(recording: &mut Self::Recording);
    /// True once the sound has reached the end of the picture and every
    /// frame is out of the encoder, as far as finishing needs that.
    fn settled(recording: &Self::Recording) -> bool;
    /// Close the file and say how it went. Never called on the capture queue,
    /// unless the system will not give the recorder a thread to wait on.
    fn finish(recording: Self::Recording, done: Done);

    fn tape(buffer: &Self::Buffer) -> &Arc<Self::Tape>;
    /// Time of the newest frame the buffer has been shown, in seconds.
    fn seen(buffer: &Self::Buffer) -> f64;
    /// Shut a buffer down. Never called on the capture queue.
    fn close(buffer: Self::Buffer);

    fn set_keep(tape: &Self::Tape, seconds: u32);
    fn held(tape: &Self::Tape) -> Held;
    /// When the oldest picture that could be saved was taken.
    fn oldest(tape: &Self::Tape) -> f64;
    /// Write the `last` seconds before `upto` to `path`. `frame` is how long
    /// one lasts. Returns the clip's length.
    fn save(tape: &Self::Tape, upto: f64, last: f64, frame: f64, path: &Path) -> Result<f64, String>;
}

// There is one of these, and it changes a few times a recording: its size costs nothing.
#[allow(clippy::large_enum_variant)]
enum State<P: Platform> {
    Idle,
    /// Waiting for the first frames, which say what the file must hold.
    Armed {
        path: PathBuf,
        options: Options,
        #[cfg_attr(windows, allow(dead_code))]
        since: Instant,
        /// The recording's own encoder, while it opens on another thread.
        opening: Option<P::Opening>,
    },
    Writing(P::Recording),
    /// Stopped: no more picture, sound still arriving for the last frames.
    Draining {
        recording: P::Recording,
        done: Done,
    },
}

struct Replay<P: Platform> {
    want: Option<ReplayOptions>,
    /// When the first frame came after `want` was last set, for the wait
    /// on the sound's format. Not when it was set: that is before the
    /// device opens, and a 4K picture can then beat the first sound by
    /// longer than the wait, leaving the buffer silent for good.
    #[cfg_attr(windows, allow(dead_code))]
    since: Option<Instant>,
    opening: Option<P::BufferOpening>,
    buffer: Option<P::Buffer>,
    /// The encoder would not open or stopped. Not tried again until the
    /// options change.
    broken: bool,
}

/// The recorder the app uses, on the system it is built for.
pub type Recorder = RecorderOn<System>;

/// A recorder and its replay buffer. The control methods and the state are
/// the same on every platform; `system` holds what only one needs.
pub struct RecorderOn<P: Platform> {
    /// Frames written and frames the encoder was too busy to take.
    pub written: Arc<AtomicU32>,
    pub skipped: Arc<AtomicU32>,
    /// The same counts for the replay buffer.
    pub replay_frames: Arc<AtomicU32>,
    pub replay_skipped: Arc<AtomicU32>,
    /// Frames the buffer left to a recording whose encoder was behind.
    #[cfg(windows)]
    pub replay_yielded: AtomicU32,
    state: Mutex<State<P>>,
    started: Mutex<Option<Stopwatch>>,
    /// Asked to pause. Takes effect on the next frame, which is where the
    /// file is cut.
    want_paused: AtomicBool,
    levels: Mutex<LevelsMode>,
    inset: Mutex<Option<InsetSpec>>,
    feed: Arc<InsetFeed>,
    /// Microphone mixed over the capture's sound, for as long as anything
    /// is being written.
    mic: Mutex<Option<MicSource>>,
    /// Why the last recording ended on its own, until the UI collects it.
    failure: Mutex<Option<String>>,
    /// Files still being finished after they ended.
    finishing: Arc<AtomicU32>,
    /// Encoders and writers being shut down on threads of their own.
    closing: Arc<AtomicU32>,
    /// The replay buffer. Taken after `state`, never before it.
    replay: Mutex<Replay<P>>,
    /// What the running buffer has kept, again, where the UI reads it
    /// without waiting on the capture queue.
    tape: Mutex<Option<Arc<P::Tape>>>,
    /// Why the buffer stopped on its own, until the UI collects it.
    replay_failure: Mutex<Option<String>>,
    /// True while a replay is being written to its file.
    replay_saving: Arc<AtomicBool>,
    /// For the thread that waits for a stopped recording's last sound.
    this: Weak<Self>,
    system: P,
}

impl<P: Platform> RecorderOn<P> {
    fn with(system: P) -> Arc<Self> {
        Arc::new_cyclic(|this| Self {
            written: Default::default(),
            skipped: Default::default(),
            replay_frames: Default::default(),
            replay_skipped: Default::default(),
            #[cfg(windows)]
            replay_yielded: Default::default(),
            state: Mutex::new(State::Idle),
            started: Mutex::new(None),
            want_paused: AtomicBool::new(false),
            levels: Mutex::new(LevelsMode::Auto),
            inset: Mutex::new(None),
            feed: Default::default(),
            mic: Mutex::new(None),
            failure: Mutex::new(None),
            finishing: Default::default(),
            closing: Default::default(),
            replay: Mutex::new(Replay { want: None, since: None, opening: None, buffer: None, broken: false }),
            tape: Mutex::new(None),
            replay_failure: Mutex::new(None),
            replay_saving: Default::default(),
            this: this.clone(),
            system,
        })
    }

    /// Do what may wait for an encoder on a thread of its own. Neither the
    /// capture queue nor the window can wait for one: a writer that is
    /// cancelled waits for its own threads, and the last one off an encoder
    /// waits for the encoder to hand back what it holds.
    fn later(&self, work: impl FnOnce() + Send + 'static) {
        self.closing.fetch_add(1, Ordering::SeqCst);
        let closing = self.closing.clone();
        let spawned = std::thread::Builder::new().name("writer-close".into()).spawn(move || {
            work();
            closing.fetch_sub(1, Ordering::SeqCst);
        });
        if let Err(e) = spawned {
            self.closing.fetch_sub(1, Ordering::SeqCst);
            log::warn!("could not close a writer off the calling thread: {e}");
        }
    }

    /// Let go of the running replay buffer, if there is one.
    fn drop_buffer(&self, replay: &mut Replay<P>) {
        *self.tape.lock() = None;
        if let Some(buffer) = replay.buffer.take() {
            self.later(move || P::close(buffer));
        }
    }

    /// Stop the webcam's side from drawing insets, unless a recording or
    /// the replay buffer still takes them.
    fn release_inset(&self, replay: &Replay<P>) {
        let buffering = replay.want.is_some() && !replay.broken;
        if !buffering && self.started.lock().is_none() {
            self.feed.request(None);
        }
    }

    /// Keep recordings on the same levels as the live picture.
    pub fn set_levels(&self, mode: LevelsMode) {
        *self.levels.lock() = mode;
    }

    /// Where the webcam inset goes in recorded frames, or `None` for no
    /// inset. Takes effect on the next frame, mid-recording included.
    pub fn set_inset(&self, spec: Option<InsetSpec>) {
        *self.inset.lock() = spec;
    }

    /// The tap to put on the webcam's capture, which supplies the inset.
    pub fn inset_feed(&self) -> Arc<InsetFeed> {
        self.feed.clone()
    }

    /// The microphone to mix over the capture's sound, or `None` to stop
    /// mixing one. A recording started with a microphone sets its own.
    pub fn set_mic(&self, mic: Option<MicSource>) {
        *self.mic.lock() = mic;
    }

    /// Turn the replay buffer on with these options, or off with `None`.
    /// It starts on the next frame. Turning it off, or changing anything
    /// but the length, drops what it held.
    pub fn set_replay(&self, want: Option<ReplayOptions>) {
        let mut replay = self.replay.lock();
        if replay.want == want {
            return;
        }
        let same_stream = matches!((&replay.want, &want), (Some(a), Some(b)) if a.same_stream(b));
        replay.want = want;
        replay.since = None;
        replay.broken = false;
        if same_stream {
            if let (Some(buffer), Some(want)) = (&replay.buffer, &replay.want) {
                P::set_keep(P::tape(buffer), want.seconds);
            }
            return;
        }
        // A buffer that has just finished opening may be in there.
        if let Some(opening) = replay.opening.take() {
            self.later(move || drop(opening));
        }
        self.drop_buffer(&mut replay);
        self.release_inset(&replay);
    }

    /// How much the replay buffer holds, while it runs.
    pub fn replay_held(&self) -> Option<Held> {
        self.tape.lock().as_ref().map(|tape| P::held(tape))
    }

    /// True while a replay is being written to its file.
    pub fn replay_saving(&self) -> bool {
        self.replay_saving.load(Ordering::SeqCst)
    }

    /// Why the replay buffer stopped on its own: its encoder would not
    /// open, or failed.
    pub fn take_replay_failure(&self) -> Option<String> {
        self.replay_failure.lock().take()
    }

    /// Write the last `last` seconds of the replay buffer to `path`, or
    /// all it may hold with `None`. The clip ends at the frame on screen
    /// now. `done` runs once the file is whole, with the clip's length in
    /// seconds, or with the reason there is no file.
    ///
    /// An error returned here means nothing was started and `done` will
    /// not run: the buffer is off, holds under a second, or is still
    /// writing the last save.
    pub fn save_replay(
        &self,
        last: Option<u32>,
        path: PathBuf,
        done: impl FnOnce(Result<(PathBuf, f64), String>) + Send + 'static,
    ) -> Result<(), &'static str> {
        let (tape, upto, frame, keep) = {
            let replay = self.replay.lock();
            let (Some(buffer), Some(want)) = (&replay.buffer, &replay.want) else {
                return Err("The replay buffer is not running");
            };
            (P::tape(buffer).clone(), P::seen(buffer), 1.0 / want.fps.clamp(1.0, 240.0), want.seconds)
        };
        if upto - P::oldest(&tape) < 1.0 {
            return Err("Less than a second of replay so far");
        }
        if self.replay_saving.swap(true, Ordering::SeqCst) {
            return Err("Still saving the last replay");
        }
        let last = f64::from(last.unwrap_or(keep).min(keep));
        let saving = self.replay_saving.clone();
        let spawned = std::thread::Builder::new().name("replay-save".into()).spawn(move || {
            let began = Instant::now();
            let result = P::save(&tape, upto, last, frame, &path);
            log::info!("replay save took {} ms: {result:?}", began.elapsed().as_millis());
            saving.store(false, Ordering::SeqCst);
            done(result.map(|seconds| (path, seconds)));
        });
        if spawned.is_err() {
            self.replay_saving.store(false, Ordering::SeqCst);
            return Err("Could not start the save");
        }
        Ok(())
    }

    /// The replay buffer's encoder would not open, or has stopped.
    fn lose_replay(&self, replay: &mut Replay<P>, reason: String) {
        log::error!("replay buffer: {reason}");
        self.drop_buffer(replay);
        replay.broken = true;
        self.release_inset(replay);
        *self.replay_failure.lock() = Some(reason);
    }

    /// Begin recording to `path`. The file opens when the next frame lands.
    pub fn start(&self, path: PathBuf, mut options: Options) {
        let mut state = self.state.lock();
        if matches!(*state, State::Idle) {
            if let Some(mic) = options.mic.take() {
                self.set_mic(Some(mic));
            }
            self.written.store(0, Ordering::Relaxed);
            self.skipped.store(0, Ordering::Relaxed);
            *state = State::Armed { path, options, since: Instant::now(), opening: None };
            self.want_paused.store(false, Ordering::Relaxed);
            *self.started.lock() = Some(Stopwatch::start());
        }
    }

    /// Leave what follows out of the file until `resume`. The live picture
    /// and sound carry on; only the file waits.
    pub fn pause(&self) {
        if let Some(watch) = &mut *self.started.lock() {
            watch.pause();
            self.want_paused.store(true, Ordering::Relaxed);
        }
    }

    pub fn resume(&self) {
        if let Some(watch) = &mut *self.started.lock() {
            watch.resume();
            self.want_paused.store(false, Ordering::Relaxed);
        }
    }

    /// True while a recording is paused.
    pub fn paused(&self) -> bool {
        self.started.lock().as_ref().is_some_and(|watch| watch.paused_at.is_some())
    }

    /// Finish the file. `done` runs once it is playable, or with the reason
    /// it is not.
    pub fn stop(&self, done: impl FnOnce(Result<PathBuf, String>) + Send + 'static) {
        *self.started.lock() = None;
        let mut state = self.state.lock();
        self.release_inset(&self.replay.lock());
        match &mut *state {
            State::Idle | State::Draining { .. } => {}
            State::Armed { opening, .. } => {
                let opening = opening.take();
                *state = State::Idle;
                drop(state);
                let reason = match opening {
                    // An encoder still opening is let go off this thread.
                    Some(opening) => {
                        self.later(move || drop(opening));
                        "Stopped before the recording began"
                    }
                    None => "No frames arrived",
                };
                done(Err(reason.into()));
            }
            State::Writing(_) => self.drain(&mut state, Box::new(done)),
        }
    }

    /// Why a recording stopped on its own: the file would not open, the
    /// frames changed size, or a write failed underneath it.
    pub fn take_failure(&self) -> Option<String> {
        if let Some(reason) = self.failure.lock().take() {
            return Some(reason);
        }
        let mut state = self.state.lock();
        let State::Writing(recording) = &*state else {
            return None;
        };
        let reason = P::failure(recording)?;
        self.cut_short(&mut state, &self.replay.lock(), reason);
        self.failure.lock().take()
    }

    /// End a recording that cannot go on, and leave the reason for the UI.
    /// The file is finished as if stopped, so that it plays up to here.
    /// Also for one that never opened, which has no file to finish.
    fn cut_short(&self, state: &mut State<P>, replay: &Replay<P>, reason: String) {
        log::error!("recording: {reason}");
        *self.started.lock() = None;
        *self.failure.lock() = Some(reason);
        self.release_inset(replay);
        self.drain(
            state,
            Box::new(|result| match result {
                Ok(path) => log::info!("what was recorded until then is in {}", path.display()),
                Err(e) => log::warn!("the file it leaves may not play: {e}"),
            }),
        );
    }

    /// End the file being written if the frame in hand cannot go in it. A
    /// file holds one size of picture. Asked of every frame, before anything
    /// is opened for it, and paused or not: on the Mac the replay buffer has
    /// to move to the new size with the same frame, and would otherwise go
    /// on the encoder of a recording of the old one.
    fn check_shape(&self, state: &mut State<P>, replay: &Replay<P>, shape: P::Shape) {
        if matches!(&*state, State::Writing(recording) if P::shape(recording) != shape) {
            self.cut_short(state, replay, "the resolution changed".into());
        }
    }

    /// The recording being written, and whether its file takes the frame
    /// taken `at`. Pauses begin and end here, on a frame, so that the sound
    /// can be cut at the same two instants. See `Timeline`.
    fn follow<'a>(&self, state: &'a mut State<P>, at: P::Time) -> Option<(&'a mut P::Recording, bool)> {
        let State::Writing(recording) = state else {
            return None;
        };
        let paused = self.want_paused.load(Ordering::Relaxed);
        if let Some(left_out) = P::timeline(recording).follow(paused, at) {
            P::resumed(recording);
            log::info!("recording resumed, {left_out:.4} s left out");
        }
        Some((recording, !paused))
    }

    /// End the file being written.
    ///
    /// Capture audio reaches us a little after the picture it belongs to,
    /// and the last frames may still be in the encoder, so the picture stops
    /// here and both are given a moment to arrive before the file is closed.
    /// That wait has a thread of its own: the capture may stop first, and
    /// then nothing else would close the file. It holds on to the recorder,
    /// so the file is closed even if nobody else does.
    fn drain(&self, state: &mut State<P>, done: Done) {
        let State::Writing(mut recording) = std::mem::replace(state, State::Idle) else {
            return;
        };
        P::end(&mut recording);
        *state = State::Draining { recording, done };
        self.finishing.fetch_add(1, Ordering::SeqCst);
        let deadline = Instant::now() + AUDIO_CATCH_UP;
        let this = self.this.upgrade().expect("a recorder in use is in its Arc");
        let spawned = std::thread::Builder::new().name("recording-end".into()).spawn(move || loop {
            let mut state = this.state.lock();
            let waiting = matches!(&*state, State::Draining { recording, .. } if !P::settled(recording));
            if !waiting || Instant::now() >= deadline {
                let ended = std::mem::replace(&mut *state, State::Idle);
                drop(state);
                return this.finish(ended);
            }
            drop(state);
            std::thread::sleep(Duration::from_millis(5));
        });
        if let Err(e) = spawned {
            // Better a stall here than a file that never closes.
            log::warn!("could not wait for the end of a recording: {e}");
            self.finish(std::mem::replace(state, State::Idle));
        }
    }

    /// Close a file that was waiting for its sound and its last frames.
    fn finish(&self, ended: State<P>) {
        if let State::Draining { recording, done } = ended {
            let finishing = self.finishing.clone();
            P::finish(
                recording,
                Box::new(move |result| {
                    finishing.fetch_sub(1, Ordering::SeqCst);
                    done(result);
                }),
            );
        }
    }

    /// True while a recording that has ended is still being written out.
    pub fn busy(&self) -> bool {
        self.finishing.load(Ordering::SeqCst) > 0
    }

    /// Block until every ended recording and saved replay is playable on disk, or `limit`
    /// passes. For quitting: a file abandoned mid-finish will not open.
    pub fn wait_until_finished(&self, limit: Duration) {
        let deadline = Instant::now() + limit;
        while (self.busy() || self.replay_saving()) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        if P::CLOSE_BEFORE_EXIT {
            self.set_replay(None);
            while self.closing.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }

    /// Time recorded so far, while recording. Pauses are not counted.
    pub fn elapsed(&self) -> Option<Duration> {
        self.started.lock().as_ref().map(Stopwatch::elapsed)
    }
}

fn gcd(a: i64, b: i64) -> i64 {
    if b == 0 {
        a.max(1)
    } else {
        gcd(b, a % b)
    }
}

/// Pixel aspect ratio that shows a `w`x`h` frame at `display` (width over
/// height), as a reduced fraction. `None` when the pixels are square.
fn pixel_aspect(w: usize, h: usize, display: f64) -> Option<(i32, i32)> {
    let square = w as f64 / h as f64;
    if !(0.2..=10.0).contains(&display) || (display / square - 1.0).abs() < 0.01 {
        return None;
    }
    let (num, den) = ((display * h as f64).round() as i64, w as i64);
    let g = gcd(num, den);
    Some(((num / g) as i32, (den / g) as i32))
}

/// Whether an automatic recording is HEVC. H.264 plays everywhere, but the
/// hardware H.264 encoder runs out of room near 440 million pixels a second:
/// it skips frames at 4K60, and at 1440p120 whenever the machine does
/// anything else, such as saving a screenshot. HEVC takes both in stride.
fn needs_hevc(w: usize, h: usize, fps: f64) -> bool {
    (w * h) as f64 * fps > 300e6
}

/// Whether a recording made with this Codec setting is HEVC.
fn uses_hevc(codec: Codec, w: usize, h: usize, fps: f64) -> bool {
    match codec {
        Codec::Auto => needs_hevc(w, h, fps),
        Codec::H264 => false,
        Codec::Hevc => true,
    }
}

fn bitrate(w: usize, h: usize, fps: f64, hevc: bool, quality: Quality) -> i32 {
    // About 0.12 bits per pixel for H.264 (15 Mbps at 1080p60); HEVC needs
    // roughly two thirds of that (40 Mbps at 4K60). The quality setting
    // scales that, inside the same limits.
    let per_pixel = if hevc { 0.08 } else { 0.12 } * quality.scale();
    ((w * h) as f64 * fps.clamp(24.0, 120.0) * per_pixel).clamp(4e6, 90e6) as i32
}

#[inline(always)]
fn expand_luma(v: u8) -> u8 {
    (((v.max(16) - 16) as u16 * 149 + 64) >> 7).min(255) as u8
}

#[inline(always)]
fn expand_chroma(v: u8) -> u8 {
    ((((v as i16 - 128) * 291 + 128) >> 8) + 128).clamp(0, 255) as u8
}

#[cfg(test)]
mod lifecycle;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quality_scales_the_bitrate() {
        // Standard is the rate recordings had before the setting existed.
        assert_eq!(bitrate(1920, 1080, 60.0, false, Quality::Standard), 14_929_920);
        assert_eq!(bitrate(3840, 2160, 60.0, true, Quality::Standard), 39_813_120);
        for (w, h, fps, hevc) in [(1920, 1080, 60.0, false), (2560, 1440, 120.0, true), (3840, 2160, 60.0, true)] {
            let standard = bitrate(w, h, fps, hevc, Quality::Standard) as f64;
            let ratio = |q| bitrate(w, h, fps, hevc, q) as f64 / standard;
            assert!((ratio(Quality::High) - 1.5).abs() < 1e-6, "{w}x{h} high");
            assert!((ratio(Quality::Compact) - 0.6).abs() < 1e-6, "{w}x{h} compact");
        }
        // The limits hold at every quality: 4K60 H.264 on High would ask
        // for 90 Mbps and a small picture on Compact for under 4.
        assert_eq!(bitrate(3840, 2160, 120.0, false, Quality::High), 90_000_000);
        assert_eq!(bitrate(640, 480, 30.0, false, Quality::Compact), 4_000_000);
    }

    #[cfg(target_os = "macos")]
    fn seconds(s: f64) -> objc2_core_media::CMTime {
        // SAFETY: making a plain time value.
        unsafe { objc2_core_media::CMTime::with_seconds(s, 1_000_000) }
    }

    #[cfg(windows)]
    fn seconds(s: f64) -> crate::capture::Ticks {
        crate::capture::Ticks((s * 1e7).round() as i64)
    }

    fn pieces_of(t: &Timeline<impl Time>, starts: f64, samples: usize) -> Vec<Piece> {
        let mut all = Vec::new();
        t.pieces(starts, samples, 48_000.0, |p| all.push(p));
        all
    }

    /// Run by the test harness with no logger, as the app runs by default:
    /// nothing here may depend on a log line being read.
    #[test]
    fn a_pause_ends_on_the_first_frame_after_it_is_no_longer_wanted() {
        let mut t = Timeline::new(seconds(100.0));
        // Asked of every frame: nothing changes until the wish does.
        assert_eq!(t.follow(false, seconds(101.0)), None);
        assert_eq!(t.follow(true, seconds(102.0)), None);
        assert_eq!(t.follow(true, seconds(103.0)), None);
        assert!(t.paused());
        let left_out = t.follow(false, seconds(104.5)).expect("the pause ended");
        assert!((left_out - 2.5).abs() < 1e-9);
        assert!(!t.paused());
        assert_eq!(t.follow(false, seconds(105.0)), None);
        // Sound after the pause is kept again, and frames land earlier by its length.
        let mut kept = Vec::new();
        t.pieces(105.0, 480, 48_000.0, |piece| kept.push(piece));
        assert_eq!(kept, [Piece { first: 0, count: 480, span: 1 }]);
        assert!((Time::seconds(t.place(seconds(105.0))) - 102.5).abs() < 1e-9);
    }

    #[test]
    fn a_pause_moves_later_frames_earlier_by_its_length() {
        let mut t = Timeline::new(seconds(100.0));
        assert!(!t.paused());
        // Until a pause, times pass through untouched.
        assert_eq!(Time::seconds(t.place(seconds(104.0))), 104.0);
        t.pause(seconds(105.0));
        assert!(t.paused());
        t.resume(seconds(110.0));
        assert!(!t.paused());
        // The first frame after the pause lands where the first one left out would have.
        let at = |s: f64| Time::seconds(t.place(seconds(s)));
        assert!((at(110.0) - 105.0).abs() < 1e-9);
        // A second pause adds to the first.
        t.pause(seconds(112.0));
        t.resume(seconds(112.5));
        let at = |s: f64| Time::seconds(t.place(seconds(s)));
        assert!((at(112.5) - 107.0).abs() < 1e-9);
        assert!((at(120.0) - 114.5).abs() < 1e-9);
    }

    #[test]
    fn sound_is_cut_where_the_picture_was() {
        let block = 480; // 10 ms at 48 kHz
        let mut t = Timeline::new(seconds(100.0));
        let whole = |span| vec![Piece { first: 0, count: block, span }];
        // Before the first picture: nothing, then the part from the first picture on.
        assert_eq!(pieces_of(&t, 99.98, block), vec![]);
        assert_eq!(pieces_of(&t, 99.995, block), vec![Piece { first: 240, count: 240, span: 0 }]);
        assert_eq!(pieces_of(&t, 100.0, block), whole(0));
        assert_eq!(pieces_of(&t, 103.0, block), whole(0));

        // Paused at 105.0025: a block across that instant keeps its first quarter.
        t.pause(seconds(105.0025));
        assert_eq!(pieces_of(&t, 104.99, block), whole(0));
        assert_eq!(pieces_of(&t, 105.0, block), vec![Piece { first: 0, count: 120, span: 0 }]);
        assert_eq!(pieces_of(&t, 105.01, block), vec![]);
        assert_eq!(pieces_of(&t, 107.0, block), vec![]);

        // Resumed at 110.005: a block across that instant keeps its second half.
        t.resume(seconds(110.005));
        assert_eq!(pieces_of(&t, 109.99, block), vec![]);
        assert_eq!(pieces_of(&t, 110.0, block), vec![Piece { first: 240, count: 240, span: 1 }]);
        assert_eq!(pieces_of(&t, 110.01, block), whole(1));
        // Sound from before the pause that turns up late is still kept, and still cut there.
        assert_eq!(pieces_of(&t, 104.99, block), whole(0));
        assert_eq!(pieces_of(&t, 105.0, block), vec![Piece { first: 0, count: 120, span: 0 }]);

        // A pause shorter than a block takes a bite out of the middle.
        t.pause(seconds(112.002));
        t.resume(seconds(112.006));
        assert_eq!(
            pieces_of(&t, 112.0, block),
            vec![Piece { first: 0, count: 96, span: 1 }, Piece { first: 288, count: 192, span: 2 }]
        );
    }

    #[test]
    fn the_sound_cut_is_as_long_as_the_pause() {
        // Whatever the block size and wherever the edges fall, the samples
        // kept on either side of a pause add up to the time recorded.
        for (block, pause, resume) in
            [(480usize, 105.00317, 110.00761), (1024, 102.5, 103.25), (441, 101.0001, 109.9999)]
        {
            let rate = 48_000.0;
            let mut t = Timeline::new(seconds(100.0));
            t.pause(seconds(pause));
            t.resume(seconds(resume));
            let mut kept = 0usize;
            let blocks = (15.0 * rate / block as f64) as usize;
            for i in 0..blocks {
                t.pieces(100.0 + (i * block) as f64 / rate, block, rate, |p| kept += p.count);
            }
            let recorded = (blocks * block) as f64 / rate - (resume - pause);
            assert!((kept as f64 / rate - recorded).abs() <= 1.5 / rate, "block {block}: kept {kept}");
        }
    }

    #[test]
    fn expansion_restores_device_code_values() {
        // The decoder maps a device value v to 16 + v * 219 / 255 for luma
        // and 128 + (v - 128) * 224 / 255 for chroma. Expanding must land
        // back within one code value across the legal range.
        for v in 16u8..=235 {
            let squeezed = (16.0 + v as f32 * 219.0 / 255.0).round() as u8;
            assert!((expand_luma(squeezed) as i16 - v as i16).abs() <= 1, "luma {v}");
        }
        for v in 16u8..=240 {
            let squeezed = (128.0 + (v as f32 - 128.0) * 224.0 / 255.0).round() as u8;
            assert!((expand_chroma(squeezed) as i16 - v as i16).abs() <= 1, "chroma {v}");
        }
        assert_eq!(expand_chroma(128), 128);
    }

    #[test]
    fn squeezed_pictures_get_a_pixel_shape() {
        // 3440x1440 carried in a 4K frame.
        assert_eq!(pixel_aspect(3840, 2160, 3440.0 / 1440.0), Some((43, 32)));
        assert_eq!(pixel_aspect(1920, 1080, 16.0 / 9.0), None);
        assert_eq!(pixel_aspect(1920, 1080, 4.0 / 3.0), Some((3, 4)));
    }

    #[test]
    fn bitrate_scales_with_the_picture() {
        let standard = |w, h, fps, hevc| bitrate(w, h, fps, hevc, Quality::Standard);
        assert!((14_000_000..17_000_000).contains(&standard(1920, 1080, 60.0, false)));
        assert!(standard(3840, 2160, 60.0, true) > standard(1920, 1080, 60.0, false));
        assert!(standard(3840, 2160, 60.0, false) <= 90_000_000);
        assert!(needs_hevc(3840, 2160, 60.0) && needs_hevc(2560, 1440, 120.0));
        assert!(!needs_hevc(2560, 1440, 60.0) && !needs_hevc(1920, 1080, 120.0));
    }

    #[test]
    fn a_full_replay_buffer_is_about_the_bitrate_times_its_length() {
        // Measured at 4K60 over 60 seconds of noise: 317 to 319 MB.
        let bytes = replay_bytes(3840, 2160, 60.0, Codec::Auto, Quality::Standard, 60);
        assert!((310e6..320e6).contains(&bytes), "{bytes}");
        let small = replay_bytes(1920, 1080, 60.0, Codec::Auto, Quality::Standard, 15);
        assert!((30e6..40e6).contains(&small), "{small}");
    }
}
