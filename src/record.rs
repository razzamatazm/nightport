//! Recording to MP4 (H.264 + AAC) with the hardware encoder.
//!
//! The recorder sits on the capture queue and appends the session's own
//! sample buffers, so the file carries the device's frames and timestamps
//! with no trip through the screen. Audio comes from the same session and
//! shares its clock, which keeps sound and picture locked.
//!
//! A pause leaves a stretch of that clock out of the file. Both tracks are
//! cut at the same two instants (the first frame not written and the first
//! frame written again) and everything after is moved earlier by the length
//! of the cut, so the file plays straight through with the tracks still
//! locked. See `Timeline`.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{msg_send, AllocAnyThread};
use objc2_av_foundation::{
    AVAssetWriter, AVAssetWriterInput, AVAssetWriterInputPixelBufferAdaptor, AVAssetWriterStatus, AVFileTypeMPEG4,
    AVFileTypeProfileMPEG4AppleHLS, AVMediaTypeAudio, AVMediaTypeVideo, AVVideoAllowFrameReorderingKey,
    AVVideoAverageBitRateKey, AVVideoCodecKey, AVVideoCodecTypeH264, AVVideoCodecTypeHEVC, AVVideoColorPrimariesKey,
    AVVideoColorPrimaries_ITU_R_709_2, AVVideoColorPrimaries_SMPTE_C, AVVideoColorPropertiesKey,
    AVVideoCompressionPropertiesKey, AVVideoExpectedSourceFrameRateKey, AVVideoHeightKey,
    AVVideoMaxKeyFrameIntervalDurationKey, AVVideoPixelAspectRatioHorizontalSpacingKey, AVVideoPixelAspectRatioKey,
    AVVideoPixelAspectRatioVerticalSpacingKey, AVVideoProfileLevelH264HighAutoLevel, AVVideoProfileLevelKey,
    AVVideoTransferFunctionKey, AVVideoTransferFunction_ITU_R_709_2, AVVideoWidthKey, AVVideoYCbCrMatrixKey,
    AVVideoYCbCrMatrix_ITU_R_601_4, AVVideoYCbCrMatrix_ITU_R_709_2,
};
use objc2_avf_audio::{AVEncoderBitRateKey, AVFormatIDKey, AVNumberOfChannelsKey, AVSampleRateKey};
use objc2_core_audio_types::{
    kAudioFormatFlagIsBigEndian, kAudioFormatFlagIsFloat, kAudioFormatFlagIsNonInterleaved, kAudioFormatLinearPCM,
    kAudioFormatMPEG4AAC,
};
use objc2_core_foundation::{CFRange, CFRetained};
use objc2_core_media::{CMAudioFormatDescriptionGetStreamBasicDescription, CMSampleBuffer, CMSampleTimingInfo, CMTime};
use objc2_core_video::{
    kCVPixelBufferHeightKey, kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferWidthKey, CVPixelBuffer,
    CVPixelBufferGetBaseAddress, CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRow,
    CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferGetHeight, CVPixelBufferGetHeightOfPlane,
    CVPixelBufferGetPixelFormatType, CVPixelBufferGetWidth, CVPixelBufferPool,
};
use objc2_foundation::{NSDictionary, NSNumber, NSString, NSURL};
use parking_lot::Mutex;

use crate::audio::MicSource;
use crate::capture::{ColorMatrix, Locked, PixelLayout, SampleTap};
use crate::inset::{self, InsetFeed, InsetSpec, Want};
use crate::replay::{self, Held, Ring, Sink};
use crate::settings::{Codec, LevelsMode, Quality};

// The content type the replay buffer's writer is made from lives in this framework.
#[link(name = "UniformTypeIdentifiers", kind = "framework")]
extern "C" {}

struct Writer {
    writer: Retained<AVAssetWriter>,
    video: Retained<AVAssetWriterInput>,
    /// Frames go in through the adaptor, which also lends out buffers for
    /// the frames that need the inset drawn on a copy.
    adaptor: Retained<AVAssetWriterInputPixelBufferAdaptor>,
    audio: Option<Retained<AVAssetWriterInput>>,
    start: CMTime,
    /// Time of the newest picture written, in seconds on the capture clock.
    last_video: f64,
    /// Which stretches of the capture clock are in the file.
    timeline: Timeline,
    /// Time of the newest picture seen, written or not.
    seen_video: f64,
    /// Sound waiting for the picture to pass it. See `hold`.
    held: VecDeque<CFRetained<CMSampleBuffer>>,
    /// The file, or empty for the replay buffer's writer.
    path: PathBuf,
    /// Where the replay buffer's writer sends its output. The writer holds
    /// it weakly, so it is kept here.
    _sink: Option<Retained<Sink>>,
}

/// Where a writer's output goes.
enum Output {
    File(PathBuf),
    /// To memory a second at a time, for the replay buffer. The time is
    /// where the seconds are counted from: that of a frame no later than
    /// the first one written.
    Memory(Retained<Sink>, CMTime),
}

/// One stretch of a recording between pauses.
#[derive(Clone, Copy)]
struct Span {
    /// Where it begins and ends on the capture clock, in seconds. The end
    /// is infinite until a pause sets it.
    from: f64,
    to: f64,
    /// Paused time before it: how much earlier its samples sit in the file.
    cut: CMTime,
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
struct Timeline {
    spans: Vec<Span>,
    /// Time of the first frame left out, while paused.
    paused_at: Option<CMTime>,
}

/// Part of a block of sound that belongs in the file.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Piece {
    first: usize,
    count: usize,
    /// Index of the span it falls in.
    span: usize,
}

impl Timeline {
    fn new(start: CMTime) -> Self {
        // Room for a few pauses up front, so the capture queue rarely allocates for one.
        let mut spans = Vec::with_capacity(16);
        // SAFETY: reading a plain time value and a constant the framework never changes.
        let (from, cut) = unsafe { (start.seconds(), objc2_core_media::kCMTimeZero) };
        spans.push(Span { from, to: f64::INFINITY, cut });
        Self { spans, paused_at: None }
    }

    fn last(&self) -> Span {
        self.spans[self.spans.len() - 1]
    }

    fn paused(&self) -> bool {
        self.paused_at.is_some()
    }

    /// Stop keeping at `at`, the time of the first frame left out.
    fn pause(&mut self, at: CMTime) {
        if self.paused_at.is_none() {
            let last = self.spans.len() - 1;
            // SAFETY: reading a plain time value.
            self.spans[last].to = unsafe { at.seconds() };
            self.paused_at = Some(at);
        }
    }

    /// Keep again from `at`, the time of the first frame written after the
    /// pause. Returns how much was left out, in seconds.
    fn resume(&mut self, at: CMTime) -> f64 {
        let Some(paused_at) = self.paused_at.take() else {
            return 0.0;
        };
        // SAFETY: arithmetic on plain time values from one clock.
        let (from, left_out) = unsafe { (at.seconds(), at.subtract(paused_at)) };
        // SAFETY: as above.
        let cut = unsafe { self.last().cut.add(left_out) };
        self.spans.push(Span { from, to: f64::INFINITY, cut });
        // SAFETY: reading a plain time value.
        unsafe { left_out.seconds() }
    }

    /// Pause or resume at `at`, the time of the frame in hand, if `paused`
    /// is not how things stand. Returns how much a resume left out, in
    /// seconds.
    ///
    /// The frame path asks this of every frame. It once ended a pause from
    /// inside the arguments of a log line, which are left alone unless
    /// somebody is listening: with the log quiet no pause ever ended.
    fn follow(&mut self, paused: bool, at: CMTime) -> Option<f64> {
        match (paused, self.paused()) {
            (true, false) => {
                self.pause(at);
                None
            }
            (false, true) => Some(self.resume(at)),
            _ => None,
        }
    }

    /// Where a frame taken at `pts` goes in the file.
    fn place(&self, pts: CMTime) -> CMTime {
        let cut = self.last().cut;
        if cut.value == 0 {
            return pts;
        }
        // SAFETY: arithmetic on plain time values from one clock.
        unsafe { pts.subtract(cut) }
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

// SAFETY: the writer has one user at a time. While recording it sits behind
// the recorder's mutex; `stop` takes it out of there before finishing it, and
// from then on the completion handler is its only owner.
unsafe impl Send for Writer {}

enum State {
    Idle,
    /// Waiting for the first frames, which say what the file must hold.
    Armed {
        path: PathBuf,
        options: Options,
        since: Instant,
    },
    Writing(Writer),
    /// Stopped: no more picture, sound still arriving for the last frames.
    Draining {
        writer: Writer,
        deadline: Instant,
        done: Done,
    },
}

type Done = Box<dyn FnOnce(Result<PathBuf, String>) + Send>;

/// How long a stopped recording waits for its sound to reach the last frame.
const AUDIO_CATCH_UP: Duration = Duration::from_millis(1200);

/// Close the file and report how it went.
fn finish(mut w: Writer, done: Done, finishing: Arc<std::sync::atomic::AtomicU32>) {
    // No more frames will come, so nothing queued has a pause still to wait for.
    w.release(f64::INFINITY, HELD_BLOCKS);
    // SAFETY: the caller took the writer out of the recorder's state, so nothing else can reach it.
    unsafe {
        if let Some(a) = &w.audio {
            a.markAsFinished();
        }
        let writer = w.writer.clone();
        let done = Mutex::new(Some(done));
        let holder = Mutex::new(Some(w));
        let block = RcBlock::new(move || {
            let (Some(w), Some(done)) = (holder.lock().take(), done.lock().take()) else {
                return;
            };
            finishing.fetch_sub(1, Ordering::SeqCst);
            if w.writer.status() == AVAssetWriterStatus::Completed {
                done(Ok(w.path.clone()));
            } else {
                done(Err(w
                    .writer
                    .error()
                    .map(|e| e.localizedDescription().to_string())
                    .unwrap_or_else(|| "Encoder stopped".into())));
            }
        });
        writer.finishWritingWithCompletionHandler(&block);
    }
}

/// `count` samples of a block of sound from `first`, as a buffer of their own.
pub(crate) fn slice(sample: &CMSampleBuffer, first: usize, count: usize) -> Option<CFRetained<CMSampleBuffer>> {
    let range = CFRange { location: first as isize, length: count as isize };
    let mut out: *mut CMSampleBuffer = std::ptr::null_mut();
    // SAFETY: `out` is a valid place for the result and the range lies inside the buffer.
    let status = unsafe { CMSampleBuffer::copy_sample_buffer_for_range(None, sample, range, NonNull::from(&mut out)) };
    if status != 0 {
        log::warn!("could not cut a block of sound: {status}");
    }
    // SAFETY: on success the call handed back an owned reference, which `CFRetained` takes over.
    Some(unsafe { CFRetained::from_raw(NonNull::new(out).filter(|_| status == 0)?) })
}

/// The same sound, `cut` earlier. The samples themselves are shared.
pub(crate) fn moved_earlier(sample: &CMSampleBuffer, cut: CMTime) -> Option<CFRetained<CMSampleBuffer>> {
    // SAFETY: reading a constant the framework never changes.
    let invalid = unsafe { objc2_core_media::kCMTimeInvalid };
    let mut timing = CMSampleTimingInfo { duration: invalid, presentationTimeStamp: invalid, decodeTimeStamp: invalid };
    let mut out: *mut CMSampleBuffer = std::ptr::null_mut();
    // SAFETY: `timing` and `out` are valid places for the results; uncompressed sound has one timing
    // entry for the whole buffer. On success the copy is an owned reference, which `CFRetained` takes over.
    unsafe {
        if sample.sample_timing_info(0, NonNull::from(&mut timing)) != 0 {
            return None;
        }
        timing.presentationTimeStamp = timing.presentationTimeStamp.subtract(cut);
        let status = CMSampleBuffer::create_copy_with_new_timing(None, sample, 1, &timing, NonNull::from(&mut out));
        Some(CFRetained::from_raw(NonNull::new(out).filter(|_| status == 0)?))
    }
}

/// How many blocks of sound wait for the picture at most: over half a
/// second of them, where a few is usual.
const HELD_BLOCKS: usize = 64;

/// When a block of sound starts and ends on the capture clock, in seconds.
fn span_of(sample: &CMSampleBuffer) -> (f64, f64) {
    // SAFETY: plain accessors on a live sample buffer.
    let (starts, length) = unsafe { (sample.presentation_time_stamp().seconds(), sample.duration().seconds()) };
    (starts, starts + length)
}

impl Writer {
    /// True if this block of sound is one the file could keep any of: the
    /// file has sound, and the block does not end before the first picture.
    fn wants(&self, sample: &CMSampleBuffer) -> bool {
        self.audio.is_some() && span_of(sample).1 > self.timeline.spans[0].from
    }

    /// Take in a block of capture sound and queue it. Returns the time the
    /// block ends at, or `None` when the file has no sound.
    ///
    /// Nothing is written yet. Sound and picture for the same moment arrive
    /// in either order, and a pause is only placed once its frame arrives,
    /// so a block waits in `held` until the picture has passed it. Only
    /// then is it certain which of its samples the file keeps.
    fn hold(&mut self, sample: &CMSampleBuffer) -> Option<f64> {
        self.audio.as_ref()?;
        let (_, ends) = span_of(sample);
        // Sound from before the first picture never reaches the file.
        if ends <= self.timeline.spans[0].from {
            return Some(ends);
        }
        if self.held.len() >= HELD_BLOCKS {
            // The picture has stalled. Place the oldest block as things stand.
            self.release(f64::INFINITY, 1);
        }
        // SAFETY: the reference is live, and retaining it keeps it so for as long as it is queued.
        self.held.push_back(unsafe { CFRetained::retain(NonNull::from(sample)) });
        Some(ends)
    }

    /// Write out queued sound that ends at or before `until`, at most `limit` blocks.
    fn release(&mut self, until: f64, limit: usize) {
        for _ in 0..limit {
            if !self.held.front().is_some_and(|block| span_of(block).1 <= until) {
                return;
            }
            if let Some(block) = self.held.pop_front() {
                self.append_audio(&block);
            }
        }
    }

    /// Append the parts of a block of sound that the recording keeps, each
    /// moved earlier by the pauses before it.
    fn append_audio(&self, sample: &CMSampleBuffer) {
        let Some(input) = self.audio.as_ref() else {
            return;
        };
        let (starts, ends) = span_of(sample);
        // SAFETY: a plain accessor on a live sample buffer.
        let samples = unsafe { sample.num_samples() };
        if samples <= 0 || ends <= starts {
            return;
        }
        let (samples, rate) = (samples as usize, samples as f64 / (ends - starts));
        self.timeline.pieces(starts, samples, rate, |piece| {
            let cut = self.timeline.spans[piece.span].cut;
            let whole = piece.count == samples;
            // SAFETY: a readiness read and an append on a live writer input, on the only queue that
            // writes audio. Each buffer appended is alive for the call.
            unsafe {
                if !input.isReadyForMoreMediaData() {
                    return;
                }
                // Until the first pause this is every block but the first: appended as it came.
                if whole && cut.value == 0 {
                    input.appendSampleBuffer(sample);
                    return;
                }
                let part = if whole { None } else { slice(sample, piece.first, piece.count) };
                if !whole && part.is_none() {
                    return;
                }
                let part = part.as_deref().unwrap_or(sample);
                if !whole {
                    // The edges of a pause, and the first block of the file.
                    let from = part.presentation_time_stamp().subtract(cut).subtract(self.start).seconds();
                    log::debug!(
                        "sound cut: {} samples kept, {from:.5} to {:.5} s",
                        piece.count,
                        from + piece.count as f64 / rate
                    );
                }
                if cut.value == 0 {
                    input.appendSampleBuffer(part);
                } else if let Some(moved) = moved_earlier(part, cut) {
                    input.appendSampleBuffer(&moved);
                }
            }
        });
    }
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

/// The replay buffer while it runs: a writer that encodes to memory, and
/// the ring its output lands in.
struct Buffer {
    writer: Writer,
    ring: Arc<Ring>,
    /// Width, height and pixel format of the frames it was opened for.
    size: (usize, usize, u32),
}

impl Drop for Buffer {
    fn drop(&mut self) {
        self.ring.close();
        // SAFETY: a live writer with no other user: the buffer owned it.
        unsafe { self.writer.writer.cancelWriting() };
    }
}

/// Shut a buffer's encoder down on a thread of its own. Cancelling a
/// writer waits for the writer's own threads, which has been seen to take
/// its time, and neither the capture queue nor the window can wait.
fn close_later(buffer: Option<Buffer>) {
    if let Some(buffer) = buffer {
        if let Err(e) = std::thread::Builder::new().name("replay-close".into()).spawn(move || drop(buffer)) {
            log::warn!("replay buffer: {e}");
        }
    }
}

/// While a recording is being written, the replay buffer takes one frame
/// in this many. Measured on an M2 Pro, whose one encoder carries a
/// recording and a second stream of every frame up to 1080p60, of every
/// second frame at 1440p60 and 1080p120, and of every third at 1440p120
/// and 4K60. One step more than that and the recording skips frames.
fn replay_share(w: usize, h: usize, fps: f64) -> u32 {
    match (w * h) as f64 * fps {
        rate if rate > 300e6 => 3,
        rate if rate > 150e6 => 2,
        _ => 1,
    }
}

/// About how many bytes a full replay buffer of `seconds` holds at most:
/// the video bitrate over its length and the few fragments kept beyond
/// it, with the sound. A still picture takes far less.
pub fn replay_bytes(w: usize, h: usize, fps: f64, codec: Codec, quality: Quality, seconds: u32) -> f64 {
    let hevc = match codec {
        Codec::Auto => needs_hevc(w, h, fps),
        Codec::H264 => false,
        Codec::Hevc => true,
    };
    let bits = f64::from(bitrate(w, h, fps, hevc, quality)) + 192_000.0;
    bits / 8.0 * (f64::from(seconds) + 3.0)
}

/// A buffer whose encoder is being opened on a thread of its own, and the
/// frame size it is for. Opening takes a few hundred milliseconds the
/// first time, which the capture queue cannot spare.
type Opening = (Arc<Mutex<Option<Result<Buffer, String>>>>, (usize, usize, u32));

struct Replay {
    want: Option<ReplayOptions>,
    /// When `want` was last set, for the wait on the sound's format.
    since: Instant,
    opening: Option<Opening>,
    buffer: Option<Buffer>,
    /// Counts frames while a recording runs, for `replay_share`.
    turn: u32,
    /// The encoder would not open or stopped. Not tried again until the
    /// options change.
    broken: bool,
}

/// Wall-clock time a recording has run, less its pauses. For the timer on
/// screen; the file is timed by the capture clock.
struct Stopwatch {
    since: Instant,
    paused: Duration,
    paused_at: Option<Instant>,
}

pub struct Recorder {
    /// Frames written and frames the encoder was too busy to take.
    pub written: std::sync::atomic::AtomicU32,
    pub skipped: std::sync::atomic::AtomicU32,
    state: Mutex<State>,
    started: Mutex<Option<Stopwatch>>,
    /// Asked to pause. Takes effect on the next frame, which is where the
    /// file is cut.
    want_paused: AtomicBool,
    levels: Mutex<LevelsMode>,
    inset: Mutex<Option<InsetSpec>>,
    feed: Arc<InsetFeed>,
    /// Microphone mixed over the capture's sound, for as long as anything
    /// is being written. See `mix`.
    mic: Mutex<Option<MicSource>>,
    /// Why the last recording ended on its own, until the UI collects it.
    failure: Mutex<Option<String>>,
    /// Files still being finished after `stop`.
    finishing: Arc<std::sync::atomic::AtomicU32>,
    /// Sample rate and channel count of the capture's sound, learned while
    /// idle so a recording never has to wait to find out.
    audio_format: Mutex<Option<(f64, u32)>>,
    /// Frame size the encoder was last warmed up for.
    warmed: Mutex<Option<(usize, usize)>>,
    /// The replay buffer. Taken after `state`, never before it.
    replay: Mutex<Replay>,
    /// The running buffer's ring again, where the UI reads it without
    /// waiting on the capture queue.
    replay_ring: Mutex<Option<Arc<Ring>>>,
    /// Frames the replay buffer took, frames its encoder was too busy
    /// for, and frames it left to a recording (see `replay_share`).
    pub replay_frames: std::sync::atomic::AtomicU32,
    pub replay_skipped: std::sync::atomic::AtomicU32,
    pub replay_yielded: std::sync::atomic::AtomicU32,
    /// Why the buffer stopped on its own, until the UI collects it.
    replay_failure: Mutex<Option<String>>,
    /// True while a replay is being written to its file.
    replay_saving: Arc<AtomicBool>,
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

fn any<T: AsRef<AnyObject> + ?Sized>(t: &T) -> &AnyObject {
    t.as_ref()
}

fn dict(pairs: &[(&NSString, &AnyObject)]) -> Retained<NSDictionary<NSString, AnyObject>> {
    let keys: Vec<&NSString> = pairs.iter().map(|p| p.0).collect();
    let values: Vec<&AnyObject> = pairs.iter().map(|p| p.1).collect();
    NSDictionary::from_slices(&keys, &values)
}

/// Whether an automatic recording is HEVC. H.264 plays everywhere, but the
/// hardware H.264 encoder runs out of room near 440 million pixels a second:
/// it skips frames at 4K60, and at 1440p120 whenever the machine does
/// anything else, such as saving a screenshot. HEVC takes both in stride.
fn needs_hevc(w: usize, h: usize, fps: f64) -> bool {
    (w * h) as f64 * fps > 300e6
}

fn bitrate(w: usize, h: usize, fps: f64, hevc: bool, quality: Quality) -> i32 {
    // About 0.12 bits per pixel for H.264 (15 Mbps at 1080p60); HEVC needs
    // roughly two thirds of that (40 Mbps at 4K60). The quality setting
    // scales that, inside the same limits.
    let per_pixel = if hevc { 0.08 } else { 0.12 } * quality.scale();
    ((w * h) as f64 * fps.clamp(24.0, 120.0) * per_pixel).clamp(4e6, 90e6) as i32
}

impl Writer {
    fn open(
        output: Output,
        w: usize,
        h: usize,
        format: u32,
        options: Options,
        audio_format: Option<(f64, u32)>,
        session: Option<CMTime>,
    ) -> Result<Self, String> {
        let fps = options.fps;
        // SAFETY: AVFoundation calls with live, retained arguments; the dictionary keys are framework
        // constants.
        unsafe {
            let writer = match &output {
                Output::File(path) => {
                    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
                    AVAssetWriter::assetWriterWithURL_fileType_error(&url, AVFileTypeMPEG4.unwrap())
                        .map_err(|e| e.localizedDescription().to_string())?
                }
                Output::Memory(sink, counted_from) => {
                    // The writer that hands its output to a delegate is made from a content type.
                    // The file type constant is that type's identifier.
                    let kind: Option<Retained<AnyObject>> =
                        msg_send![objc2::class!(UTType), typeWithIdentifier: AVFileTypeMPEG4.unwrap()];
                    let kind = kind.ok_or("No MPEG-4 content type")?;
                    let writer: Retained<AVAssetWriter> =
                        msg_send![AVAssetWriter::alloc(), initWithContentType: &*kind];
                    writer.setOutputFileTypeProfile(Some(AVFileTypeProfileMPEG4AppleHLS.unwrap()));
                    writer.setPreferredOutputSegmentInterval(CMTime::new(replay::FRAGMENT_SECONDS, 1));
                    writer.setInitialSegmentStartTime(*counted_from);
                    writer.setDelegate(Some(ProtocolObject::from_ref(&**sink)));
                    writer
                }
            };
            let memory = matches!(output, Output::Memory(..));

            let hevc = match options.codec {
                Codec::Auto => needs_hevc(w, h, fps),
                Codec::H264 => false,
                Codec::Hevc => true,
            };
            let rate = NSNumber::new_i32(bitrate(w, h, fps, hevc, options.quality));
            let expected = NSNumber::new_f64(fps);
            // The replay buffer's writer forces a keyframe at the start of each of its
            // fragments, so its interval is theirs.
            let keyframe = NSNumber::new_f64(if memory { replay::FRAGMENT_SECONDS as f64 } else { 2.0 });
            // No B-frames: the encoder keeps pace with a live source, and
            // the file is easier to scrub and cut.
            let reorder = NSNumber::new_bool(false);
            let mut props = vec![
                (AVVideoAllowFrameReorderingKey.unwrap(), any(&*reorder)),
                (AVVideoAverageBitRateKey.unwrap(), any(&*rate)),
                (AVVideoExpectedSourceFrameRateKey.unwrap(), any(&*expected)),
                (AVVideoMaxKeyFrameIntervalDurationKey.unwrap(), any(&*keyframe)),
            ];
            if !hevc {
                props.push((AVVideoProfileLevelKey.unwrap(), any(AVVideoProfileLevelH264HighAutoLevel.unwrap())));
            }

            let compression = dict(&props);
            let codec = if hevc { AVVideoCodecTypeHEVC.unwrap() } else { AVVideoCodecTypeH264.unwrap() };
            // Capture cards deliver BT.709 video, or BT.601 below high
            // definition. Saying so in the file stops players from guessing.
            let (primaries, matrix) = match ColorMatrix::assumed(h) {
                ColorMatrix::Bt601 => (AVVideoColorPrimaries_SMPTE_C.unwrap(), AVVideoYCbCrMatrix_ITU_R_601_4.unwrap()),
                _ => (AVVideoColorPrimaries_ITU_R_709_2.unwrap(), AVVideoYCbCrMatrix_ITU_R_709_2.unwrap()),
            };
            let color = dict(&[
                (AVVideoColorPrimariesKey.unwrap(), any(primaries)),
                (AVVideoTransferFunctionKey.unwrap(), any(AVVideoTransferFunction_ITU_R_709_2.unwrap())),
                (AVVideoYCbCrMatrixKey.unwrap(), any(matrix)),
            ]);
            let (nw, nh) = (NSNumber::new_i32(w as i32), NSNumber::new_i32(h as i32));
            let mut pairs = vec![
                (AVVideoCodecKey.unwrap(), any(codec)),
                (AVVideoWidthKey.unwrap(), any(&*nw)),
                (AVVideoHeightKey.unwrap(), any(&*nh)),
                (AVVideoCompressionPropertiesKey.unwrap(), any(&*compression)),
                (AVVideoColorPropertiesKey.unwrap(), any(&*color)),
            ];
            // A picture squeezed into the frame is marked as such, so
            // players stretch it back out.
            let shape = options.display_aspect.and_then(|a| pixel_aspect(w, h, a)).map(|(num, den)| {
                let (num, den) = (NSNumber::new_i32(num), NSNumber::new_i32(den));
                dict(&[
                    (AVVideoPixelAspectRatioHorizontalSpacingKey.unwrap(), any(&*num)),
                    (AVVideoPixelAspectRatioVerticalSpacingKey.unwrap(), any(&*den)),
                ])
            });
            if let Some(shape) = &shape {
                pairs.push((AVVideoPixelAspectRatioKey.unwrap(), any(&**shape)));
            }
            let settings = dict(&pairs);
            let video = AVAssetWriterInput::assetWriterInputWithMediaType_outputSettings(
                AVMediaTypeVideo.unwrap(),
                Some(&settings),
            );
            video.setExpectsMediaDataInRealTime(true);
            if memory {
                // Fragments time the picture in 600ths of a second unless told otherwise, which
                // would move each frame up to 0.8 ms from where the sound has it.
                video.setMediaTimeScale(90_000);
            }
            if !writer.canAddInput(&video) {
                return Err("Encoder rejected the video format".into());
            }
            writer.addInput(&video);
            let nf = NSNumber::new_u32(format);
            let (format_key, width_key, height_key): (&NSString, &NSString, &NSString) = (
                kCVPixelBufferPixelFormatTypeKey.as_ref(),
                kCVPixelBufferWidthKey.as_ref(),
                kCVPixelBufferHeightKey.as_ref(),
            );
            let source = dict(&[(format_key, any(&*nf)), (width_key, any(&*nw)), (height_key, any(&*nh))]);
            let adaptor =
                AVAssetWriterInputPixelBufferAdaptor::assetWriterInputPixelBufferAdaptorWithAssetWriterInput_sourcePixelBufferAttributes(
                    &video,
                    Some(&source),
                );

            let mut audio = None;
            if let Some((sample_rate, channels)) = audio_format {
                let format = NSNumber::new_u32(kAudioFormatMPEG4AAC);
                let sr = NSNumber::new_f64(sample_rate);
                let ch = NSNumber::new_u32(channels.clamp(1, 2));
                let br = NSNumber::new_i32(if channels >= 2 { 192_000 } else { 96_000 });
                let settings = dict(&[
                    (AVFormatIDKey.unwrap(), any(&*format)),
                    (AVSampleRateKey.unwrap(), any(&*sr)),
                    (AVNumberOfChannelsKey.unwrap(), any(&*ch)),
                    (AVEncoderBitRateKey.unwrap(), any(&*br)),
                ]);
                let input = AVAssetWriterInput::assetWriterInputWithMediaType_outputSettings(
                    AVMediaTypeAudio.unwrap(),
                    Some(&settings),
                );
                input.setExpectsMediaDataInRealTime(true);
                if writer.canAddInput(&input) {
                    writer.addInput(&input);
                    audio = Some(input);
                }
            }

            if !writer.startWriting() {
                return Err(writer
                    .error()
                    .map(|e| e.localizedDescription().to_string())
                    .unwrap_or_else(|| "Could not start writing".into()));
            }
            if let Some(start) = session {
                writer.startSessionAtSourceTime(start);
            }
            let start = session.unwrap_or(objc2_core_media::kCMTimeZero);
            Ok(Self {
                writer,
                video,
                adaptor,
                audio,
                start,
                // SAFETY: reading a plain time value.
                last_video: start.seconds(),
                timeline: Timeline::new(start),
                // SAFETY: reading a plain time value.
                seen_video: start.seconds(),
                // Full size from the start: the capture queue never grows it.
                held: VecDeque::with_capacity(HELD_BLOCKS),
                path: match &output {
                    Output::File(path) => path.clone(),
                    Output::Memory(..) => PathBuf::new(),
                },
                _sink: match output {
                    Output::Memory(sink, _) => Some(sink),
                    Output::File(_) => None,
                },
            })
        }
    }

    /// Run the encoder once and throw the result away. The first writer a
    /// process opens costs several hundred milliseconds of set-up, and the
    /// first frames find the encoder not ready; both are paid here, before
    /// anyone presses record.
    fn warm_up(w: usize, h: usize, format: u32, fps: f64, audio_format: Option<(f64, u32)>) {
        let path = std::env::temp_dir().join(format!("arcade-warm-{}.mp4", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let options = Options { fps, ..Default::default() };
        let began = Instant::now();
        // SAFETY: reading a constant the framework never changes.
        let zero = unsafe { objc2_core_media::kCMTimeZero };
        match Self::open(Output::File(path.clone()), w, h, format, options, audio_format, Some(zero)) {
            // SAFETY: this thread is the writer's only user; the pool hands out a fresh buffer that
            // is appended once and released.
            Ok(writer) => unsafe {
                if let Some(pool) = writer.adaptor.pixelBufferPool() {
                    let mut out = std::ptr::null_mut();
                    CVPixelBufferPool::create_pixel_buffer(None, &pool, NonNull::from(&mut out));
                    if let Some(frame) = NonNull::new(out).map(|p| CFRetained::from_raw(p)) {
                        writer.adaptor.appendPixelBuffer_withPresentationTime(&frame, zero);
                    }
                }
                writer.writer.cancelWriting();
            },
            Err(e) => log::warn!("encoder warm-up: {e}"),
        }
        let _ = std::fs::remove_file(&path);
        log::info!("encoder warmed for {w}x{h} in {} ms", began.elapsed().as_millis());
    }

    fn failed(&self) -> bool {
        // SAFETY: a status read on a live writer, safe from any thread.
        unsafe { self.writer.status() == AVAssetWriterStatus::Failed }
    }

    /// Start a writer that was opened without a first frame, at the frame
    /// taken at `pts`.
    fn begin(&mut self, pts: CMTime) {
        // SAFETY: a live writer that has started writing and has no session yet; reading a plain
        // time value.
        let at = unsafe {
            self.writer.startSessionAtSourceTime(pts);
            pts.seconds()
        };
        (self.start, self.last_video, self.seen_video) = (pts, at, at);
        self.timeline = Timeline::new(pts);
    }

    /// Why the writer failed, in the system's words.
    fn failure(&self) -> String {
        // SAFETY: an error read on a live writer, safe from any thread.
        unsafe { self.writer.error() }
            .map(|e| e.localizedDescription().to_string())
            .unwrap_or_else(|| "Encoder stopped".into())
    }

    /// True if the encoder can take a frame now.
    fn ready(&self) -> bool {
        // SAFETY: a readiness read on a live writer input.
        unsafe { self.video.isReadyForMoreMediaData() }
    }

    /// Hand the encoder the frame taken at `pts`. False if it refused.
    fn append(&mut self, frame: &CVPixelBuffer, pts: CMTime) -> bool {
        // SAFETY: a live pixel buffer appended to a live adaptor, on the only queue that writes video.
        let taken = unsafe { self.adaptor.appendPixelBuffer_withPresentationTime(frame, self.timeline.place(pts)) };
        if taken {
            // SAFETY: reading a plain time value.
            self.last_video = unsafe { pts.seconds() };
        }
        taken
    }
}

impl Recorder {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            written: Default::default(),
            skipped: Default::default(),
            state: Mutex::new(State::Idle),
            started: Mutex::new(None),
            want_paused: AtomicBool::new(false),
            levels: Mutex::new(LevelsMode::Auto),
            inset: Mutex::new(None),
            feed: Arc::new(InsetFeed::default()),
            mic: Mutex::new(None),
            failure: Mutex::new(None),
            finishing: Default::default(),
            audio_format: Mutex::new(None),
            warmed: Mutex::new(None),
            replay: Mutex::new(Replay {
                want: None,
                since: Instant::now(),
                opening: None,
                buffer: None,
                turn: 0,
                broken: false,
            }),
            replay_ring: Mutex::new(None),
            replay_frames: Default::default(),
            replay_skipped: Default::default(),
            replay_yielded: Default::default(),
            replay_failure: Mutex::new(None),
            replay_saving: Default::default(),
        })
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
            replay.since = Instant::now();
            replay.broken = false;
            if same_stream {
                if let (Some(buffer), Some(want)) = (&replay.buffer, &replay.want) {
                    buffer.ring.set_keep(want.seconds);
                }
                None
            } else {
                *self.replay_ring.lock() = None;
                replay.opening = None;
                replay.buffer.take()
            }
        };
        close_later(dropped);
    }

    /// How much the replay buffer holds, while it runs.
    pub fn replay_held(&self) -> Option<Held> {
        self.replay_ring.lock().as_ref().map(|ring| ring.held())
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
        let (ring, upto, frame, keep) = {
            let replay = self.replay.lock();
            let (Some(buffer), Some(want)) = (&replay.buffer, &replay.want) else {
                return Err("The replay buffer is not running");
            };
            (buffer.ring.clone(), buffer.writer.seen_video, 1.0 / want.fps.clamp(1.0, 240.0), want.seconds)
        };
        if upto - ring.oldest() < 1.0 {
            return Err("Less than a second of replay so far");
        }
        if self.replay_saving.swap(true, Ordering::SeqCst) {
            return Err("Still saving the last replay");
        }
        let last = f64::from(last.unwrap_or(keep).min(keep));
        let saving = self.replay_saving.clone();
        let spawned = std::thread::Builder::new().name("replay-save".into()).spawn(move || {
            let began = Instant::now();
            let result = replay::save(&ring, upto, last, frame, &path);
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

    /// The tap to put on the webcam's capture, which supplies the inset.
    pub fn inset_feed(&self) -> Arc<InsetFeed> {
        self.feed.clone()
    }

    /// Warm the encoder up for frames like `buf`, once per frame size.
    fn warm(&self, buf: &CVPixelBuffer) {
        let size = (CVPixelBufferGetWidth(buf), CVPixelBufferGetHeight(buf));
        let mut warmed = self.warmed.lock();
        if *warmed == Some(size) {
            return;
        }
        *warmed = Some(size);
        let (format, audio_format) = (CVPixelBufferGetPixelFormatType(buf), *self.audio_format.lock());
        let spawned = std::thread::Builder::new()
            .name("encoder-warm-up".into())
            .spawn(move || Writer::warm_up(size.0, size.1, format, 60.0, audio_format));
        if let Err(e) = spawned {
            log::warn!("encoder warm-up: {e}");
        }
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
            *state = State::Armed { path, options, since: Instant::now() };
            self.want_paused.store(false, Ordering::Relaxed);
            *self.started.lock() = Some(Stopwatch { since: Instant::now(), paused: Duration::ZERO, paused_at: None });
        }
    }

    /// Leave what follows out of the file until `resume`. The live picture
    /// and sound carry on; only the file waits.
    pub fn pause(&self) {
        if let Some(watch) = &mut *self.started.lock() {
            watch.paused_at.get_or_insert_with(Instant::now);
            self.want_paused.store(true, Ordering::Relaxed);
        }
    }

    pub fn resume(&self) {
        if let Some(watch) = &mut *self.started.lock() {
            if let Some(at) = watch.paused_at.take() {
                watch.paused += at.elapsed();
            }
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
        self.feed.request(None);
        let mut state = self.state.lock();
        match std::mem::replace(&mut *state, State::Idle) {
            State::Idle => {}
            State::Armed { .. } => done(Err("No frames arrived".into())),
            draining @ State::Draining { .. } => *state = draining,
            State::Writing(writer) => {
                self.finishing.fetch_add(1, Ordering::SeqCst);
                // SAFETY: a live writer input, still owned under the state lock.
                unsafe { writer.video.markAsFinished() };
                if writer.audio.is_none() {
                    drop(state);
                    finish(writer, Box::new(done), self.finishing.clone());
                    return;
                }
                *state = State::Draining { writer, deadline: Instant::now() + AUDIO_CATCH_UP, done: Box::new(done) };
                drop(state);
                // The capture may stop before the sound catches up, so a
                // timer closes the file if the audio callback has not.
                let this = self.clone();
                std::thread::spawn(move || loop {
                    std::thread::sleep(Duration::from_millis(20));
                    let mut state = this.state.lock();
                    match &*state {
                        State::Draining { deadline, .. } if Instant::now() < *deadline => {}
                        State::Draining { .. } => {
                            this.finish_draining(&mut state);
                            return;
                        }
                        _ => return,
                    }
                });
            }
        }
    }

    /// Close a file that was waiting for its sound.
    fn finish_draining(&self, state: &mut State) {
        if let State::Draining { writer, done, .. } = std::mem::replace(state, State::Idle) {
            finish(writer, done, self.finishing.clone());
        }
    }

    /// True while a stopped recording is still being written out.
    pub fn busy(&self) -> bool {
        self.finishing.load(Ordering::SeqCst) > 0
    }

    /// Block until every stopped recording and saved replay is playable on disk, or `limit`
    /// passes. For quitting: a file abandoned mid-finish will not open.
    pub fn wait_until_finished(&self, limit: Duration) {
        let deadline = Instant::now() + limit;
        while (self.finishing.load(Ordering::SeqCst) > 0 || self.replay_saving()) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Time recorded so far, while recording. Pauses are not counted.
    pub fn elapsed(&self) -> Option<Duration> {
        let started = self.started.lock();
        let watch = started.as_ref()?;
        let until = watch.paused_at.unwrap_or_else(Instant::now);
        Some(until.duration_since(watch.since).saturating_sub(watch.paused))
    }

    /// Why a recording stopped on its own: the file would not open, or a
    /// write failed underneath it.
    pub fn take_failure(&self) -> Option<String> {
        if let Some(reason) = self.failure.lock().take() {
            return Some(reason);
        }
        let mut state = self.state.lock();
        if let State::Writing(w) = &*state {
            if w.failed() {
                // SAFETY: an error read on a live writer, safe from any thread.
                let reason = unsafe { w.writer.error() }
                    .map(|e| e.localizedDescription().to_string())
                    .unwrap_or_else(|| "Encoder stopped".into());
                *state = State::Idle;
                *self.started.lock() = None;
                self.feed.request(None);
                return Some(reason);
            }
        }
        None
    }
}

#[inline(always)]
fn expand_luma(v: u8) -> u8 {
    (((v.max(16) - 16) as u16 * 149 + 64) >> 7).min(255) as u8
}

#[inline(always)]
fn expand_chroma(v: u8) -> u8 {
    ((((v as i16 - 128) * 291 + 128) >> 8) + 128).clamp(0, 255) as u8
}

/// Undo one step of range compression in place, leaving ordinary limited
/// range video. See `video::Levels::LimitedTwice` for why this is needed.
fn expand_levels(buf: &CVPixelBuffer) -> bool {
    // SAFETY: the buffer is locked for writing until this returns. Each row slice is no
    // wider than the plane's stride and rows stop at the plane's height.
    unsafe {
        let Some(_lock) = Locked::write(buf) else {
            return false;
        };
        let mut edited = true;
        let layout = PixelLayout::of(CVPixelBufferGetPixelFormatType(buf));
        let (w, h) = (CVPixelBufferGetWidth(buf), CVPixelBufferGetHeight(buf));
        match layout {
            Some((packed @ (PixelLayout::Uyvy | PixelLayout::Yuyv), _)) => {
                let luma_first = packed == PixelLayout::Yuyv;
                let stride = CVPixelBufferGetBytesPerRow(buf);
                let base = CVPixelBufferGetBaseAddress(buf) as *mut u8;
                for y in 0..h {
                    let row = std::slice::from_raw_parts_mut(base.add(y * stride), w * 2);
                    for pair in row.chunks_exact_mut(2) {
                        if luma_first {
                            pair[0] = expand_luma(pair[0]);
                            pair[1] = expand_chroma(pair[1]);
                        } else {
                            pair[0] = expand_chroma(pair[0]);
                            pair[1] = expand_luma(pair[1]);
                        }
                    }
                }
            }
            // Full-range frames are never the twice-squeezed kind.
            Some((PixelLayout::Nv12, false)) => {
                for (plane, f) in [(0usize, expand_luma as fn(u8) -> u8), (1, expand_chroma)] {
                    let stride = CVPixelBufferGetBytesPerRowOfPlane(buf, plane);
                    let rows = CVPixelBufferGetHeightOfPlane(buf, plane);
                    let base = CVPixelBufferGetBaseAddressOfPlane(buf, plane) as *mut u8;
                    for y in 0..rows {
                        // Both planes are `w` bytes wide: the chroma plane
                        // holds w/2 two-byte samples.
                        for v in std::slice::from_raw_parts_mut(base.add(y * stride), w) {
                            *v = f(*v);
                        }
                    }
                }
            }
            _ => edited = false,
        }
        edited
    }
}

impl Recorder {
    /// Undo the capture card's doubled range compression in `buf`, in place,
    /// when the Levels setting asks for it. Returns true if the frame was
    /// edited, which the screen has to be told. Done once per frame however
    /// many files the frame goes to.
    fn fix_levels(&self, buf: &CVPixelBuffer, decoded: bool) -> bool {
        let fix = match *self.levels.lock() {
            LevelsMode::Standard => false,
            LevelsMode::Expanded => true,
            LevelsMode::Auto => decoded,
        };
        fix && expand_levels(buf)
    }

    /// Add the microphone to a block of capture sound, in place. Mixed on
    /// arrival, paused or not, so the microphone keeps its place against
    /// the capture's sound.
    fn mix(&self, sample: &CMSampleBuffer) {
        if let Some(mic) = &mut *self.mic.lock() {
            mix_microphone(sample, mic);
        }
    }

    /// A copy of `buf` with the webcam inset drawn in, when there is one.
    /// The copy comes from `w`'s pool.
    fn with_inset(&self, w: &Writer, buf: &CVPixelBuffer) -> Option<CFRetained<CVPixelBuffer>> {
        let format = CVPixelBufferGetPixelFormatType(buf);
        let (fw, fh) = (CVPixelBufferGetWidth(buf), CVPixelBufferGetHeight(buf));
        let placed = (*self.inset.lock())
            .filter(|_| inset::can_stamp(format))
            .and_then(|spec| Some((spec, inset::pixel_box(spec.rect, fw, fh)?)));
        let Some((spec, (x, y, bw, bh))) = placed else {
            self.feed.request(None);
            return None;
        };
        let want = Want {
            w: bw,
            h: bh,
            aspect: spec.aspect,
            mirror: spec.mirror,
            zoom: spec.zoom,
            pan: spec.pan,
            round: spec.round,
            // The file is tagged BT.709; standard definition stays 601.
            matrix: ColorMatrix::assumed(fh),
            full_range: matches!(PixelLayout::of(format), Some((_, true))),
        };
        self.feed.request(Some(want));
        let image = self.feed.latest()?;
        // SAFETY: an accessor on a live adaptor.
        let pool = unsafe { w.adaptor.pixelBufferPool() }?;
        let mut out: *mut CVPixelBuffer = std::ptr::null_mut();
        // SAFETY: `out` is a valid place for the pool to store its result.
        let status = unsafe { CVPixelBufferPool::create_pixel_buffer(None, &pool, NonNull::from(&mut out)) };
        // SAFETY: on success the pool handed back an owned reference, which `CFRetained` takes over.
        let copy = unsafe { CFRetained::from_raw(NonNull::new(out).filter(|_| status == 0)?) };
        if !inset::copy(buf, &copy) {
            return None;
        }
        inset::stamp(&copy, &image, x, y);
        Some(copy)
    }
}

/// Add the microphone to a block of capture audio, in place. The session
/// is asked for interleaved 32-bit float; anything else is left alone.
fn mix_microphone(sample: &CMSampleBuffer, mic: &mut MicSource) {
    // SAFETY: the format pointer is null-checked and read only while `desc` is alive. The slice covers
    // exactly the block buffer's contiguous bytes and is checked for alignment; nothing else reads the
    // block until it is appended.
    unsafe {
        let Some(desc) = sample.format_description() else {
            return;
        };
        let asbd = CMAudioFormatDescriptionGetStreamBasicDescription(&desc);
        if asbd.is_null() {
            return;
        }
        let f = &*asbd;
        let unwanted = kAudioFormatFlagIsBigEndian | kAudioFormatFlagIsNonInterleaved;
        if f.mFormatID != kAudioFormatLinearPCM
            || f.mFormatFlags & kAudioFormatFlagIsFloat == 0
            || f.mFormatFlags & unwanted != 0
            || f.mBitsPerChannel != 32
        {
            return;
        }
        let Some(block) = sample.data_buffer() else {
            return;
        };
        let (mut here, mut total) = (0usize, 0usize);
        let mut ptr: *mut std::ffi::c_char = std::ptr::null_mut();
        if block.data_pointer(0, &mut here, &mut total, &mut ptr) != 0 || ptr.is_null() || here != total {
            return;
        }
        if !(ptr as usize).is_multiple_of(std::mem::align_of::<f32>()) {
            return;
        }
        let data = std::slice::from_raw_parts_mut(ptr as *mut f32, total / 4);
        mic.mix_into(data, f.mChannelsPerFrame as usize, f.mSampleRate);
    }
}

impl Recorder {
    /// Open the file of a recording that was waiting for its first frame.
    fn open_recording(&self, state: &mut State, buf: &CVPixelBuffer, pts: CMTime) {
        let State::Armed { options, since, .. } = &*state else {
            return;
        };
        let audio_format = if options.with_audio { *self.audio_format.lock() } else { None };
        // The sound's format is normally known long before the press.
        // If not, give it a moment, so the file can carry a matching track.
        if options.with_audio && audio_format.is_none() && since.elapsed() < Duration::from_millis(700) {
            return;
        }
        let State::Armed { path, options, .. } = std::mem::replace(state, State::Idle) else {
            return;
        };
        let (w, h) = (CVPixelBufferGetWidth(buf), CVPixelBufferGetHeight(buf));
        let began = Instant::now();
        let format = CVPixelBufferGetPixelFormatType(buf);
        match Writer::open(Output::File(path), w, h, format, options, audio_format, Some(pts)) {
            Ok(writer) => {
                // SAFETY: reading a plain time value.
                let at = unsafe { pts.seconds() };
                log::info!("recording opened in {} ms, at {at:.4} s on the capture clock", began.elapsed().as_millis());
                *state = State::Writing(writer);
            }
            Err(e) => {
                log::error!("recording: {e}");
                *self.started.lock() = None;
                *self.failure.lock() = Some(e);
                self.feed.request(None);
            }
        }
    }

    /// Start the replay buffer when it is wanted and not running, and
    /// start it again when the frames change size. The encoder is opened
    /// on another thread; the buffer begins with the first frame after it
    /// is ready.
    fn open_replay(&self, replay: &mut Replay, buf: &CVPixelBuffer, pts: CMTime) {
        let size = (CVPixelBufferGetWidth(buf), CVPixelBufferGetHeight(buf), CVPixelBufferGetPixelFormatType(buf));
        if replay.buffer.as_ref().is_some_and(|buffer| buffer.size != size) {
            *self.replay_ring.lock() = None;
            close_later(replay.buffer.take());
        }
        if replay.opening.as_ref().is_some_and(|(_, made_for)| *made_for != size) {
            replay.opening = None;
        }
        if replay.buffer.is_some() || replay.broken {
            return;
        }
        if let Some((slot, _)) = &replay.opening {
            let Some(opened) = slot.lock().take() else {
                return;
            };
            replay.opening = None;
            match opened {
                Ok(mut buffer) => {
                    buffer.writer.begin(pts);
                    // SAFETY: reading a plain time value.
                    buffer.ring.begin(unsafe { pts.seconds() });
                    self.replay_frames.store(0, Ordering::Relaxed);
                    self.replay_skipped.store(0, Ordering::Relaxed);
                    self.replay_yielded.store(0, Ordering::Relaxed);
                    *self.replay_ring.lock() = Some(buffer.ring.clone());
                    replay.buffer = Some(buffer);
                }
                Err(e) => {
                    log::error!("replay buffer: {e}");
                    replay.broken = true;
                    *self.replay_failure.lock() = Some(e);
                }
            }
            return;
        }
        let Some(want) = replay.want.clone() else {
            return;
        };
        let audio_format = if want.with_audio { *self.audio_format.lock() } else { None };
        // As for a recording: wait a moment for the sound's format.
        if want.with_audio && audio_format.is_none() && replay.since.elapsed() < Duration::from_millis(700) {
            return;
        }
        let slot = Arc::new(Mutex::new(None));
        let result = slot.clone();
        let spawned = std::thread::Builder::new().name("replay-open".into()).spawn(move || {
            let ring = Ring::new(0.0, want.seconds);
            let options = Options {
                with_audio: want.with_audio,
                fps: want.fps,
                mic: None,
                display_aspect: want.display_aspect,
                codec: want.codec,
                quality: want.quality,
            };
            let began = Instant::now();
            let output = Output::Memory(Sink::new(ring.clone()), pts);
            let opened = Writer::open(output, size.0, size.1, size.2, options, audio_format, None);
            log::info!("replay buffer opened in {} ms", began.elapsed().as_millis());
            *result.lock() = Some(opened.map(|writer| Buffer { writer, ring, size }));
        });
        match spawned {
            Ok(_) => replay.opening = Some((slot, size)),
            Err(e) => {
                replay.broken = true;
                *self.replay_failure.lock() = Some(e.to_string());
            }
        }
    }
}

impl SampleTap for Recorder {
    fn video(&self, sample: &CMSampleBuffer, decoded: bool) -> bool {
        let mut state = self.state.lock();
        // SAFETY: plain accessors on a sample buffer that stays alive for this call.
        let Some(buf) = (unsafe { sample.image_buffer() }) else {
            return false;
        };
        let mut replay = self.replay.lock();
        if matches!(*state, State::Idle) {
            self.warm(&buf);
            if replay.want.is_none() && replay.buffer.is_none() {
                return false;
            }
        }
        // SAFETY: plain accessors on a sample buffer that stays alive for this call.
        let (pts, at) = unsafe { (sample.presentation_time_stamp(), sample.presentation_time_stamp().seconds()) };
        self.open_recording(&mut state, &buf, pts);
        self.open_replay(&mut replay, &buf, pts);

        // The frame goes to the recording unless it is paused, and to the
        // replay buffer, which never is.
        let mut recording = match &mut *state {
            State::Writing(w) => Some(w),
            _ => None,
        };
        if let Some(w) = recording.as_deref_mut() {
            w.seen_video = at;
            // A pause begins and ends on a frame, so the sound can be cut at
            // the same two instants. See `Timeline`.
            let paused = self.want_paused.load(Ordering::Relaxed);
            if let Some(left_out) = w.timeline.follow(paused, pts) {
                log::info!("recording resumed, {left_out:.4} s left out");
            }
            if paused {
                recording = None;
            }
        }
        let (size, fps, mut turn) = (
            replay.buffer.as_ref().map_or((0, 0, 0), |b| b.size),
            replay.want.as_ref().map_or(60.0, |want| want.fps),
            replay.turn,
        );
        let mut buffer = replay.buffer.as_mut().map(|b| &mut b.writer);
        if let Some(w) = buffer.as_deref_mut() {
            w.seen_video = at;
        }
        if recording.is_none() && buffer.is_none() {
            // Nothing is written, so nothing is edited either.
            return false;
        }

        // The screen is told only about an edit that really happened.
        let fixed = self.fix_levels(&buf, decoded);
        // An encoder that is behind skips the frame, before the inset copy
        // is paid for. Each skips for itself: the replay buffer falling
        // behind costs a recording nothing.
        if recording.as_deref().is_some_and(|w| !w.ready()) {
            self.skipped.fetch_add(1, Ordering::Relaxed);
            log::debug!("encoder not ready at {:.3} s", at - recording.as_deref().map_or(at, |w| w.last_video));
            recording = None;
        }
        // Both encoders run on one piece of hardware, which cannot carry
        // two streams of the larger pictures. While a recording is taking
        // frames the buffer stands back and takes one frame in a few.
        if recording.is_some() && buffer.is_some() {
            let one_in = replay_share(size.0, size.1, fps);
            turn = (turn + 1) % one_in;
            if turn != 0 {
                self.replay_yielded.fetch_add(1, Ordering::Relaxed);
                buffer = None;
            }
        }
        if buffer.as_deref().is_some_and(|w| !w.ready()) {
            self.replay_skipped.fetch_add(1, Ordering::Relaxed);
            buffer = None;
        }
        let Some(first) = recording.as_deref().or(buffer.as_deref()) else {
            return fixed;
        };
        // With the inset on, the encoders get a copy with the webcam drawn
        // in, made once for both. The original goes on to the screen untouched.
        let composed = self.with_inset(first, &buf);
        let frame: &CVPixelBuffer = composed.as_deref().unwrap_or(&buf);
        if let Some(w) = recording {
            if w.append(frame, pts) {
                self.written.fetch_add(1, Ordering::Relaxed);
            } else {
                self.skipped.fetch_add(1, Ordering::Relaxed);
                // SAFETY: reading a plain time value.
                log::debug!("encoder refused the frame at {:.3} s", at - unsafe { w.start.seconds() });
            }
        }
        let mut lost = None;
        if let Some(w) = buffer {
            if w.append(frame, pts) {
                self.replay_frames.fetch_add(1, Ordering::Relaxed);
            } else {
                self.replay_skipped.fetch_add(1, Ordering::Relaxed);
                lost = w.failed().then(|| w.failure());
            }
        }
        replay.turn = turn;
        if let Some(reason) = lost {
            log::error!("replay buffer: {reason}");
            *self.replay_ring.lock() = None;
            close_later(replay.buffer.take());
            replay.broken = true;
            *self.replay_failure.lock() = Some(reason);
        }
        fixed
    }

    fn audio(&self, sample: &CMSampleBuffer) {
        let mut state = self.state.lock();
        let mut replay = self.replay.lock();
        let buffer = replay.buffer.as_mut().map(|b| &mut b.writer).filter(|w| w.wants(sample));
        let recording = match &*state {
            State::Writing(w) | State::Draining { writer: w, .. } => w.wants(sample),
            _ => false,
        };
        // Mixed once, for whichever of the two keeps the block.
        if recording || buffer.is_some() {
            self.mix(sample);
        }
        if let Some(w) = buffer {
            w.hold(sample);
            w.release(w.seen_video, HELD_BLOCKS);
        }
        match &mut *state {
            // SAFETY: the format pointer is null-checked and read only while `desc` is alive.
            State::Idle | State::Armed { .. } => unsafe {
                if let Some(desc) = sample.format_description() {
                    let asbd = CMAudioFormatDescriptionGetStreamBasicDescription(&desc);
                    if !asbd.is_null() {
                        *self.audio_format.lock() = Some(((*asbd).mSampleRate, (*asbd).mChannelsPerFrame));
                    }
                }
            },
            State::Writing(w) => {
                w.hold(sample);
                w.release(w.seen_video, HELD_BLOCKS);
            }
            State::Draining { writer, .. } => {
                // No more frames are coming, so nothing has to wait.
                let ends = writer.hold(sample);
                writer.release(f64::INFINITY, HELD_BLOCKS);
                // The sound has reached the last picture: the file is whole.
                let caught_up = ends.is_some_and(|ends| ends >= writer.last_video);
                if caught_up {
                    self.finish_draining(&mut state);
                }
            }
        }
    }
}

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

    /// Encodes five seconds of 1080p60 noise at each quality and checks the
    /// files come out near 0.6 : 1 : 1.5. Needs the hardware encoder, so it
    /// is not part of the ordinary run:
    /// `cargo test --release -- --ignored --nocapture quality_reaches_the_file`.
    #[test]
    #[ignore]
    fn quality_reaches_the_file() {
        let (w, h, fps, frames) = (1920usize, 1080usize, 60.0, 300);
        let format = u32::from_be_bytes(*b"420v");
        let encode = |quality: Quality| -> f64 {
            let path = std::env::temp_dir().join(format!("arcade-quality-{}-{quality:?}.mp4", std::process::id()));
            let _ = std::fs::remove_file(&path);
            let options = Options { fps, quality, codec: Codec::H264, ..Default::default() };
            // SAFETY: reading a constant the framework never changes.
            let zero = unsafe { objc2_core_media::kCMTimeZero };
            let writer = Writer::open(Output::File(path.clone()), w, h, format, options, None, Some(zero))
                .expect("writer opens");
            let mut seed = 0x2545_f491_4f6c_dd1du64;
            for i in 0..frames {
                // SAFETY: this thread is the writer's only user. Each buffer comes fresh from the pool,
                // is locked while its planes are filled within their strides, and is appended once.
                unsafe {
                    let pool = writer.adaptor.pixelBufferPool().expect("pool");
                    let mut out = std::ptr::null_mut();
                    CVPixelBufferPool::create_pixel_buffer(None, &pool, NonNull::from(&mut out));
                    let frame = CFRetained::from_raw(NonNull::new(out).expect("buffer"));
                    {
                        let _lock = Locked::write(&frame).expect("lock");
                        for plane in 0..2 {
                            let stride = CVPixelBufferGetBytesPerRowOfPlane(&frame, plane);
                            let rows = CVPixelBufferGetHeightOfPlane(&frame, plane);
                            let base = CVPixelBufferGetBaseAddressOfPlane(&frame, plane) as *mut u8;
                            for y in 0..rows {
                                for v in std::slice::from_raw_parts_mut(base.add(y * stride), w) {
                                    seed ^= seed << 13;
                                    seed ^= seed >> 7;
                                    seed ^= seed << 17;
                                    // Light noise over a mid grey: busy enough that the encoder spends
                                    // every bit it is allowed.
                                    *v = 120 + (seed >> 60) as u8;
                                }
                            }
                        }
                    }
                    while !writer.video.isReadyForMoreMediaData() {
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    assert!(writer.adaptor.appendPixelBuffer_withPresentationTime(&frame, CMTime::new(i, 60)));
                    if i + 1 == frames {
                        writer.video.markAsFinished();
                    }
                }
            }
            let (tx, rx) = std::sync::mpsc::channel();
            let done: Done = Box::new(move |r| drop(tx.send(r)));
            finish(writer, done, Arc::new(std::sync::atomic::AtomicU32::new(1)));
            rx.recv_timeout(Duration::from_secs(20)).expect("finished").expect("file is whole");
            let bits = std::fs::metadata(&path).expect("file").len() as f64 * 8.0;
            let _ = std::fs::remove_file(&path);
            bits / (frames as f64 / fps)
        };
        let rates = Quality::ALL.map(|q| (q, encode(q)));
        let standard = rates[1].1;
        for (q, rate) in rates {
            let asked = bitrate(w, h, fps, false, q) as f64;
            println!("{q:?}: {:.2} Mbps, asked {:.2}, {:.2} of Standard", rate / 1e6, asked / 1e6, rate / standard);
            assert!((rate / asked - 1.0).abs() < 0.2, "{q:?} came out at {rate}, asked {asked}");
        }
    }

    /// Runs 150 seconds of 4K60 noise through the replay buffer's writer
    /// with the Length at 60 and prints what the ring holds as it goes: the
    /// figure in docs/verifying.md. It must stop growing once 60 seconds
    /// are held. Needs the hardware encoder, and a few minutes:
    /// `cargo test --release -- --ignored --nocapture the_replay_buffer_stops_growing`.
    #[test]
    #[ignore]
    fn the_replay_buffer_stops_growing() {
        let (w, h, fps, length) = (3840usize, 2160usize, 60i64, 60u32);
        let format = u32::from_be_bytes(*b"420v");
        let ring = Ring::new(0.0, length);
        let options = Options { fps: fps as f64, codec: Codec::Auto, ..Default::default() };
        // SAFETY: reading a constant the framework never changes.
        let zero = unsafe { objc2_core_media::kCMTimeZero };
        let output = Output::Memory(Sink::new(ring.clone()), zero);
        let writer = Writer::open(output, w, h, format, options, None, Some(zero)).expect("writer opens");
        // A few frames of light noise over mid grey, taken in turn: no frame
        // predicts the next, so the encoder spends every bit it is allowed.
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let noise: Vec<Vec<u8>> = (0..7)
            .map(|_| {
                (0..w * h)
                    .map(|_| {
                        seed ^= seed << 13;
                        seed ^= seed >> 7;
                        seed ^= seed << 17;
                        120 + (seed >> 60) as u8
                    })
                    .collect()
            })
            .collect();
        let mut held_at = Vec::new();
        for i in 0..fps * 150 {
            // SAFETY: this thread is the writer's only user. Each buffer comes fresh from the pool,
            // is locked while its planes are filled within their strides, and is appended once.
            unsafe {
                let pool = writer.adaptor.pixelBufferPool().expect("pool");
                let mut out = std::ptr::null_mut();
                CVPixelBufferPool::create_pixel_buffer(None, &pool, NonNull::from(&mut out));
                let frame = CFRetained::from_raw(NonNull::new(out).expect("buffer"));
                {
                    let _lock = Locked::write(&frame).expect("lock");
                    let source = &noise[i as usize % noise.len()];
                    for plane in 0..2 {
                        let stride = CVPixelBufferGetBytesPerRowOfPlane(&frame, plane);
                        let rows = CVPixelBufferGetHeightOfPlane(&frame, plane);
                        let base = CVPixelBufferGetBaseAddressOfPlane(&frame, plane) as *mut u8;
                        for y in 0..rows {
                            let row = std::slice::from_raw_parts_mut(base.add(y * stride), w);
                            row.copy_from_slice(&source[y * w..(y + 1) * w]);
                        }
                    }
                }
                while !writer.video.isReadyForMoreMediaData() {
                    std::thread::sleep(Duration::from_millis(1));
                }
                assert!(writer.adaptor.appendPixelBuffer_withPresentationTime(&frame, CMTime::new(i, fps as i32)));
            }
            if i % (fps * 10) == 0 && i > 0 {
                // Let the fragment that just closed arrive.
                std::thread::sleep(Duration::from_millis(300));
                let held = ring.held();
                println!("{:>3} s in: {:.1} s held, {:.1} MB", i / fps, held.seconds, held.bytes as f64 / 1e6);
                held_at.push((i / fps, held));
            }
        }
        // SAFETY: a live writer with no other user.
        unsafe { writer.writer.cancelWriting() };
        let at = |second: i64| held_at.iter().find(|(s, _)| *s == second).expect("a reading").1;
        let asked = bitrate(w, h, fps as f64, true, Quality::Standard) as f64 / 8.0;
        println!("asked for {:.1} MB a second", asked / 1e6);
        // Growing as the stream comes in, to about the bitrate times the length.
        assert!((at(30).bytes as f64 / (30.0 * asked) - 1.0).abs() < 0.25, "{:?}", at(30));
        assert_eq!(at(70).seconds, 60.0);
        // Then level: the same 60 seconds and a few fragments of slack, whenever it is read.
        for second in [80, 100, 120, 140] {
            let ratio = at(second).bytes as f64 / at(70).bytes as f64;
            assert!((0.95..1.05).contains(&ratio), "{second} s: {ratio}");
            assert_eq!(at(second).seconds, 60.0);
        }
        assert!((at(70).bytes as f64) < 66.0 * asked * 1.25, "{:?}", at(70));
    }

    fn seconds(s: f64) -> CMTime {
        // SAFETY: making a plain time value.
        unsafe { CMTime::with_seconds(s, 1_000_000) }
    }

    fn pieces_of(t: &Timeline, starts: f64, samples: usize) -> Vec<Piece> {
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
        // SAFETY: reading a plain time value.
        assert!((unsafe { t.place(seconds(105.0)).seconds() } - 102.5).abs() < 1e-9);
    }

    #[test]
    fn a_pause_moves_later_frames_earlier_by_its_length() {
        let mut t = Timeline::new(seconds(100.0));
        assert!(!t.paused());
        // Until a pause, times pass through untouched.
        let (placed, given) = (t.place(seconds(104.0)), seconds(104.0));
        assert_eq!({ placed.value }, { given.value });
        t.pause(seconds(105.0));
        assert!(t.paused());
        t.resume(seconds(110.0));
        assert!(!t.paused());
        // The first frame after the pause lands where the first one left out would have.
        // SAFETY: reading plain time values.
        let at = |s: f64| unsafe { t.place(seconds(s)).seconds() };
        assert!((at(110.0) - 105.0).abs() < 1e-9);
        // A second pause adds to the first.
        t.pause(seconds(112.0));
        t.resume(seconds(112.5));
        // SAFETY: reading plain time values.
        let at = |s: f64| unsafe { t.place(seconds(s)).seconds() };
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
    fn the_replay_buffer_stands_back_for_a_recording_of_a_large_picture() {
        let share = |w, h, fps| replay_share(w, h, fps);
        assert_eq!((share(1280, 720, 60.0), share(1920, 1080, 60.0)), (1, 1));
        assert_eq!((share(2560, 1440, 60.0), share(1920, 1080, 120.0)), (2, 2));
        assert_eq!((share(2560, 1440, 120.0), share(3840, 2160, 60.0)), (3, 3));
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
