//! The recorder on macOS: AVAssetWriter, given the capture session's own
//! sample buffers.
//!
//! The picture is encoded once, by a `Feed` (see `encoder.rs`), whatever it
//! is for. A recording and the replay buffer that want the same stream
//! share one feed, and each has a `Writer` that packages the feed's
//! compressed frames with sound of its own.

use std::collections::VecDeque;
use std::ptr::NonNull;

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, ProtocolObject};
use objc2::{msg_send, AllocAnyThread};
use objc2_av_foundation::{
    AVAssetWriter, AVAssetWriterInput, AVAssetWriterStatus, AVFileTypeMPEG4, AVFileTypeProfileMPEG4AppleHLS,
    AVMediaTypeAudio, AVMediaTypeVideo,
};
use objc2_avf_audio::{AVEncoderBitRateKey, AVFormatIDKey, AVNumberOfChannelsKey, AVSampleRateKey};
use objc2_core_audio_types::{
    kAudioFormatFlagIsBigEndian, kAudioFormatFlagIsFloat, kAudioFormatFlagIsNonInterleaved, kAudioFormatLinearPCM,
    kAudioFormatMPEG4AAC,
};
use objc2_core_foundation::{CFRange, CFRetained};
use objc2_core_media::{
    CMAudioFormatDescriptionGetStreamBasicDescription, CMSampleBuffer, CMSampleTimingInfo, CMTime, CMTimeFlags,
};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRow,
    CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferGetHeight, CVPixelBufferGetHeightOfPlane,
    CVPixelBufferGetPixelFormatType, CVPixelBufferGetWidth, CVPixelBufferPool,
};
use objc2_foundation::{NSDictionary, NSNumber, NSString, NSURL};

use super::*;
use crate::capture::{ColorMatrix, Locked, PixelLayout, SampleTap};
use crate::encoder::{Counts, Feed, KeySchedule, RecordingTap, Route, Spec, Track};
use crate::inset::{self, Want};
use crate::replay::{self, Kind, Ring, Sink};

// The content type the replay buffer's writer is made from lives in this framework.
#[link(name = "UniformTypeIdentifiers", kind = "framework")]
extern "C" {}

pub struct Writer {
    writer: Retained<AVAssetWriter>,
    /// Takes the feed's compressed frames as they are.
    video: Retained<AVAssetWriterInput>,
    audio: Option<Retained<AVAssetWriterInput>>,
    /// The encoder whose frames this writer packages.
    feed: Arc<Feed>,
    role: Role,
    /// Frames handed to the encoder for a recording and not yet back.
    in_flight: Arc<AtomicU32>,
    /// The next frame must be a keyframe: the first of a recording, and
    /// the first after a pause, which nothing before it in the file leads up to.
    needs_key: bool,
    /// When the replay buffer's fragments begin.
    keys: Option<KeySchedule>,
    start: CMTime,
    /// Time of the newest picture handed to the encoder, in seconds on the capture clock.
    last_video: f64,
    /// Which stretches of the capture clock are in the file.
    timeline: Timeline<CMTime>,
    /// Time of the newest picture seen, written or not.
    seen_video: f64,
    /// When the newest sound ended, on the same clock.
    heard: f64,
    /// Sound waiting for the picture to pass it. See `hold`.
    held: VecDeque<CFRetained<CMSampleBuffer>>,
    /// The file, or empty for the replay buffer's writer.
    path: PathBuf,
    /// The replay buffer's second writer, which `audio` then belongs to.
    /// See `replay.rs` for why its sound cannot go through the first.
    sound: Option<Retained<AVAssetWriter>>,
    /// Where the replay buffer's writers send their output. A writer holds
    /// its own weakly, so they are kept here.
    _sinks: Vec<Retained<Sink>>,
}

/// What a writer is for, which is where it sits on its feed.
#[derive(Clone, Copy, PartialEq)]
enum Role {
    /// A recording, and its number.
    Recording(u32),
    /// The replay buffer, and its number.
    Replay(u8),
}

/// Where a writer's output goes.
enum Output {
    File(PathBuf),
    /// To memory a second at a time, for the replay buffer. The time is
    /// where the seconds are counted from: that of a frame no later than
    /// the first one written.
    Memory(Arc<Ring>, CMTime),
}

/// How long to hold a file back while the sound's format is still unknown.
const FORMAT_WAIT: Duration = Duration::from_millis(700);

/// What Settings says under the codecs.
pub const H264_NOTE: &str = "Plays everywhere. Drops frames at 1440p120 and 4K60.";
pub const HEVC_NOTE: &str = "Smaller files, no dropped frames. Needs a recent player.";

impl Time for CMTime {
    const ZERO: Self = CMTime { value: 0, timescale: 1, flags: CMTimeFlags::Valid, epoch: 0 };

    fn seconds(self) -> f64 {
        // SAFETY: reading a plain time value.
        unsafe { CMTime::seconds(self) }
    }
    fn plus(self, other: Self) -> Self {
        // SAFETY: arithmetic on plain time values.
        unsafe { self.add(other) }
    }
    fn minus(self, other: Self) -> Self {
        // SAFETY: arithmetic on plain time values.
        unsafe { self.subtract(other) }
    }
    fn is_zero(self) -> bool {
        self.value == 0
    }
}

// SAFETY: the writer has one user at a time, but for its video input. While
// recording it sits behind the recorder's mutex; `stop` takes it out of there
// before finishing it, and from then on the completion handler is its only
// owner. The video input is also held by the feed's taps, where the encoder's
// thread appends to it under the taps' mutex; the writer itself touches that
// input only to close it, after `detach` has taken it off the feed.
unsafe impl Send for Writer {}

/// Where a thread leaves what it opened, for the capture queue to pick up.
type Opened<T> = Arc<Mutex<Option<Result<T, String>>>>;

/// Close the file and report how it went.
fn finish(mut w: Writer, done: Done) {
    // No more frames will come, so nothing queued has a pause still to wait for.
    w.release(f64::INFINITY, HELD_BLOCKS);
    // Off the feed first, so no frame arrives after the track is closed.
    w.detach();
    // SAFETY: the caller took the writer out of the recorder's state, so nothing else can reach it.
    unsafe {
        w.video.markAsFinished();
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

/// The same sound or compressed frame, `cut` earlier. The samples themselves are shared.
pub(crate) fn moved_earlier(sample: &CMSampleBuffer, cut: CMTime) -> Option<CFRetained<CMSampleBuffer>> {
    // SAFETY: reading a constant the framework never changes.
    let invalid = unsafe { objc2_core_media::kCMTimeInvalid };
    let mut timing = CMSampleTimingInfo { duration: invalid, presentationTimeStamp: invalid, decodeTimeStamp: invalid };
    let mut out: *mut CMSampleBuffer = std::ptr::null_mut();
    // SAFETY: `timing` and `out` are valid places for the results; uncompressed sound has one timing
    // entry for the whole buffer, and a compressed frame is one sample. On success the copy is an
    // owned reference, which `CFRetained` takes over.
    unsafe {
        if sample.sample_timing_info(0, NonNull::from(&mut timing)) != 0 {
            return None;
        }
        timing.presentationTimeStamp = timing.presentationTimeStamp.subtract(cut);
        if timing.decodeTimeStamp.flags.contains(objc2_core_media::CMTimeFlags::Valid) {
            timing.decodeTimeStamp = timing.decodeTimeStamp.subtract(cut);
        }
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

    /// Take in a block of capture sound and queue it, if the file has sound.
    ///
    /// Nothing is written yet. Sound and picture for the same moment arrive
    /// in either order, and a pause is only placed once its frame arrives,
    /// so a block waits in `held` until the picture has passed it. Only
    /// then is it certain which of its samples the file keeps.
    fn hold(&mut self, sample: &CMSampleBuffer) {
        if self.audio.is_none() {
            return;
        }
        let (_, ends) = span_of(sample);
        self.heard = ends;
        // Sound from before the first picture never reaches the file.
        if ends <= self.timeline.spans[0].from {
            return;
        }
        if self.held.len() >= HELD_BLOCKS {
            // The picture has stalled. Place the oldest block as things stand.
            self.release(f64::INFINITY, 1);
        }
        // SAFETY: the reference is live, and retaining it keeps it so for as long as it is queued.
        self.held.push_back(unsafe { CFRetained::retain(NonNull::from(sample)) });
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

/// The replay buffer while it runs: a writer that encodes to memory, and
/// the ring its output lands in.
pub struct Buffer {
    writer: Writer,
    ring: Arc<Ring>,
    /// Width, height and pixel format of the frames it was opened for.
    size: (usize, usize, u32),
    /// The sound's format was known when it opened. If not, it has no
    /// sound track, and starts again once the format is known.
    knew_sound: bool,
}

impl Drop for Buffer {
    fn drop(&mut self) {
        self.ring.close();
        self.writer.cancel();
    }
}

/// A buffer whose encoder is being opened on a thread of its own, and the
/// frame size it is for. Opening takes a few hundred milliseconds the
/// first time, which the capture queue cannot spare.
type Opening = (Arc<Mutex<Option<Result<Buffer, String>>>>, (usize, usize, u32));

/// What only the Mac's recorder needs to remember.
#[derive(Default)]
pub struct System {
    /// Number recordings and replay buffers, so a frame still in the
    /// encoder when one ends cannot land in the next.
    recordings: AtomicU32,
    buffers: AtomicU32,
    /// Sample rate and channel count of the capture's sound, learned while
    /// idle so a recording never has to wait to find out.
    audio_format: Mutex<Option<(f64, u32)>>,
    /// Frame size the encoder was last warmed up for.
    warmed: Mutex<Option<(usize, usize)>>,
}

impl Platform for System {
    type Time = CMTime;
    // Not the pixel format, which the encoder converts by itself.
    type Shape = (usize, usize);
    type Recording = Writer;
    type Opening = Opened<Arc<Feed>>;
    type Buffer = Buffer;
    type BufferOpening = Opening;
    type Tape = Ring;
    const CLOSE_BEFORE_EXIT: bool = false;

    fn shape(writer: &Writer) -> (usize, usize) {
        (writer.feed.spec.w, writer.feed.spec.h)
    }
    fn timeline(writer: &mut Writer) -> &mut Timeline<CMTime> {
        &mut writer.timeline
    }
    fn resumed(writer: &mut Writer) {
        writer.resumed();
    }
    fn failure(writer: &Writer) -> Option<String> {
        writer.failed().then(|| writer.failure())
    }
    fn end(_: &mut Writer) {}
    fn settled(writer: &Writer) -> bool {
        writer.caught_up() && writer.whole()
    }
    fn finish(writer: Writer, done: Done) {
        finish(writer, done);
    }

    fn tape(buffer: &Buffer) -> &Arc<Ring> {
        &buffer.ring
    }
    fn seen(buffer: &Buffer) -> f64 {
        buffer.writer.seen_video
    }
    fn close(buffer: Buffer) {
        drop(buffer);
    }

    fn set_keep(ring: &Ring, seconds: u32) {
        ring.set_keep(seconds);
    }
    fn held(ring: &Ring) -> Held {
        ring.held()
    }
    fn oldest(ring: &Ring) -> f64 {
        ring.oldest()
    }
    fn save(ring: &Ring, upto: f64, last: f64, frame: f64, path: &Path) -> Result<f64, String> {
        replay::save(ring, upto, last, frame, path)
    }
}

fn any<T: AsRef<AnyObject> + ?Sized>(t: &T) -> &AnyObject {
    t.as_ref()
}

fn dict(pairs: &[(&NSString, &AnyObject)]) -> Retained<NSDictionary<NSString, AnyObject>> {
    let keys: Vec<&NSString> = pairs.iter().map(|p| p.0).collect();
    let values: Vec<&AnyObject> = pairs.iter().map(|p| p.1).collect();
    NSDictionary::from_slices(&keys, &values)
}

/// The stream a recording or a replay buffer of these frames wants.
fn spec_of(
    (w, h, format): (usize, usize, u32),
    fps: f64,
    codec: Codec,
    quality: Quality,
    display_aspect: Option<f64>,
) -> Spec {
    let hevc = uses_hevc(codec, w, h, fps);
    Spec {
        w,
        h,
        format,
        fps,
        hevc,
        bitrate: bitrate(w, h, fps, hevc, quality),
        pixel_aspect: display_aspect.and_then(|a| pixel_aspect(w, h, a)),
    }
}

impl Writer {
    /// Open a writer for the frames of `feed`. It takes none until it is
    /// attached.
    fn open(
        output: Output,
        feed: Arc<Feed>,
        role: Role,
        audio_format: Option<(f64, u32)>,
        session: Option<CMTime>,
    ) -> Result<Self, String> {
        // SAFETY: AVFoundation calls with live, retained arguments; the dictionary keys are framework
        // constants.
        unsafe {
            let mut sinks = Vec::new();
            // A writer that hands its output to a delegate a second at a time, in place of a file.
            let mut to_memory = |ring: &Arc<Ring>, counted_from: CMTime, kind: Kind| -> Result<_, String> {
                // Such a writer is made from a content type. The file type constant is that
                // type's identifier.
                let mpeg4: Option<Retained<AnyObject>> =
                    msg_send![objc2::class!(UTType), typeWithIdentifier: AVFileTypeMPEG4.unwrap()];
                let mpeg4 = mpeg4.ok_or("No MPEG-4 content type")?;
                let writer: Retained<AVAssetWriter> = msg_send![AVAssetWriter::alloc(), initWithContentType: &*mpeg4];
                writer.setOutputFileTypeProfile(Some(AVFileTypeProfileMPEG4AppleHLS.unwrap()));
                writer.setPreferredOutputSegmentInterval(CMTime::new(replay::FRAGMENT_SECONDS, 1));
                writer.setInitialSegmentStartTime(counted_from);
                let sink = Sink::new(ring.clone(), kind);
                writer.setDelegate(Some(ProtocolObject::from_ref(&*sink)));
                sinks.push(sink);
                Ok(writer)
            };
            let writer = match &output {
                Output::File(path) => {
                    let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
                    AVAssetWriter::assetWriterWithURL_fileType_error(&url, AVFileTypeMPEG4.unwrap())
                        .map_err(|e| e.localizedDescription().to_string())?
                }
                Output::Memory(ring, counted_from) => to_memory(ring, *counted_from, Kind::Picture)?,
            };
            // The replay buffer's sound goes to a writer of its own.
            let sound = match (&output, audio_format) {
                (Output::Memory(ring, counted_from), Some(_)) => Some(to_memory(ring, *counted_from, Kind::Sound)?),
                _ => None,
            };
            // No settings: the frames arrive compressed and are written as they are. What they
            // are, the writer is told from the feed.
            let video = AVAssetWriterInput::assetWriterInputWithMediaType_outputSettings_sourceFormatHint(
                AVMediaTypeVideo.unwrap(),
                None,
                Some(feed.format()),
            );
            video.setExpectsMediaDataInRealTime(true);
            if matches!(output, Output::Memory(..)) {
                // Fragments time the picture in 600ths of a second unless told otherwise, which
                // would move each frame up to 0.8 ms from where the sound has it.
                video.setMediaTimeScale(90_000);
            }
            if !writer.canAddInput(&video) {
                return Err("The file cannot take the encoder's frames".into());
            }
            writer.addInput(&video);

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
                let writer = sound.as_ref().unwrap_or(&writer);
                if writer.canAddInput(&input) {
                    writer.addInput(&input);
                    audio = Some(input);
                }
            }

            for writer in [Some(&writer), sound.as_ref()].into_iter().flatten() {
                if !writer.startWriting() {
                    return Err(writer
                        .error()
                        .map(|e| e.localizedDescription().to_string())
                        .unwrap_or_else(|| "Could not start writing".into()));
                }
                if let Some(start) = session {
                    writer.startSessionAtSourceTime(start);
                }
            }
            let start = session.unwrap_or(objc2_core_media::kCMTimeZero);
            Ok(Self {
                writer,
                video,
                audio,
                feed,
                role,
                in_flight: Default::default(),
                needs_key: true,
                keys: match &output {
                    Output::Memory(_, counted_from) => Some(KeySchedule::new(*counted_from, replay::FRAGMENT_SECONDS)),
                    Output::File(_) => None,
                },
                start,
                // SAFETY: reading a plain time value.
                last_video: start.seconds(),
                timeline: Timeline::new(start),
                // SAFETY: reading a plain time value.
                seen_video: start.seconds(),
                heard: f64::NEG_INFINITY,
                // Full size from the start: the capture queue never grows it.
                held: VecDeque::with_capacity(HELD_BLOCKS),
                path: match &output {
                    Output::File(path) => path.clone(),
                    Output::Memory(..) => PathBuf::new(),
                },
                sound,
                _sinks: sinks,
            })
        }
    }

    /// Open the encoder and a file once and throw both away. The first of
    /// each a process opens costs several hundred milliseconds of set-up,
    /// and the first frame finds the encoder not ready; both are paid here,
    /// before anyone presses record.
    fn warm_up(size: (usize, usize, u32), fps: f64, audio_format: Option<(f64, u32)>) {
        let path = std::env::temp_dir().join(format!("nightport-warm-{}.mp4", std::process::id()));
        let _ = std::fs::remove_file(&path);
        let began = Instant::now();
        // SAFETY: reading a constant the framework never changes.
        let zero = unsafe { objc2_core_media::kCMTimeZero };
        let spec = spec_of(size, fps, Codec::default(), Quality::default(), None);
        let opened = Feed::open(spec, zero, Counts::default()).and_then(|feed| {
            Self::open(Output::File(path.clone()), feed, Role::Recording(0), audio_format, Some(zero))
        });
        match opened {
            Ok(writer) => writer.cancel(),
            Err(e) => log::warn!("encoder warm-up: {e}"),
        }
        let _ = std::fs::remove_file(&path);
        log::info!("encoder warmed for {}x{} in {} ms", size.0, size.1, began.elapsed().as_millis());
    }

    /// The file's writer, and the replay buffer's second.
    fn writers(&self) -> impl Iterator<Item = &Retained<AVAssetWriter>> {
        std::iter::once(&self.writer).chain(&self.sound)
    }

    /// True if a writer has failed or the encoder has stopped.
    fn failed(&self) -> bool {
        // SAFETY: status reads on live writers, safe from any thread.
        self.writers().any(|w| unsafe { w.status() } == AVAssetWriterStatus::Failed) || self.feed.stopped()
    }

    /// Throw away what was written. Waits for the writers' own threads.
    fn cancel(&self) {
        self.detach();
        for writer in self.writers() {
            // SAFETY: a live writer whose inputs nothing else is using: the caller owns it.
            unsafe { writer.cancelWriting() };
        }
    }

    /// Start a writer that was opened without a first frame, at the frame
    /// taken at `pts`.
    fn begin(&mut self, pts: CMTime) {
        for writer in self.writers() {
            // SAFETY: a live writer that has started writing and has no session yet.
            unsafe { writer.startSessionAtSourceTime(pts) };
        }
        // SAFETY: reading a plain time value.
        let at = unsafe { pts.seconds() };
        (self.start, self.last_video, self.seen_video) = (pts, at, at);
        self.timeline = Timeline::new(pts);
    }

    /// Why the writer failed, in the system's words.
    fn failure(&self) -> String {
        // SAFETY: error reads on live writers, safe from any thread.
        self.writers()
            .find_map(|w| unsafe { w.error() })
            .map(|e| e.localizedDescription().to_string())
            .unwrap_or_else(|| "Encoder stopped".into())
    }

    /// True once the sound has reached the last picture, or if there is none.
    fn caught_up(&self) -> bool {
        self.audio.is_none() || self.heard >= self.last_video
    }

    /// True once every frame handed to the encoder for this recording has come back.
    fn whole(&self) -> bool {
        self.in_flight.load(Ordering::Relaxed) == 0
    }

    /// Start taking the feed's frames.
    fn attach(&self) {
        let track = Track::new(self.video.clone());
        let mut taps = self.feed.taps();
        match self.role {
            Role::Recording(id) => {
                // Room for a few pauses up front, as in the timeline.
                let mut cuts = Vec::with_capacity(16);
                cuts.push(self.timeline.last().cut);
                taps.recording = Some(RecordingTap { id, track, cuts, in_flight: self.in_flight.clone() });
            }
            Role::Replay(id) => taps.replay = Some((id, track)),
        }
    }

    /// Stop taking the feed's frames. Harmless when not attached.
    fn detach(&self) {
        match self.role {
            Role::Recording(id) => self.feed.release_recording(id),
            Role::Replay(id) => self.feed.release_replay(id),
        }
    }

    /// A pause has ended in the timeline: the frames from here on go in
    /// earlier by all that was left out, and begin with a keyframe.
    fn resumed(&mut self) {
        if let (Role::Recording(id), Some(tap)) = (self.role, &mut self.feed.taps().recording) {
            if tap.id == id {
                tap.cuts.push(self.timeline.last().cut);
            }
        }
        self.needs_key = true;
    }

    /// Where this writer sits on its feed, for the frame about to go in.
    fn route(&self) -> Route {
        match self.role {
            Role::Recording(id) => Route { recording: Some((id, self.timeline.spans.len() as u32 - 1)), replay: None },
            Role::Replay(id) => Route { recording: None, replay: Some(id) },
        }
    }

    /// Hand the frame taken at `pts` to the encoder, for this writer and
    /// for `with`, a writer on the same feed, when there is one. False if
    /// the encoder refused it.
    fn send(&mut self, mut with: Option<&mut Writer>, frame: &CVPixelBuffer, pts: CMTime) -> bool {
        let mut route = self.route();
        let mut key = self.claim(pts);
        if let Some(other) = with.as_deref_mut() {
            let theirs = other.route();
            route = Route { recording: route.recording.or(theirs.recording), replay: route.replay.or(theirs.replay) };
            key |= other.claim(pts);
        }
        let taken = self.feed.encode(frame, pts, key, route);
        self.settle(taken, key, pts);
        if let Some(other) = with {
            other.settle(taken, key, pts);
        }
        taken
    }

    /// Count a frame as on its way. True if it must be a keyframe.
    fn claim(&mut self, pts: CMTime) -> bool {
        if matches!(self.role, Role::Recording(_)) {
            self.in_flight.fetch_add(1, Ordering::Relaxed);
        }
        let due = self.keys.as_mut().is_some_and(|keys| keys.due(pts));
        std::mem::take(&mut self.needs_key) || due
    }

    /// Note whether the encoder took the frame that was claimed.
    fn settle(&mut self, taken: bool, key: bool, pts: CMTime) {
        if taken {
            // SAFETY: reading a plain time value.
            self.last_video = unsafe { pts.seconds() };
            return;
        }
        // It will not come back, and a keyframe that was due still is.
        self.needs_key |= key;
        if matches!(self.role, Role::Recording(_)) {
            self.in_flight.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        self.detach();
    }
}

impl RecorderOn<System> {
    pub fn new() -> Arc<Self> {
        Self::with(System::default())
    }

    /// The counters an encoder reports to.
    fn counts(&self) -> Counts {
        Counts {
            written: self.written.clone(),
            skipped: self.skipped.clone(),
            replay_frames: self.replay_frames.clone(),
            replay_skipped: self.replay_skipped.clone(),
        }
    }

    /// Warm the encoder up for frames like `buf`, once per frame size.
    fn warm(&self, buf: &CVPixelBuffer) {
        let size = (CVPixelBufferGetWidth(buf), CVPixelBufferGetHeight(buf));
        let mut warmed = self.system.warmed.lock();
        if *warmed == Some(size) {
            return;
        }
        *warmed = Some(size);
        let (format, audio_format) = (CVPixelBufferGetPixelFormatType(buf), *self.system.audio_format.lock());
        let spawned = std::thread::Builder::new()
            .name("encoder-warm-up".into())
            .spawn(move || Writer::warm_up((size.0, size.1, format), 60.0, audio_format));
        if let Err(e) = spawned {
            log::warn!("encoder warm-up: {e}");
        }
    }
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

impl RecorderOn<System> {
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
    /// The copy comes from the encoder's pool.
    fn with_inset(&self, encoder: &Feed, buf: &CVPixelBuffer) -> Option<CFRetained<CVPixelBuffer>> {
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
        let pool = encoder.pool()?;
        let mut out: *mut CVPixelBuffer = std::ptr::null_mut();
        // SAFETY: `out` is a valid place for the pool to store its result.
        let status = unsafe { CVPixelBufferPool::create_pixel_buffer(None, &pool, NonNull::from(&mut out)) };
        // SAFETY: on success the pool handed back an owned reference, which `CFRetained` takes over.
        let copy = unsafe { CFRetained::from_raw(NonNull::new(out).filter(|_| status == 0)?) };
        if !inset::copy(buf, &copy) {
            return None;
        }
        inset::stamp_buffer(&copy, &image, x, y);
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

impl RecorderOn<System> {
    /// Open the file of a recording that was waiting for its first frame.
    /// It goes on the replay buffer's encoder when that makes the stream
    /// the recording wants. Otherwise it gets an encoder of its own, and a
    /// buffer that was running on another is let go: `open_replay` starts
    /// it again on the recording's, since two encoders at once cost frames.
    fn open_recording(&self, state: &mut State<System>, replay: &mut Replay<System>, buf: &CVPixelBuffer, pts: CMTime) {
        let State::Armed { options, since, opening, .. } = &mut *state else {
            return;
        };
        let audio_format = if options.with_audio { *self.system.audio_format.lock() } else { None };
        // The sound's format is normally known long before the press.
        // If not, give it a moment, so the file can carry a matching track.
        if options.with_audio && audio_format.is_none() && since.elapsed() < FORMAT_WAIT {
            return;
        }
        let size = (CVPixelBufferGetWidth(buf), CVPixelBufferGetHeight(buf), CVPixelBufferGetPixelFormatType(buf));
        let began = Instant::now();
        let spec = spec_of(size, options.fps, options.codec, options.quality, options.display_aspect);
        let shared = replay.buffer.as_ref().map(|buffer| &buffer.writer.feed).filter(|feed| feed.spec == spec).cloned();
        let (feed, on) = match (opening.take(), shared) {
            (Some(slot), _) => {
                let Some(opened) = slot.lock().take() else {
                    *opening = Some(slot);
                    return;
                };
                // The frames changed size while it opened: open another.
                if opened.as_ref().is_ok_and(|feed| feed.spec != spec) {
                    self.later(move || drop(opened));
                    return;
                }
                (opened, "an encoder of its own")
            }
            (None, Some(feed)) => (Ok(feed), "the replay buffer's encoder"),
            (None, None) => {
                if replay.buffer.is_some() {
                    log::info!("replay buffer starts again: the recording asks for a different stream");
                    self.drop_buffer(replay);
                }
                // A buffer still opening would be on an encoder of its own.
                // It starts again on the recording's.
                if let Some(theirs) = replay.opening.take() {
                    self.later(move || drop(theirs));
                }
                // An encoder takes a tenth of a second and more to open, at
                // 4K half a second, and the capture queue must not wait for
                // it. The recording begins with the first frame after.
                let (slot, counts) = (Opened::default(), self.counts());
                let result = slot.clone();
                let spawned = std::thread::Builder::new().name("recording-open".into()).spawn(move || {
                    let began = Instant::now();
                    // Every frame to come is later than the one that asked for it.
                    let feed = Feed::open(spec, pts, counts);
                    log::info!("recording's encoder opened in {} ms", began.elapsed().as_millis());
                    *result.lock() = Some(feed);
                });
                match spawned {
                    Ok(_) => {
                        *opening = Some(slot);
                        return;
                    }
                    Err(e) => (Err(e.to_string()), "an encoder of its own"),
                }
            }
        };
        let State::Armed { path, .. } = std::mem::replace(state, State::Idle) else {
            return;
        };
        let id = self.system.recordings.fetch_add(1, Ordering::Relaxed) % Route::IDS;
        let role = Role::Recording(id);
        // A writer that fails to open must not let the encoder go here, on the capture queue.
        let opened = feed.and_then(|feed| {
            let kept = feed.clone();
            Writer::open(Output::File(path), feed, role, audio_format, Some(pts))
                .inspect_err(|_| self.later(move || drop(kept)))
        });
        match opened {
            Ok(writer) => {
                // SAFETY: reading a plain time value.
                let at = unsafe { pts.seconds() };
                log::info!(
                    "recording opened in {} ms, at {at:.4} s on the capture clock, on {on}",
                    began.elapsed().as_millis()
                );
                writer.attach();
                *state = State::Writing(writer);
            }
            Err(e) => {
                self.cut_short(state, replay, e);
            }
        }
    }

    /// Start the replay buffer when it is wanted and not running, and
    /// start it again when the frames change size. Its writers, and its
    /// encoder, are opened on another thread; the buffer begins with the
    /// first frame after they are ready.
    ///
    /// While a recording is being written the buffer runs on the
    /// recording's encoder and no other, whatever stream the settings now
    /// ask for: two encoders at once cost both frames at the larger
    /// pictures. Once that recording has stopped, a buffer left holding a
    /// stream the settings do not ask for starts again.
    fn open_replay(&self, replay: &mut Replay<System>, state: &State<System>, buf: &CVPixelBuffer, pts: CMTime) {
        let size = (CVPixelBufferGetWidth(buf), CVPixelBufferGetHeight(buf), CVPixelBufferGetPixelFormatType(buf));
        if replay.buffer.as_ref().is_some_and(|buffer| buffer.size != size) {
            self.drop_buffer(replay);
        }
        if let Some(opening) = replay.opening.take_if(|(_, made_for)| *made_for != size) {
            self.later(move || drop(opening));
        }
        let recording = match state {
            State::Writing(writer) => Some(&writer.feed),
            _ => None,
        };
        // A recording about to open may bring an encoder of its own, and
        // the buffer then goes on that one.
        if matches!(state, State::Armed { .. }) && replay.buffer.is_none() && replay.opening.is_none() {
            return;
        }
        let wanted = replay.want.as_ref().map(|w| spec_of(size, w.fps, w.codec, w.quality, w.display_aspect));
        let outlived = |buffer: &Buffer| recording.is_none() && wanted.as_ref() != Some(&buffer.writer.feed.spec);
        if replay.want.is_some() && replay.buffer.as_ref().is_some_and(outlived) {
            log::info!("replay buffer starts again: the recording whose stream it held has stopped");
            self.drop_buffer(replay);
        }
        // The sound's format came after the wait for it ran out, and the
        // buffer opened without a sound track. It starts again with one.
        let silent = replay.buffer.as_ref().is_some_and(|buffer| !buffer.knew_sound);
        if silent && replay.want.as_ref().is_some_and(|w| w.with_audio) && self.system.audio_format.lock().is_some() {
            log::info!("replay buffer starts again: the sound's format is known now");
            self.drop_buffer(replay);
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
                // A recording began while this buffer's encoder was opening, and runs one of
                // its own. This one is let go and the buffer opened again below, on the
                // recording's.
                Ok(buffer) if recording.is_some_and(|feed| !Arc::ptr_eq(feed, &buffer.writer.feed)) => {
                    self.later(move || drop(buffer));
                }
                Ok(mut buffer) => {
                    buffer.writer.begin(pts);
                    // SAFETY: reading a plain time value.
                    buffer.ring.begin(unsafe { pts.seconds() });
                    self.replay_frames.store(0, Ordering::Relaxed);
                    self.replay_skipped.store(0, Ordering::Relaxed);
                    *self.tape.lock() = Some(buffer.ring.clone());
                    buffer.writer.attach();
                    replay.buffer = Some(buffer);
                    return;
                }
                Err(e) => {
                    self.lose_replay(replay, e);
                    return;
                }
            }
        }
        let Some(want) = replay.want.clone() else {
            return;
        };
        let audio_format = if want.with_audio { *self.system.audio_format.lock() } else { None };
        // As for a recording: wait a moment for the sound's format.
        let since = *replay.since.get_or_insert_with(Instant::now);
        if want.with_audio && audio_format.is_none() && since.elapsed() < FORMAT_WAIT {
            return;
        }
        let Some(spec) = wanted else {
            return;
        };
        let shared = recording.cloned();
        let counts = self.counts();
        let id = (self.system.buffers.fetch_add(1, Ordering::Relaxed) % u32::from(Route::BUFFERS)) as u8;
        let slot = Arc::new(Mutex::new(None));
        let result = slot.clone();
        let spawned = std::thread::Builder::new().name("replay-open".into()).spawn(move || {
            let ring = Ring::new(0.0, want.seconds);
            let began = Instant::now();
            let on = if shared.is_some() { "the recording's encoder" } else { "an encoder of its own" };
            // Every frame to come is later than the one that asked for the buffer.
            let feed = shared.map_or_else(|| Feed::open(spec, pts, counts), Ok);
            let opened = feed.and_then(|feed| {
                Writer::open(Output::Memory(ring.clone(), pts), feed, Role::Replay(id), audio_format, None)
            });
            log::info!("replay buffer opened in {} ms, on {on}", began.elapsed().as_millis());
            let knew_sound = audio_format.is_some();
            *result.lock() = Some(opened.map(|writer| Buffer { writer, ring, size, knew_sound }));
        });
        match spawned {
            Ok(_) => replay.opening = Some((slot, size)),
            Err(e) => self.lose_replay(replay, e.to_string()),
        }
    }
}

impl SampleTap for RecorderOn<System> {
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
        self.check_shape(&mut state, &replay, (CVPixelBufferGetWidth(&buf), CVPixelBufferGetHeight(&buf)));
        self.open_recording(&mut state, &mut replay, &buf, pts);
        self.open_replay(&mut replay, &state, &buf, pts);

        // The frame goes to the recording unless it is paused, and to the
        // replay buffer, which never is.
        let mut recording = None;
        // The encoder of a paused recording.
        let mut idle = None;
        if let Some((w, keeps)) = self.follow(&mut state, pts) {
            w.seen_video = at;
            if keeps {
                recording = Some(w);
            } else {
                idle = Some(w.feed.clone());
            }
        }
        let mut buffer = replay.buffer.as_mut().map(|b| &mut b.writer);
        if let Some(w) = buffer.as_deref_mut() {
            w.seen_video = at;
        }
        if recording.is_none() && buffer.is_none() {
            // A paused recording's encoder is kept turning over, on frames
            // that go nowhere. Left idle, it falls behind for a second once
            // frames come again: a 4K60 recording lost one frame in eight
            // there, and the capture queue waited on it long enough to
            // lose sound as well.
            if let Some(feed) = idle.filter(|feed| !feed.behind()) {
                feed.encode(&buf, pts, false, Route { recording: None, replay: None });
            }
            // Nothing is written, so nothing is edited either.
            return false;
        }

        // The screen is told only about an edit that really happened.
        let fixed = self.fix_levels(&buf, decoded);
        // An encoder that is behind skips the frame, before the inset copy
        // is paid for.
        if recording.as_deref().is_some_and(|w| w.feed.behind()) {
            self.skipped.fetch_add(1, Ordering::Relaxed);
            log::debug!("encoder behind at {:.3} s", at - recording.as_deref().map_or(at, |w| w.last_video));
            recording = None;
        }
        if buffer.as_deref().is_some_and(|w| w.feed.behind()) {
            self.replay_skipped.fetch_add(1, Ordering::Relaxed);
            log::debug!("replay buffer's encoder behind at {at:.3} s on the capture clock");
            buffer = None;
        }
        let Some(first) = recording.as_deref().or(buffer.as_deref()) else {
            return fixed;
        };
        // With the inset on, the encoder gets a copy with the webcam drawn
        // in, made once whatever it is for. The original goes on to the
        // screen untouched.
        let composed = self.with_inset(&first.feed, &buf);
        let frame: &CVPixelBuffer = composed.as_deref().unwrap_or(&buf);
        // One encoder for both, and the frame is encoded once.
        // `open_recording` and `open_replay` never leave them on one each;
        // were they, a frame routed to both would reach neither file whole,
        // so each would get the frame from its own.
        let together = matches!((&recording, &buffer), (Some(r), Some(b)) if Arc::ptr_eq(&r.feed, &b.feed));
        let (for_file, for_buffer) = (recording.is_some(), buffer.is_some());
        let (filed, buffered) = match (recording, buffer) {
            (Some(r), Some(b)) if together => {
                let taken = r.send(Some(b), frame, pts);
                (taken, taken)
            }
            (r, b) => (r.is_some_and(|w| w.send(None, frame, pts)), b.is_some_and(|w| w.send(None, frame, pts))),
        };
        // A frame the encoder takes is counted when it comes back. One it
        // refuses never does, so it is counted here.
        if for_file && !filed {
            self.skipped.fetch_add(1, Ordering::Relaxed);
            log::debug!("encoder refused the frame at {at:.3} s on the capture clock");
        }
        if for_buffer && !buffered {
            self.replay_skipped.fetch_add(1, Ordering::Relaxed);
        }
        let lost = replay
            .buffer
            .as_ref()
            .map(|b| &b.writer)
            .filter(|w| w.feed.take_trouble() && w.failed())
            .map(Writer::failure);
        if let Some(reason) = lost {
            self.lose_replay(&mut replay, reason);
        }
        fixed
    }

    fn audio(&self, sample: &CMSampleBuffer) {
        let mut state = self.state.lock();
        let mut replay = self.replay.lock();
        let buffer = replay.buffer.as_mut().map(|b| &mut b.writer).filter(|w| w.wants(sample));
        let recording = match &*state {
            State::Writing(w) | State::Draining { recording: w, .. } => w.wants(sample),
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
                        *self.system.audio_format.lock() = Some(((*asbd).mSampleRate, (*asbd).mChannelsPerFrame));
                    }
                }
            },
            State::Writing(w) => {
                w.hold(sample);
                w.release(w.seen_video, HELD_BLOCKS);
            }
            // No more frames are coming, so nothing has to wait, and sound
            // that has reached the last picture is enough.
            State::Draining { recording: w, .. } => {
                if !w.caught_up() {
                    w.hold(sample);
                    w.release(f64::INFINITY, HELD_BLOCKS);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NV12: u32 = u32::from_be_bytes(*b"420v");

    /// A few frames of light noise over mid grey, `w` bytes a row for a
    /// frame and a half of rows. Taken in turn, no frame predicts the next,
    /// so the encoder spends every bit it is allowed.
    fn noise(w: usize, h: usize) -> Vec<Vec<u8>> {
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        (0..7)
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
            .collect()
    }

    /// A frame from the feed's pool, filled from `source`.
    fn frame_of(feed: &Feed, source: &[u8], w: usize) -> CFRetained<CVPixelBuffer> {
        // SAFETY: the buffer comes fresh from the pool and is locked while its planes are filled
        // within their strides.
        unsafe {
            let pool = feed.pool().expect("pool");
            let mut out = std::ptr::null_mut();
            CVPixelBufferPool::create_pixel_buffer(None, &pool, NonNull::from(&mut out));
            let frame = CFRetained::from_raw(NonNull::new(out).expect("buffer"));
            let lock = Locked::write(&frame).expect("lock");
            for plane in 0..2 {
                let stride = CVPixelBufferGetBytesPerRowOfPlane(&frame, plane);
                let rows = CVPixelBufferGetHeightOfPlane(&frame, plane);
                let base = CVPixelBufferGetBaseAddressOfPlane(&frame, plane) as *mut u8;
                for y in 0..rows {
                    let row = std::slice::from_raw_parts_mut(base.add(y * stride), w);
                    row.copy_from_slice(&source[y * w..(y + 1) * w]);
                }
            }
            drop(lock);
            frame
        }
    }

    /// Send a frame as the capture queue would, but waiting for an encoder
    /// that is behind rather than skipping: a test has no clock to keep.
    fn send(w: &mut Writer, with: Option<&mut Writer>, frame: &CVPixelBuffer, pts: CMTime) {
        while w.feed.behind() {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(w.send(with, frame, pts));
    }

    /// Wait for the encoder to hand back everything a recording was sent, then close its file.
    fn close(writer: Writer) -> PathBuf {
        let waited = Instant::now();
        while !writer.whole() && waited.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(writer.whole(), "frames still in the encoder");
        let (tx, rx) = std::sync::mpsc::channel();
        let done: Done = Box::new(move |r| drop(tx.send(r)));
        finish(writer, done);
        rx.recv_timeout(Duration::from_secs(20)).expect("finished").expect("file is whole")
    }

    fn scratch(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("nightport-{name}-{}.mp4", std::process::id()));
        let _ = std::fs::remove_file(&path);
        path
    }

    fn frames(n: i64, fps: i32) -> CMTime {
        // SAFETY: making a plain time value.
        unsafe { CMTime::new(n, fps) }
    }

    fn video_media() -> &'static objc2_av_foundation::AVMediaType {
        // SAFETY: reading a constant the framework never changes.
        unsafe { AVMediaTypeVideo.unwrap() }
    }

    fn audio_media() -> &'static objc2_av_foundation::AVMediaType {
        // SAFETY: as above.
        unsafe { AVMediaTypeAudio.unwrap() }
    }

    /// How many samples a track of a file has, how far apart the first and
    /// the last of them are, and the widest gap between two.
    fn read_back(path: &Path, media: &objc2_av_foundation::AVMediaType) -> (usize, f64, f64) {
        // SAFETY: AVFoundation calls on a finished local file, from this thread alone.
        unsafe {
            let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
            let asset = objc2_av_foundation::AVURLAsset::URLAssetWithURL_options(&url, None);
            let reader = objc2_av_foundation::AVAssetReader::assetReaderWithAsset_error(&asset).expect("reader");
            #[allow(deprecated)]
            let track = asset.tracksWithMediaType(media).firstObject().expect("track");
            let output = objc2_av_foundation::AVAssetReaderTrackOutput::assetReaderTrackOutputWithTrack_outputSettings(
                &track, None,
            );
            reader.addOutput(&output);
            assert!(reader.startReading());
            let (mut count, mut first, mut last, mut widest) = (0, f64::NAN, f64::NAN, 0.0f64);
            while let Some(sample) = output.copyNextSampleBuffer() {
                if sample.num_samples() == 0 {
                    continue;
                }
                let at = sample.presentation_time_stamp().seconds();
                if count == 0 {
                    first = at;
                } else {
                    widest = widest.max(at - last);
                }
                (count, last) = (count + 1, at);
            }
            (count, last - first, widest)
        }
    }

    /// How long a track of a file is, in seconds.
    fn length_of(path: &Path, media: &objc2_av_foundation::AVMediaType) -> f64 {
        // SAFETY: AVFoundation calls on a finished local file, from this thread alone.
        unsafe {
            let url = NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
            let asset = objc2_av_foundation::AVURLAsset::URLAssetWithURL_options(&url, None);
            #[allow(deprecated)]
            let track = asset.tracksWithMediaType(media).firstObject().expect("track");
            track.timeRange().duration.seconds()
        }
    }

    /// Encodes five seconds of 1080p60 noise at each quality and checks the
    /// files come out near 0.6 : 1 : 1.5. Needs the hardware encoder, so it
    /// is not part of the ordinary run:
    /// `cargo test --release -- --ignored --nocapture quality_reaches_the_file`.
    #[test]
    #[ignore]
    fn quality_reaches_the_file() {
        let (w, h, fps, count) = (1920usize, 1080usize, 60.0, 300);
        let noise = noise(w, h * 3 / 2);
        let encode = |quality: Quality| -> f64 {
            let path = scratch(&format!("quality-{quality:?}"));
            let spec = spec_of((w, h, NV12), fps, Codec::H264, quality, None);
            let feed = Feed::open(spec, frames(-1, 60), Counts::default()).expect("encoder opens");
            let mut writer =
                Writer::open(Output::File(path.clone()), feed, Role::Recording(1), None, Some(frames(0, 60)))
                    .expect("writer opens");
            writer.attach();
            for i in 0..count {
                let frame = frame_of(&writer.feed, &noise[i as usize % noise.len()], w);
                send(&mut writer, None, &frame, frames(i, 60));
            }
            close(writer);
            let bits = std::fs::metadata(&path).expect("file").len() as f64 * 8.0;
            let _ = std::fs::remove_file(&path);
            bits / (count as f64 / fps)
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
        let ring = Ring::new(0.0, length);
        let spec = spec_of((w, h, NV12), fps as f64, Codec::Auto, Quality::Standard, None);
        let feed = Feed::open(spec, frames(-1, 60), Counts::default()).expect("encoder opens");
        let output = Output::Memory(ring.clone(), frames(0, 60));
        let mut writer = Writer::open(output, feed, Role::Replay(0), None, Some(frames(0, 60))).expect("writer opens");
        writer.attach();
        let noise = noise(w, h * 3 / 2);
        let mut held_at = Vec::new();
        for i in 0..fps * 150 {
            let frame = frame_of(&writer.feed, &noise[i as usize % noise.len()], w);
            send(&mut writer, None, &frame, frames(i, 60));
            if i % (fps * 10) == 0 && i > 0 {
                // Let the fragment that just closed arrive.
                std::thread::sleep(Duration::from_millis(300));
                let held = ring.held();
                println!("{:>3} s in: {:.1} s held, {:.1} MB", i / fps, held.seconds, held.bytes as f64 / 1e6);
                held_at.push((i / fps, held));
            }
        }
        writer.cancel();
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

    /// Twelve seconds of 4K60 through one encoder with the replay buffer
    /// on throughout and a recording from 3 s to 10 s, paused from 5 s to
    /// 6 s. The buffer must get every frame, the recording every frame
    /// outside its pause, and both must be whole files that begin where
    /// they should. Needs the hardware encoder:
    /// `cargo test --release -- --ignored --nocapture one_encoder_feeds_a_recording_and_the_replay_buffer`.
    #[test]
    #[ignore]
    fn one_encoder_feeds_a_recording_and_the_replay_buffer() {
        let (w, h, fps) = (3840usize, 2160usize, 60i64);
        let counts = Counts::default();
        let count = |c: &AtomicU32| c.load(Ordering::Relaxed);
        let ring = Ring::new(0.0, 15);
        let spec = spec_of((w, h, NV12), fps as f64, Codec::Auto, Quality::Standard, None);
        let feed = Feed::open(spec, frames(-1, 60), counts.clone()).expect("encoder opens");
        let output = Output::Memory(ring.clone(), frames(0, 60));
        let mut buffer = Writer::open(output, feed.clone(), Role::Replay(0), Some((48_000.0, 2)), None).expect("opens");
        buffer.begin(frames(0, 60));
        buffer.attach();
        let path = scratch("shared");
        let noise = noise(w, h * 3 / 2);
        let mut recording: Option<Writer> = None;
        // Odd frame numbers, so nothing lines up with the buffer's keyframes by luck.
        let (starts, pauses, resumes, stops) = (3 * fps + 7, 5 * fps + 11, 6 * fps + 13, 10 * fps + 17);
        for i in 0..fps * 12 {
            let pts = frames(i, 60);
            if i == starts {
                let file = Output::File(path.clone());
                let writer = Writer::open(file, feed.clone(), Role::Recording(1), None, Some(pts)).expect("file opens");
                writer.attach();
                recording = Some(writer);
            }
            if let Some(writer) = recording.as_mut() {
                if writer.timeline.follow((pauses..resumes).contains(&i), pts).is_some() {
                    writer.resumed();
                }
            }
            if i == stops {
                close(recording.take().expect("a recording"));
            }
            let frame = frame_of(&feed, &noise[i as usize % noise.len()], w);
            let paused = (pauses..resumes).contains(&i);
            send(&mut buffer, recording.as_mut().filter(|_| !paused), &frame, pts);
        }
        // Let the last frames and the last whole fragment arrive.
        let waited = Instant::now();
        while count(&counts.replay_frames) + count(&counts.replay_skipped) < 720 && waited.elapsed().as_secs() < 5 {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(500));
        println!(
            "buffer {} frames, {} skipped; recording {} frames, {} skipped; {:.1} s held",
            count(&counts.replay_frames),
            count(&counts.replay_skipped),
            count(&counts.written),
            count(&counts.skipped),
            ring.held().seconds
        );
        assert_eq!((count(&counts.replay_frames), count(&counts.replay_skipped)), (720, 0));
        let recorded = (stops - starts) - (resumes - pauses);
        assert_eq!((i64::from(count(&counts.written)), count(&counts.skipped)), (recorded, 0));
        // The buffer's fragments are still a second each: eleven whole ones by now.
        assert!((11.0..=12.0).contains(&ring.held().seconds), "{:?}", ring.held());

        // A clip of the last five seconds, cut across the end of the recording.
        let clip = scratch("shared-clip");
        let upto = 10.5;
        let length = replay::save(&ring, upto, 5.0, 1.0 / fps as f64, &clip).expect("a clip");
        assert!((4.4..=5.0).contains(&length), "{length}");
        buffer.cancel();

        // Both files, read back: every frame is there, the recording opens on a keyframe at
        // its first frame and plays straight through its pause.
        let (count, span, widest) = read_back(&path, video_media());
        println!("recording: {count} frames over {span:.4} s, widest gap {widest:.4} s");
        assert_eq!(count as i64, recorded);
        assert!((span - (recorded - 1) as f64 / fps as f64).abs() < 1e-3, "{span}");
        assert!(widest < 1.5 / fps as f64, "{widest}");
        let (count, span, widest) = read_back(&clip, video_media());
        println!("clip: {count} frames over {span:.4} s, widest gap {widest:.4} s");
        assert_eq!(count, (length * fps as f64).round() as usize);
        assert!(widest < 1.5 / fps as f64, "{widest}");
        let _ = (std::fs::remove_file(&path), std::fs::remove_file(&clip));
    }

    /// A frame as the capture hands it over.
    fn captured(format: u32, w: usize, h: usize, seed: usize, pts: CMTime) -> CFRetained<CMSampleBuffer> {
        // SAFETY: each result goes to a valid place and is an owned reference on success. The buffer
        // is locked while its planes are filled within their strides.
        unsafe {
            let mut out = std::ptr::null_mut();
            objc2_core_video::CVPixelBufferCreate(None, w, h, format, None, NonNull::from(&mut out));
            let frame = CFRetained::from_raw(NonNull::new(out).expect("buffer"));
            let lock = Locked::write(&frame).expect("lock");
            let mut planes = Vec::new();
            if objc2_core_video::CVPixelBufferIsPlanar(&frame) {
                for plane in 0..2 {
                    let size = CVPixelBufferGetBytesPerRowOfPlane(&frame, plane)
                        * CVPixelBufferGetHeightOfPlane(&frame, plane);
                    planes.push((CVPixelBufferGetBaseAddressOfPlane(&frame, plane), size));
                }
            } else {
                planes.push((CVPixelBufferGetBaseAddress(&frame), CVPixelBufferGetBytesPerRow(&frame) * h));
            }
            for (base, size) in planes {
                for (i, v) in std::slice::from_raw_parts_mut(base.cast::<u8>(), size).iter_mut().enumerate() {
                    *v = 100 + (i / 64 + seed * 3) as u8 % 64;
                }
            }
            drop(lock);
            wrapped(&frame, pts)
        }
    }

    /// The same picture, taken at `pts`.
    fn wrapped(frame: &CVPixelBuffer, pts: CMTime) -> CFRetained<CMSampleBuffer> {
        // SAFETY: each result goes to a valid place and is an owned reference on success.
        unsafe {
            let mut described = std::ptr::null();
            objc2_core_media::CMVideoFormatDescriptionCreateForImageBuffer(None, frame, NonNull::from(&mut described));
            let described = CFRetained::from_raw(NonNull::new(described.cast_mut()).expect("description"));
            let invalid = objc2_core_media::kCMTimeInvalid;
            let mut timing =
                CMSampleTimingInfo { duration: invalid, presentationTimeStamp: pts, decodeTimeStamp: invalid };
            let mut sample = std::ptr::null_mut();
            CMSampleBuffer::create_ready_with_image_buffer(
                None,
                frame,
                &described,
                NonNull::from(&mut timing),
                NonNull::from(&mut sample),
            );
            CFRetained::from_raw(NonNull::new(sample).expect("sample"))
        }
    }

    /// A block of `count` frames of stereo sound at 48 kHz, from sample `first`.
    fn heard(first: i64, count: usize) -> CFRetained<CMSampleBuffer> {
        use objc2_core_media::{CMAudioFormatDescriptionCreate, CMBlockBuffer};
        let tone = |i: usize| ((first + i as i64 / 2) as f32 * 0.05).sin() * 0.2;
        let data: Vec<f32> = (0..count * 2).map(tone).collect();
        let bytes = count * 8;
        // SAFETY: each result goes to a valid place and is an owned reference on success. The block
        // owns memory of its own, which `data` is copied into.
        unsafe {
            let mut asbd = objc2_core_audio_types::AudioStreamBasicDescription {
                mSampleRate: 48_000.0,
                mFormatID: kAudioFormatLinearPCM,
                mFormatFlags: kAudioFormatFlagIsFloat | objc2_core_audio_types::kAudioFormatFlagIsPacked,
                mBytesPerPacket: 8,
                mFramesPerPacket: 1,
                mBytesPerFrame: 8,
                mChannelsPerFrame: 2,
                mBitsPerChannel: 32,
                mReserved: 0,
            };
            let mut described = std::ptr::null();
            let (none, nothing) = (std::ptr::null(), std::ptr::null());
            CMAudioFormatDescriptionCreate(
                None,
                NonNull::from(&mut asbd),
                0,
                none,
                0,
                nothing,
                None,
                NonNull::from(&mut described),
            );
            let described = CFRetained::from_raw(NonNull::new(described.cast_mut()).expect("description"));
            let mut block = std::ptr::null_mut();
            let now = objc2_core_media::kCMBlockBufferAssureMemoryNowFlag;
            let memory = std::ptr::null_mut();
            CMBlockBuffer::create_with_memory_block(
                None,
                memory,
                bytes,
                None,
                std::ptr::null(),
                0,
                bytes,
                now,
                NonNull::from(&mut block),
            );
            let block = CFRetained::from_raw(NonNull::new(block).expect("block"));
            let from = NonNull::new(data.as_ptr().cast_mut().cast()).expect("samples");
            CMBlockBuffer::replace_data_bytes(from, &block, 0, bytes);
            let timing = CMSampleTimingInfo {
                duration: CMTime::new(1, 48_000),
                presentationTimeStamp: CMTime::new(first, 48_000),
                decodeTimeStamp: objc2_core_media::kCMTimeInvalid,
            };
            let (size, mut sample) = (8usize, std::ptr::null_mut());
            CMSampleBuffer::create_ready(
                None,
                Some(&block),
                Some(&described),
                count as isize,
                1,
                &timing,
                1,
                &size,
                NonNull::from(&mut sample),
            );
            CFRetained::from_raw(NonNull::new(sample).expect("sample"))
        }
    }

    /// Where a test's file goes: the folder named by `NIGHTPORT_TEST_OUT`,
    /// which keeps it for another program to look at, or a scratch file.
    fn output(name: &str) -> (PathBuf, bool) {
        let Ok(folder) = std::env::var("NIGHTPORT_TEST_OUT") else {
            return (scratch(name), false);
        };
        let path = PathBuf::from(folder).join(format!("{name}.mp4"));
        let _ = std::fs::remove_file(&path);
        (path, true)
    }

    /// Ten seconds of noise at 4K60 and at 1440p120, handed to the recorder
    /// at the pace of a capture with the replay buffer on: the frame path
    /// itself, where the test above drives the writers. Prints the frames
    /// taken and skipped, and how long the calls took. It does not stand in
    /// for a card, whose frames arrive less evenly. Needs the hardware encoder:
    /// `cargo test --release -- --ignored --nocapture the_frame_path_keeps_pace`.
    #[test]
    #[ignore]
    fn the_frame_path_keeps_pace() {
        for (w, h, fps) in [(3840usize, 2160usize, 60i64), (2560, 1440, 120)] {
            let spec = spec_of((w, h, NV12), fps as f64, Codec::Auto, Quality::Standard, None);
            let pool = Feed::open(spec, frames(-1, fps as i32), Counts::default()).expect("encoder opens");
            let pictures: Vec<_> = noise(w, h * 3 / 2).iter().map(|source| frame_of(&pool, source, w)).collect();
            drop(pool);
            let path = scratch(&format!("pace-{h}"));
            let recorder = Recorder::new();
            recorder.set_replay(Some(ReplayOptions {
                seconds: 15,
                with_audio: false,
                fps: fps as f64,
                display_aspect: None,
                codec: Codec::Auto,
                quality: Quality::Standard,
            }));
            let (began, mut took) = (Instant::now(), Vec::new());
            for i in 0..fps * 12 {
                if i == fps * 2 {
                    recorder.start(path.clone(), Options { fps: fps as f64, ..Default::default() });
                }
                let sample = wrapped(&pictures[i as usize % pictures.len()], frames(i, fps as i32));
                let due = Duration::from_micros((i * 1_000_000 / fps) as u64);
                std::thread::sleep(due.saturating_sub(began.elapsed()));
                let called = Instant::now();
                recorder.video(&sample, false);
                took.push(called.elapsed().as_secs_f64() * 1e6);
            }
            let (tx, rx) = std::sync::mpsc::channel();
            recorder.stop(move |r| drop(tx.send(r)));
            assert_eq!(rx.recv_timeout(Duration::from_secs(20)).expect("an answer"), Ok(path.clone()));
            let count = |c: &AtomicU32| c.load(Ordering::Relaxed);
            // The frames of the recording alone, past the opening of either encoder.
            let mut took = took.split_off(fps as usize * 3);
            took.sort_by(f64::total_cmp);
            println!(
                "{h}p{fps}: recording {} written, {} skipped; buffer {} taken, {} skipped; call {:.0} us median, {:.0} us at the 99th percentile, {:.0} us at most",
                count(&recorder.written),
                count(&recorder.skipped),
                count(&recorder.replay_frames),
                count(&recorder.replay_skipped),
                took[took.len() / 2],
                took[took.len() * 99 / 100],
                took[took.len() - 1],
            );
            recorder.set_replay(None);
            let _ = std::fs::remove_file(&path);
        }
    }

    /// Two seconds of one size and one of another, through the recorder and
    /// at the pace of a capture, as when Resolution is changed part way.
    /// The encoder takes frames of the wrong size and scales them, so
    /// nothing but the recorder ends the file there. Needs the hardware
    /// encoder:
    /// `cargo test --release -- --ignored --nocapture a_change_of_resolution_leaves_a_file_that_plays`.
    #[test]
    #[ignore]
    fn a_change_of_resolution_leaves_a_file_that_plays() {
        let (small, large) = ((1280, 720), (1920, 1080));
        for (name, codec, from, to) in [("smaller", Codec::H264, large, small), ("larger", Codec::Hevc, small, large)] {
            let (path, keep) = output(&format!("resized-{name}"));
            let recorder = Recorder::new();
            recorder.start(path.clone(), Options { fps: 60.0, codec, ..Default::default() });
            let (began, mut ended) = (Instant::now(), None);
            for i in 0..180 {
                let (w, h) = if i < 120 { from } else { to };
                recorder.video(&captured(NV12, w, h, i, frames(i as i64, 60)), false);
                ended = ended.or(recorder.take_failure().map(|reason| (i, reason)));
                std::thread::sleep(Duration::from_millis(i as u64 * 1000 / 60).saturating_sub(began.elapsed()));
            }
            assert_eq!(ended, Some((120, "the resolution changed".into())));
            recorder.wait_until_finished(Duration::from_secs(10));
            let (written, skipped) =
                (recorder.written.load(Ordering::Relaxed) as usize, recorder.skipped.load(Ordering::Relaxed));
            let (count, span, widest) = read_back(&path, video_media());
            println!("{name}: {written} written, {skipped} skipped; {count} read over {span:.4} s, gap {widest:.4} s");
            assert_eq!((count, skipped), (written, 0));
            assert!(count > 30 && widest < 1.5 / 60.0, "{count} frames, {widest}");
            if !keep {
                let _ = std::fs::remove_file(&path);
            }
        }
    }

    /// An encoder that stops part way, as `Feed::stopped` tells it, leaves
    /// a file of the frames before. Needs the hardware encoder:
    /// `cargo test --release -- --ignored --nocapture a_stopped_encoder_leaves_a_file_that_plays`.
    #[test]
    #[ignore]
    fn a_stopped_encoder_leaves_a_file_that_plays() {
        let (path, keep) = output("stopped");
        let recorder = Recorder::new();
        recorder.start(path.clone(), Options { fps: 60.0, ..Default::default() });
        let mut sent = 0;
        for i in 0..90 {
            recorder.video(&captured(NV12, 1280, 720, i, frames(i as i64, 60)), false);
            sent += usize::from(matches!(*recorder.state.lock(), State::Writing(_)));
            std::thread::sleep(Duration::from_millis(16));
        }
        if let State::Writing(writer) = &*recorder.state.lock() {
            writer.feed.give_up();
        }
        assert_eq!(recorder.take_failure().as_deref(), Some("Encoder stopped"));
        recorder.wait_until_finished(Duration::from_secs(10));
        let (count, span, _) = read_back(&path, video_media());
        println!("{count} of {sent} frames over {span:.4} s");
        assert!(sent > 30 && count == sent, "{count} of {sent}");
        if !keep {
            let _ = std::fs::remove_file(&path);
        }
    }

    /// Three seconds with sound that runs 40 ms behind the picture, half a
    /// second of them paused, stopped as the button does. Both tracks lose
    /// the pause and end together. Needs the hardware encoder:
    /// `cargo test --release -- --ignored --nocapture sound_and_picture_end_together`.
    #[test]
    #[ignore]
    fn sound_and_picture_end_together() {
        let (path, keep) = output("sound");
        let recorder = Recorder::new();
        let mut blocks = 0;
        let mut listen = |upto: i64| {
            while (blocks + 1) * 480 <= upto {
                recorder.audio(&heard(blocks * 480, 480));
                blocks += 1;
            }
        };
        let began = Instant::now();
        for i in 0..210i64 {
            match i {
                // Half a second of sound first, so that its format is known.
                30 => recorder.start(path.clone(), Options { fps: 60.0, with_audio: true, ..Default::default() }),
                100 => recorder.pause(),
                130 => recorder.resume(),
                _ => {}
            }
            recorder.video(&captured(NV12, 1280, 720, i as usize, frames(i, 60)), false);
            listen(i * 800 - 1920);
            std::thread::sleep(Duration::from_millis(i as u64 * 1000 / 60).saturating_sub(began.elapsed()));
        }
        let (tx, rx) = std::sync::mpsc::channel();
        recorder.stop(move |r| drop(tx.send(r)));
        for late in 0..6 {
            std::thread::sleep(Duration::from_millis(10));
            listen(210 * 800 - 1920 + late * 480);
        }
        assert_eq!(rx.recv_timeout(Duration::from_secs(10)).expect("an answer"), Ok(path.clone()));
        let written = recorder.written.load(Ordering::Relaxed) as usize;
        let (count, _, widest) = read_back(&path, video_media());
        let (picture, sound) = (length_of(&path, video_media()), length_of(&path, audio_media()));
        println!("{written} written, {count} read over {picture:.4} s, gap {widest:.4} s; sound {sound:.4} s");
        assert_eq!((count, recorder.skipped.load(Ordering::Relaxed)), (written, 0));
        assert!(widest < 1.5 / 60.0, "{widest}");
        assert!((sound - picture).abs() < 0.05, "sound {sound}, picture {picture}");
        if !keep {
            let _ = std::fs::remove_file(&path);
        }
    }
}
