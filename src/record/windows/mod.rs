//! The recorder on Windows: the hardware encoder and an MP4 writer of our
//! own, given the capture session's frames and sound.
//!
//! A frame passes through four threads. The capture's own thread makes it
//! ready (`picture`) and queues it; the encoder's thread compresses it
//! (`encoder`); and a file's thread writes it (`mp4`). So neither a busy
//! encoder nor a slow disk holds up the picture on screen: the one costs
//! skipped frames in the file, the other a longer queue in memory.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;

use parking_lot::Mutex;

use super::*;
use crate::capture::{AudioBlock, ColorMatrix, Frame, SampleTap, Ticks, AUDIO_CHANNELS, AUDIO_RATE};
use crate::inset::{self, Canvas, InsetFeed, InsetSpec, Want};
use crate::replay::{self, Held, Tape};
use crate::settings::LevelsMode;

mod encoder;
mod mp4;
mod picture;
mod sound;

pub use encoder::Coded;
pub use mp4::{Format, Mp4};
pub use sound::{PACKET, PRIMING};

use encoder::{Encoder, Picture};
use picture::{nv12_bytes, to_nv12, Range};
use sound::Sound;

/// What Settings says under the codecs.
pub const H264_NOTE: &str = "Plays everywhere.";
pub const HEVC_NOTE: &str = "Smaller files. Needs a recent player.";

/// How far apart a recording's keyframes are.
const KEY_SECONDS: i64 = 2;

/// Blocks of sound that wait for their picture, at most. See `Stream::hear`.
const HELD_BLOCKS: usize = 32;

/// The parameter sets in an encoded frame, still as a stream.
pub fn units_of_parameters(data: &[u8], hevc: bool) -> Vec<u8> {
    let sets = mp4::units(data).filter(|unit| matches!(mp4::kind(unit, hevc), mp4::Kind::Parameters(_)));
    sets.flat_map(|unit| [&[0, 0, 0, 1], unit].concat()).collect()
}

/// What a stream makes: a compressed frame, or a packet of sound.
pub enum Item {
    Picture(Coded),
    Sound(Vec<u8>),
}

type Sink = Arc<dyn Fn(Item) + Send + Sync>;
type Failure = Arc<Mutex<Option<String>>>;

/// What frames have to have in common to go into one stream.
type Shape = (u32, u32, ColorMatrix);

fn shape_of(frame: &Frame) -> Shape {
    (frame.info.width, frame.info.height, frame.info.matrix)
}

/// A picture and its sound on their way through the encoders, cut and
/// placed by one timeline.
struct Stream {
    encoder: Encoder,
    /// `None` without sound, or once its encoder has failed.
    sound: Option<Sound>,
    sink: Sink,
    /// Why the picture's encoder stopped, once it has.
    failure: Failure,
    shape: Shape,
    timeline: Timeline<Ticks>,
    /// The first frame's time. What comes out counts from there.
    start: Ticks,
    /// The last frame's time, and how long a frame lasts.
    last: Ticks,
    frame: Ticks,
    /// Time of the newest frame that has been here, kept or not.
    seen: f64,
    /// From when on the next frame has to be a keyframe, and how far apart they are.
    next_key: Ticks,
    key_every: Ticks,
    /// Sound that has no picture yet.
    held: VecDeque<AudioBlock>,
}

/// What a stream is to be made with.
struct Plan {
    format: Format,
    bitrate: u32,
    with_audio: bool,
    key_seconds: i64,
}

impl Plan {
    fn new(shape: Shape, fps: f64, aspect: Option<f64>, codec: Codec, quality: Quality, with_audio: bool) -> Self {
        let (width, height) = (shape.0 as usize, shape.1 as usize);
        let mut hevc = uses_hevc(codec, width, height, fps);
        if hevc && codec == Codec::Auto && !encoder::has_hevc() {
            log::info!("no HEVC encoder here, so H.264");
            hevc = false;
        }
        let format = Format {
            hevc,
            width,
            height,
            pixel_aspect: aspect.and_then(|aspect| pixel_aspect(width, height, aspect)),
            matrix: shape.2,
            frame: 1.0 / fps.clamp(1.0, 240.0),
        };
        let bitrate = bitrate(width, height, fps, hevc, quality) as u32;
        Self { format, bitrate, with_audio, key_seconds: KEY_SECONDS }
    }
}

impl Stream {
    /// Returns at once: the encoder opens while the first frames wait.
    fn open(plan: &Plan, shape: Shape, start: Ticks, sink: Sink) -> Result<Self, String> {
        let failure = Failure::default();
        let output: encoder::Output = {
            let (sink, failure) = (sink.clone(), failure.clone());
            Box::new(move |made| match made {
                Ok(frame) => sink(Item::Picture(frame)),
                Err(e) => *failure.lock() = Some(e),
            })
        };
        let sound = if plan.with_audio { Some(Sound::new()?) } else { None };
        Ok(Self {
            encoder: Encoder::open(plan.format, plan.bitrate, output)?,
            sound,
            sink,
            failure,
            shape,
            timeline: Timeline::new(start),
            start,
            last: start,
            frame: Ticks((plan.format.frame * 1e7) as i64),
            seen: start.seconds(),
            next_key: Ticks::ZERO,
            key_every: Ticks(plan.key_seconds * 10_000_000),
            held: VecDeque::with_capacity(HELD_BLOCKS + 1),
        })
    }

    fn push(&mut self, picture: Picture, pts: Ticks) {
        let time = self.timeline.place(pts).minus(self.start);
        // Half a frame of give, since timestamps wander a little.
        let key = time.0 + self.frame.0 / 2 >= self.next_key.0;
        if key {
            self.next_key = time.plus(self.key_every);
        }
        self.encoder.push(picture, time, key);
        self.last = pts;
    }

    /// Take a block of sound. It waits until a frame later than all of it
    /// has been seen: until then a pause may still turn out to begin
    /// inside it.
    fn hear(&mut self, block: AudioBlock) {
        if self.sound.is_some() {
            self.held.push_back(block);
            self.release(self.seen, HELD_BLOCKS);
        }
    }

    /// Encode the waiting sound that ends by `upto`, and any beyond `most` blocks.
    fn release(&mut self, upto: f64, most: usize) {
        while let Some(block) = self.held.front() {
            if ends(block) > upto && self.held.len() <= most {
                break;
            }
            let Some(block) = self.held.pop_front() else { break };
            let samples = block.samples.len() / AUDIO_CHANNELS;
            let mut pieces = Vec::new();
            self.timeline.pieces(block.time.seconds(), samples, f64::from(AUDIO_RATE), |piece| pieces.push(piece));
            for piece in pieces {
                let offset = Ticks(piece.first as i64 * 10_000_000 / i64::from(AUDIO_RATE));
                let cut = self.timeline.spans[piece.span].cut;
                let time = block.time.plus(offset).minus(cut).minus(self.start);
                let part = &block.samples[piece.first * AUDIO_CHANNELS..][..piece.count * AUDIO_CHANNELS];
                self.encode_sound(|sound, out| sound.add(time, part, out));
            }
        }
    }

    fn encode_sound(&mut self, work: impl FnOnce(&mut Sound, &mut dyn FnMut(Vec<u8>)) -> Result<(), String>) {
        let Some(sound) = &mut self.sound else { return };
        let sink = &self.sink;
        if let Err(e) = work(sound, &mut |packet| sink(Item::Sound(packet))) {
            // The picture is worth keeping without it.
            log::error!("{e}");
            self.sound = None;
        }
    }

    /// No more frames will come. Sound is kept up to the end of the last.
    fn end(&mut self) {
        self.timeline.pause(self.last.plus(self.frame));
        self.release(f64::INFINITY, HELD_BLOCKS);
    }

    /// Finish what is on its way through the encoders. Waits for it.
    fn close(mut self) {
        self.release(f64::INFINITY, 0);
        self.encode_sound(|sound, out| sound.finish(out));
    }
}

/// When a block of sound ends, in seconds.
fn ends(block: &AudioBlock) -> f64 {
    block.time.seconds() + (block.samples.len() / AUDIO_CHANNELS) as f64 / f64::from(AUDIO_RATE)
}

/// Why a file is not whole, and whether there is anything in it.
struct Unwritten {
    reason: String,
    empty: bool,
}

/// A recording on its way to a file.
struct Recording {
    stream: Stream,
    /// The thread that writes the file. It ends once the stream is gone.
    writer: JoinHandle<Result<(), Unwritten>>,
    path: PathBuf,
}

impl Recording {
    fn open(path: PathBuf, plan: &Plan, shape: Shape, start: Ticks) -> Result<Self, String> {
        let mut file = Mp4::create(&path, plan.format).map_err(|e| e.to_string())?;
        // Only remove a file we created, and only before writing has begun.
        let discard = |reason| {
            let _ = std::fs::remove_file(&path);
            reason
        };
        let (tx, rx) = channel::<Item>();
        let sink: Sink = Arc::new(move |item| drop(tx.send(item)));
        let stream = Stream::open(plan, shape, start, sink).map_err(discard)?;
        let failure = stream.failure.clone();
        let write = move || {
            let (mut result, mut empty) = (Ok(()), true);
            for item in rx {
                if result.is_ok() {
                    result = match item {
                        Item::Picture(frame) => {
                            empty = false;
                            file.picture(frame.time, frame.key, &frame.data)
                        }
                        Item::Sound(packet) => file.sound(&packet),
                    }
                    .map_err(|e| e.to_string());
                    if let Err(e) = &result {
                        *failure.lock() = Some(e.clone());
                    }
                }
            }
            result.and_then(|()| file.finish().map_err(|e| e.to_string())).map_err(|reason| Unwritten { reason, empty })
        };
        let writer =
            std::thread::Builder::new().name("file".into()).spawn(write).map_err(|e| discard(e.to_string()))?;
        Ok(Self { stream, writer, path })
    }

    /// True once the sound has reached the end of the last frame.
    fn caught_up(&self, heard: f64) -> bool {
        self.stream.sound.is_none() || heard >= self.stream.last.plus(self.stream.frame).seconds()
    }

    /// Finish the file. Waits for the encoder and the disk.
    fn finish(self) -> Result<PathBuf, String> {
        let failure = self.stream.failure.clone();
        self.stream.close();
        let written = self
            .writer
            .join()
            .unwrap_or_else(|_| Err(Unwritten { reason: "writing the file failed".into(), empty: false }));
        if written.as_ref().is_err_and(|e| e.empty) {
            let _ = std::fs::remove_file(&self.path);
        }
        let stopped = failure.lock().take();
        match (written, stopped) {
            (Ok(()), None) => Ok(self.path),
            (_, Some(reason)) | (Err(Unwritten { reason, .. }), None) => Err(reason),
        }
    }
}

type Done = Box<dyn FnOnce(Result<PathBuf, String>) + Send>;

enum State {
    Idle,
    /// Waiting for the frame to begin with.
    Armed {
        path: PathBuf,
        options: Options,
    },
    Writing(Recording),
    /// Stopped, and waiting for the last of the sound.
    Draining(Recording),
}

/// The replay buffer while it runs.
pub(super) struct Buffer {
    stream: Stream,
    tape: Arc<Tape>,
}

/// A replay buffer's tape starting or stopping, as the UI is told of it.
enum TapeNews {
    Opened(Arc<Tape>),
    Closed(Arc<Tape>),
}

/// The running buffer's tape as the UI last heard, and its news since.
struct ShownTape {
    news: Receiver<TapeNews>,
    tape: Option<Arc<Tape>>,
}

pub struct Recorder {
    /// Frames the current recording has been given, and has been too busy for.
    pub written: AtomicU32,
    pub skipped: AtomicU32,
    state: Mutex<State>,
    started: Mutex<Option<Stopwatch>>,
    want_paused: AtomicBool,
    levels: Mutex<LevelsMode>,
    inset: Mutex<Option<InsetSpec>>,
    feed: Arc<InsetFeed>,
    mic: Mutex<Option<MicSource>>,
    failure: Mutex<Option<String>>,
    /// Stopped recordings not yet whole on disk.
    finishing: AtomicUsize,
    /// Streams being shut down on threads of their own.
    closing: Arc<AtomicUsize>,
    /// When the newest sound ended, in seconds on the capture clock.
    heard: Mutex<f64>,
    /// Buffers for prepared frames. Only the capture's thread takes this.
    pictures: Mutex<picture::Pool>,
    pub(super) replay: Mutex<Replay>,
    /// The running buffer's tape again, for the UI. The capture's thread
    /// only sends news of it and never takes `replay_tape`, so it cannot
    /// wait there on the UI.
    replay_news: Sender<TapeNews>,
    replay_tape: Mutex<ShownTape>,
    /// The same counts for the replay buffer.
    pub replay_frames: AtomicU32,
    pub replay_skipped: AtomicU32,
    /// Frames the buffer left to a recording whose encoder was behind.
    pub replay_yielded: AtomicU32,
    pub(super) replay_failure: Mutex<Option<String>>,
    pub(super) replay_saving: Arc<AtomicBool>,
}

impl Recorder {
    /// Do what waits for an encoder on another thread. Counted, because the
    /// program must not end while an encoder is still being shut down.
    fn later(&self, work: impl FnOnce() + Send + 'static) {
        self.closing.fetch_add(1, Ordering::SeqCst);
        let closing = self.closing.clone();
        std::thread::spawn(move || {
            work();
            closing.fetch_sub(1, Ordering::SeqCst);
        });
    }

    /// Take the replay buffer down. Every buffer that leaves `replay`
    /// comes through here.
    fn close_later(&self, buffer: Option<Buffer>) {
        if let Some(buffer) = buffer {
            let _ = self.replay_news.send(TapeNews::Closed(buffer.tape.clone()));
            self.later(move || {
                buffer.stream.close();
                buffer.tape.close();
            });
        }
    }

    pub fn new() -> Arc<Self> {
        let (replay_news, news) = channel();
        let recorder = Arc::new(Self {
            written: AtomicU32::new(0),
            skipped: AtomicU32::new(0),
            state: Mutex::new(State::Idle),
            started: Mutex::new(None),
            want_paused: AtomicBool::new(false),
            levels: Mutex::new(LevelsMode::Auto),
            inset: Mutex::new(None),
            feed: Arc::default(),
            mic: Mutex::new(None),
            failure: Mutex::new(None),
            finishing: AtomicUsize::new(0),
            closing: Arc::default(),
            heard: Mutex::new(0.0),
            pictures: Mutex::default(),
            replay: Mutex::default(),
            replay_news,
            replay_tape: Mutex::new(ShownTape { news, tape: None }),
            replay_frames: AtomicU32::new(0),
            replay_skipped: AtomicU32::new(0),
            replay_yielded: AtomicU32::new(0),
            replay_failure: Mutex::new(None),
            replay_saving: Arc::default(),
        });
        // Asked once, now, so that the first frame of a recording does not wait for the answer.
        recorder.later(|| {
            let _ = encoder::has_hevc();
        });
        recorder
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

    /// The microphone to mix over the capture's sound, or `None` to stop
    /// mixing one. A recording started with a microphone sets its own.
    pub fn set_mic(&self, mic: Option<MicSource>) {
        *self.mic.lock() = mic;
    }

    /// Turn the replay buffer on with these options, or off with `None`.
    /// It starts on the next frame. Turning it off, or changing anything
    /// but the length, drops what it held.
    pub fn set_replay(&self, want: Option<ReplayOptions>) {
        let dropped = {
            let mut replay = self.replay.lock();
            if replay.want == want {
                return;
            }
            let same_stream = matches!((&replay.want, &want), (Some(a), Some(b)) if a.same_stream(b));
            replay.want = want;
            replay.broken = false;
            if same_stream {
                if let (Some(buffer), Some(want)) = (&replay.buffer, &replay.want) {
                    buffer.tape.set_keep(want.seconds);
                }
                None
            } else {
                replay.buffer.take()
            }
        };
        self.close_later(dropped);
    }

    /// How much the replay buffer holds, while it runs.
    pub fn replay_held(&self) -> Option<Held> {
        let tape = {
            let mut shown = self.replay_tape.lock();
            while let Ok(news) = shown.news.try_recv() {
                match news {
                    TapeNews::Opened(tape) => shown.tape = Some(tape),
                    // A buffer can be closed after the next one opened.
                    TapeNews::Closed(tape) => {
                        if shown.tape.as_ref().is_some_and(|shown| Arc::ptr_eq(shown, &tape)) {
                            shown.tape = None;
                        }
                    }
                }
            }
            shown.tape.clone()
        };
        tape.map(|tape| tape.held())
    }

    /// True until the replay save and its completion callback have finished.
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
            (buffer.tape.clone(), buffer.stream.seen, buffer.stream.frame.seconds(), want.seconds)
        };
        if upto - tape.oldest() < 1.0 {
            return Err("Less than a second of replay so far");
        }
        let last = f64::from(last.unwrap_or(keep).min(keep));
        self.write_replay(path, move |path| replay::save(&tape, upto, last, frame, path), done)
    }

    /// The tap to put on the webcam's capture, which supplies the inset.
    pub fn inset_feed(&self) -> Arc<InsetFeed> {
        self.feed.clone()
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
            *state = State::Armed { path, options };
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
    ///
    /// Capture audio reaches us a little after the picture it belongs to, so
    /// the picture stops here and the sound is given a moment to catch up to
    /// the last frame before the file is closed.
    pub fn stop(self: &Arc<Self>, done: impl FnOnce(Result<PathBuf, String>) + Send + 'static) {
        *self.started.lock() = None;
        self.forget_inset();
        let mut state = self.state.lock();
        match std::mem::replace(&mut *state, State::Idle) {
            State::Idle => {}
            State::Armed { .. } => done(Err("No frames arrived".into())),
            draining @ State::Draining(_) => *state = draining,
            State::Writing(mut recording) => {
                recording.stream.end();
                self.finishing.fetch_add(1, Ordering::SeqCst);
                *state = State::Draining(recording);
                let (this, done) = (self.clone(), Box::new(done) as Done);
                std::thread::spawn(move || this.finish_draining(done));
            }
        }
    }

    /// Wait for the sound of a stopped recording, then close its file.
    fn finish_draining(&self, done: Done) {
        let deadline = Instant::now() + AUDIO_CATCH_UP;
        let recording = loop {
            let mut state = self.state.lock();
            match &*state {
                State::Draining(recording) if !recording.caught_up(*self.heard.lock()) && Instant::now() < deadline => {
                }
                State::Draining(_) => break std::mem::replace(&mut *state, State::Idle),
                _ => break State::Idle,
            }
            drop(state);
            std::thread::sleep(Duration::from_millis(5));
        };
        let result = match recording {
            State::Draining(recording) => recording.finish(),
            _ => Err("The recording was lost".into()),
        };
        self.finishing.fetch_sub(1, Ordering::SeqCst);
        done(result);
    }

    /// True while a stopped recording is still being written out.
    pub fn busy(&self) -> bool {
        self.finishing.load(Ordering::SeqCst) > 0
    }

    /// Block until every stopped recording and saved replay is playable on disk, or `limit`
    /// passes. For quitting: a file abandoned mid-finish will not open.
    pub fn wait_until_finished(&self, limit: Duration) {
        let deadline = Instant::now() + limit;
        while (self.busy() || self.replay_saving()) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        // The replay buffer goes too: ending the program under a running encoder can crash in its driver.
        self.set_replay(None);
        while self.closing.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Time recorded so far, while recording. Pauses are not counted.
    pub fn elapsed(&self) -> Option<Duration> {
        self.started.lock().as_ref().map(Stopwatch::elapsed)
    }

    /// Why a recording stopped on its own: the file would not open, or a
    /// write failed underneath it.
    pub fn take_failure(&self) -> Option<String> {
        if let Some(reason) = self.failure.lock().take() {
            return Some(reason);
        }
        let mut state = self.state.lock();
        let State::Writing(recording) = &*state else {
            return None;
        };
        let reason = recording.stream.failure.lock().clone()?;
        if let State::Writing(recording) = std::mem::replace(&mut *state, State::Idle) {
            // What reached the disk before this may still make a file that plays.
            self.later(move || drop(recording.finish()));
        }
        *self.started.lock() = None;
        self.forget_inset();
        Some(reason)
    }

    /// Stop the webcam's side from drawing insets, unless the replay buffer
    /// still takes them.
    fn forget_inset(&self) {
        if self.replay.lock().buffer.is_none() {
            self.feed.request(None);
        }
    }

    /// Open the file of a recording that was waiting for its first frame.
    fn open_recording(&self, state: &mut State, frame: &Frame) {
        if !matches!(state, State::Armed { .. }) {
            return;
        }
        let State::Armed { path, options } = std::mem::replace(state, State::Idle) else {
            return;
        };
        let shape = shape_of(frame);
        let Options { with_audio, fps, display_aspect, codec, quality, .. } = options;
        let plan = Plan::new(shape, fps, display_aspect, codec, quality, with_audio);
        match Recording::open(path, &plan, shape, frame.time) {
            Ok(recording) => {
                log::info!("recording opened at {:.4} s on the capture clock", frame.time.seconds());
                *state = State::Writing(recording);
            }
            Err(e) => {
                log::error!("recording: {e}");
                *self.started.lock() = None;
                *self.failure.lock() = Some(e);
            }
        }
    }

    /// Start the replay buffer when it is wanted and not running, start it
    /// again when the frames change shape, and stop it when it has failed.
    fn open_replay(&self, replay: &mut Replay, frame: &Frame) {
        let shape = shape_of(frame);
        if replay.buffer.as_ref().is_some_and(|buffer| buffer.stream.shape != shape) {
            self.close_later(replay.buffer.take());
        }
        let failed = replay.buffer.as_ref().and_then(|buffer| buffer.stream.failure.lock().take());
        if let Some(reason) = failed {
            self.lose_replay(replay, reason);
        }
        if replay.buffer.is_some() || replay.broken {
            return;
        }
        let Some(want) = &replay.want else {
            return;
        };
        let mut plan = Plan::new(shape, want.fps, want.display_aspect, want.codec, want.quality, want.with_audio);
        plan.key_seconds = replay::FRAGMENT_SECONDS;
        let tape = Tape::new(plan.format, frame.time, want.seconds);
        let sink: Sink = {
            let tape = tape.clone();
            Arc::new(move |item| tape.take(item))
        };
        match Stream::open(&plan, shape, frame.time, sink) {
            Ok(stream) => {
                self.replay_frames.store(0, Ordering::Relaxed);
                self.replay_skipped.store(0, Ordering::Relaxed);
                self.replay_yielded.store(0, Ordering::Relaxed);
                let _ = self.replay_news.send(TapeNews::Opened(tape.clone()));
                replay.buffer = Some(Buffer { stream, tape });
            }
            Err(e) => self.lose_replay(replay, e),
        }
    }

    fn lose_replay(&self, replay: &mut Replay, reason: String) {
        log::error!("replay buffer: {reason}");
        self.close_later(replay.buffer.take());
        replay.broken = true;
        *self.replay_failure.lock() = Some(reason);
    }

    /// Make a frame ready for the encoders, with the webcam inset drawn in
    /// when there is one. The frame itself is left as it is.
    fn prepare(&self, frame: &Frame) -> Result<Picture, String> {
        let (width, height) = (frame.info.width as usize, frame.info.height as usize);
        let range = match *self.levels.lock() {
            _ if frame.info.full_range => Range::FromFull,
            LevelsMode::Expanded => Range::Expand,
            LevelsMode::Standard | LevelsMode::Auto => Range::Same,
        };
        let inset = self.inset_for(width, height, frame.info.matrix);
        let mut drawn = false;
        let picture = self.pictures.lock().picture(nv12_bytes(width, height), |out| {
            drawn = to_nv12(frame, range, out);
            if let Some((image, x, y)) = &inset {
                let (luma, chroma) = out.split_at_mut(width * height);
                let mut canvas = Canvas {
                    w: width,
                    h: height,
                    kind: crate::capture::PixelLayout::Nv12,
                    planes: [luma, chroma],
                    stride: [width, width],
                };
                inset::stamp(&mut canvas, image, *x, *y);
            }
        });
        if !drawn {
            return Err("This picture format cannot be recorded".into());
        }
        picture.map_err(|e| e.message())
    }

    /// The webcam's newest picture at the size the file needs, and where it goes.
    fn inset_for(
        &self,
        width: usize,
        height: usize,
        matrix: ColorMatrix,
    ) -> Option<(Arc<inset::InsetImage>, usize, usize)> {
        let placed = (*self.inset.lock()).and_then(|spec| Some((spec, inset::pixel_box(spec.rect, width, height)?)));
        let Some((spec, (x, y, w, h))) = placed else {
            self.feed.request(None);
            return None;
        };
        self.feed.request(Some(Want {
            w,
            h,
            aspect: spec.aspect,
            mirror: spec.mirror,
            zoom: spec.zoom,
            pan: spec.pan,
            round: spec.round,
            matrix,
            full_range: false,
        }));
        Some((self.feed.latest()?, x, y))
    }

    /// Whether the recording takes this frame. Pauses begin and end here,
    /// on a frame, so that the sound can be cut at the same two instants.
    fn wants(&self, stream: &mut Stream, frame: &Frame) -> bool {
        stream.seen = frame.time.seconds();
        let paused = self.want_paused.load(Ordering::Relaxed);
        if paused && !stream.timeline.paused() {
            stream.timeline.pause(frame.time);
        } else if !paused && stream.timeline.paused() {
            // Not inside the log call, which leaves its arguments alone when nobody listens.
            let left_out = stream.timeline.resume(frame.time);
            log::info!("recording resumed, {left_out:.4} s left out");
        }
        if paused {
            return false;
        }
        // An encoder that is behind skips the frame, before it is paid for.
        if stream.shape != shape_of(frame) {
            // Nothing after this can go in, so the file ends here. It keeps what it has.
            stream.failure.lock().get_or_insert_with(|| "the resolution changed".into());
            return false;
        }
        let taken = stream.encoder.ready();
        if !taken {
            self.skipped.fetch_add(1, Ordering::Relaxed);
        }
        taken
    }
}

impl SampleTap for Recorder {
    fn video(&self, frame: &Frame) {
        // The locks are not held while the frame is made ready: the UI asks
        // for the recorder's state every frame it draws.
        let (to_file, strained) = {
            let mut state = self.state.lock();
            self.open_recording(&mut state, frame);
            match &mut *state {
                // Hardware that cannot carry both gives the recording what it has.
                State::Writing(recording) => {
                    (self.wants(&mut recording.stream, frame), recording.stream.encoder.behind())
                }
                _ => (false, false),
            }
        };
        let to_replay = {
            let mut replay = self.replay.lock();
            self.open_replay(&mut replay, frame);
            replay.buffer.as_mut().is_some_and(|buffer| {
                buffer.stream.seen = frame.time.seconds();
                if strained {
                    self.replay_yielded.fetch_add(1, Ordering::Relaxed);
                    return false;
                }
                let ready = buffer.stream.encoder.ready();
                if !ready {
                    self.replay_skipped.fetch_add(1, Ordering::Relaxed);
                }
                ready
            })
        };
        if !to_file && !to_replay {
            return;
        }
        // Made once, for both.
        let picture = match self.prepare(frame) {
            Ok(picture) => picture,
            Err(e) => {
                if let (true, State::Writing(recording)) = (to_file, &*self.state.lock()) {
                    *recording.stream.failure.lock() = Some(e.clone());
                }
                if let (true, Some(buffer)) = (to_replay, &self.replay.lock().buffer) {
                    *buffer.stream.failure.lock() = Some(e);
                }
                return;
            }
        };
        // Each may have been stopped in the meantime.
        if let (true, State::Writing(recording)) = (to_file, &mut *self.state.lock()) {
            recording.stream.push(picture.clone(), frame.time);
            self.written.fetch_add(1, Ordering::Relaxed);
        }
        if let (true, Some(buffer)) = (to_replay, &mut self.replay.lock().buffer) {
            if buffer.stream.shape == shape_of(frame) {
                buffer.stream.push(picture, frame.time);
                self.replay_frames.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn audio(&self, mut block: AudioBlock) {
        let mut state = self.state.lock();
        let mut replay = self.replay.lock();
        *self.heard.lock() = ends(&block);
        let recording = match &mut *state {
            State::Writing(recording) | State::Draining(recording) => Some(&mut recording.stream),
            State::Idle | State::Armed { .. } => None,
        }
        .filter(|stream| stream.sound.is_some());
        let buffer = replay.buffer.as_mut().map(|buffer| &mut buffer.stream).filter(|stream| stream.sound.is_some());
        if recording.is_none() && buffer.is_none() {
            return;
        }
        // Mixed once, for whichever of the two keeps the block, and on
        // arrival, paused or not, so the microphone keeps its place against
        // the capture's sound.
        if let Some(mic) = &mut *self.mic.lock() {
            mic.mix_into(&mut block.samples, AUDIO_CHANNELS, f64::from(AUDIO_RATE));
        }
        if let Some(stream) = buffer {
            stream.hear(AudioBlock { time: block.time, samples: block.samples.clone() });
        }
        if let Some(stream) = recording {
            stream.hear(block);
        }
    }
}

#[cfg(test)]
mod tests;
