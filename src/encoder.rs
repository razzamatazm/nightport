//! The hardware video encoder, and where its output goes.
//!
//! A Mac has one hardware encoder, and it cannot carry two full streams of
//! the larger pictures. So a recording and the replay buffer do not each
//! encode the feed: one `Feed` encodes every frame once and copies the
//! compressed result into whichever writers are attached to it. The
//! writers only package what they are given.
//!
//! A frame goes in on the capture queue and comes out on a thread of the
//! encoder's own a little later. What it was encoded for travels with it
//! as a `Route`, so a frame submitted before a pause, a stop or a new
//! recording still lands where it belongs.

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

use objc2::rc::Retained;
use objc2_av_foundation::AVAssetWriterInput;
use objc2_core_foundation::{kCFBooleanTrue, CFBoolean, CFDictionary, CFRetained, CFString, CFType};
use objc2_core_media::{
    kCMFormatDescriptionColorPrimaries_ITU_R_709_2, kCMFormatDescriptionColorPrimaries_SMPTE_C,
    kCMFormatDescriptionKey_PixelAspectRatioHorizontalSpacing, kCMFormatDescriptionKey_PixelAspectRatioVerticalSpacing,
    kCMFormatDescriptionTransferFunction_ITU_R_709_2, kCMFormatDescriptionYCbCrMatrix_ITU_R_601_4,
    kCMFormatDescriptionYCbCrMatrix_ITU_R_709_2, kCMSampleAttachmentKey_NotSync, kCMVideoCodecType_H264,
    kCMVideoCodecType_HEVC, CMFormatDescription, CMSampleBuffer, CMTime,
};
use objc2_core_video::{
    kCVPixelBufferHeightKey, kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferWidthKey, CVPixelBuffer, CVPixelBufferPool,
};
use objc2_foundation::{NSDictionary, NSNumber, NSString};
use objc2_video_toolbox::{
    kVTCompressionPropertyKey_AllowFrameReordering, kVTCompressionPropertyKey_AverageBitRate,
    kVTCompressionPropertyKey_ColorPrimaries, kVTCompressionPropertyKey_ExpectedFrameRate,
    kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration, kVTCompressionPropertyKey_PixelAspectRatio,
    kVTCompressionPropertyKey_ProfileLevel, kVTCompressionPropertyKey_RealTime,
    kVTCompressionPropertyKey_TransferFunction, kVTCompressionPropertyKey_YCbCrMatrix,
    kVTEncodeFrameOptionKey_ForceKeyFrame, kVTProfileLevel_H264_High_AutoLevel,
    kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder, VTCompressionSession, VTEncodeInfoFlags,
    VTSessionSetProperty,
};
use parking_lot::Mutex;

use crate::capture::ColorMatrix;

/// Everything that decides what the encoder produces. Two writers can
/// share a feed only when they ask for the same one.
#[derive(Clone, PartialEq, Debug)]
pub struct Spec {
    pub w: usize,
    pub h: usize,
    /// Pixel format of the frames that will be handed in.
    pub format: u32,
    pub fps: f64,
    pub hevc: bool,
    pub bitrate: i32,
    /// Shape of a pixel, when the picture is shown at another shape than its pixels.
    pub pixel_aspect: Option<(i32, i32)>,
}

/// What a frame was encoded for. It rides through the encoder with the
/// frame, packed into the one pointer-sized value the encoder carries.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Route {
    /// The recording's number and the span of its timeline the frame falls in.
    pub recording: Option<(u32, u32)>,
    /// The replay buffer's number.
    pub replay: Option<u8>,
}

/// The value carried by the frame that primes the encoder. No route packs to it.
const PRIME: usize = usize::MAX;

impl Route {
    /// Recording numbers run below this.
    pub const IDS: u32 = 1 << 24;
    /// Replay buffer numbers run below this. One bit of the eight under
    /// the recording's number is left clear, which keeps every route
    /// apart from `PRIME`.
    pub const BUFFERS: u8 = 1 << 5;

    fn pack(self) -> usize {
        let (id, span) = self.recording.unwrap_or((0, 0));
        usize::from(self.replay.is_some())
            | usize::from(self.recording.is_some()) << 1
            | ((self.replay.unwrap_or(0) % Self::BUFFERS) as usize) << 2
            | ((id % Self::IDS) as usize) << 8
            | (span as usize) << 32
    }

    fn unpack(tag: usize) -> Self {
        let recording = (tag & 2 != 0).then_some((((tag >> 8) & 0x00ff_ffff) as u32, (tag >> 32) as u32));
        Self { recording, replay: (tag & 1 != 0).then_some(((tag >> 2) as u8) % Self::BUFFERS) }
    }
}

/// Whether a writer can take the next compressed frame. Every frame but a
/// keyframe leans on the one before it, so a writer that joins a stream
/// part way, or misses a frame, takes nothing until a keyframe comes.
#[derive(Debug)]
pub struct Gate {
    awaiting_key: bool,
}

impl Default for Gate {
    fn default() -> Self {
        Self { awaiting_key: true }
    }
}

impl Gate {
    /// True if a frame can go to the writer; `key` says it is a keyframe.
    pub fn admit(&mut self, key: bool) -> bool {
        if key {
            self.awaiting_key = false;
        }
        !self.awaiting_key
    }

    /// The writer did not get a frame it was meant to.
    pub fn lost(&mut self) {
        self.awaiting_key = true;
    }
}

/// When the replay buffer needs a keyframe. Its writer closes a fragment
/// at the first keyframe on or after each whole interval, counted from the
/// time it was told the buffer began, and a writer that is handed
/// compressed frames cannot ask for one itself.
pub struct KeySchedule {
    next: CMTime,
    every: CMTime,
}

impl KeySchedule {
    pub fn new(counted_from: CMTime, seconds: i64) -> Self {
        // SAFETY: making a plain time value.
        Self { next: counted_from, every: unsafe { CMTime::new(seconds, 1) } }
    }

    /// True if the frame taken at `pts` must be a keyframe.
    pub fn due(&mut self, pts: CMTime) -> bool {
        // SAFETY: comparing and adding plain time values.
        unsafe {
            if pts.compare(self.next) < 0 {
                return false;
            }
            while pts.compare(self.next) >= 0 {
                self.next = self.next.add(self.every);
            }
        }
        true
    }
}

/// A Foundation dictionary as the Core Foundation one it also is.
fn bridged(dict: &NSDictionary<NSString, objc2::runtime::AnyObject>) -> &CFDictionary {
    // SAFETY: NSDictionary and CFDictionary are the same object under two names.
    unsafe { &*(dict as *const NSDictionary<NSString, objc2::runtime::AnyObject>).cast::<CFDictionary>() }
}

fn ns(key: &CFString) -> &NSString {
    // SAFETY: NSString and CFString are the same object under two names.
    unsafe { &*(key as *const CFString).cast::<NSString>() }
}

fn object<T>(value: &T) -> &objc2::runtime::AnyObject {
    // SAFETY: only called with Core Foundation and Foundation objects, which are all Objective-C objects.
    unsafe { &*(value as *const T).cast::<objc2::runtime::AnyObject>() }
}

fn dict(
    pairs: &[(&CFString, &objc2::runtime::AnyObject)],
) -> Retained<NSDictionary<NSString, objc2::runtime::AnyObject>> {
    let keys: Vec<&NSString> = pairs.iter().map(|p| ns(p.0)).collect();
    let values: Vec<&objc2::runtime::AnyObject> = pairs.iter().map(|p| p.1).collect();
    NSDictionary::from_slices(&keys, &values)
}

/// True if a compressed frame is a keyframe.
fn is_key(sample: &CMSampleBuffer) -> bool {
    // SAFETY: the array and its first dictionary belong to the sample, which outlives this call.
    // The value under this key, when there is one, is a boolean.
    unsafe {
        let Some(all) = sample.sample_attachments_array(false).filter(|all| all.count() > 0) else {
            return true;
        };
        let first = all.value_at_index(0).cast::<CFDictionary>();
        let key: *const CFString = kCMSampleAttachmentKey_NotSync;
        let not_sync = (*first).value(key.cast()).cast::<CFBoolean>();
        not_sync.is_null() || !(*not_sync).value()
    }
}

type OnFrame = Box<dyn Fn(usize, Option<&CMSampleBuffer>) + Send + Sync>;

/// What the encoder's output callback is given.
struct Shared {
    /// Frames handed in and not yet handed back.
    pending: AtomicU32,
    /// What the first frame said the stream is.
    format: Mutex<Option<CFRetained<CMFormatDescription>>>,
    on_frame: OnFrame,
}

/// How much of the feed may be waiting on the encoder before it counts as
/// behind, in seconds of frames.
///
/// Measured on an M2 Pro at 4K60 and 1440p120: the encoder holds one to
/// four frames when keeping pace and up to ten for its first second. A
/// busy picture can cost it more than a frame's time for a second or two
/// (10 ms for one frame in two at 1440p120), and it then falls behind by
/// a dozen frames and works them off after. The encoder itself holds
/// fourteen and makes its caller wait for room, so the rest wait in a
/// queue of the feed's own, and nothing is skipped until this much is held.
const BEHIND_SECONDS: f64 = 0.4;

/// A frame on its way to the encoder.
struct Job {
    frame: CFRetained<CVPixelBuffer>,
    pts: CMTime,
    key: bool,
    tag: usize,
}

// SAFETY: a pixel buffer may be retained, encoded and released on any thread, and nothing
// writes to this one after the capture queue has handed it over.
unsafe impl Send for Job {}

/// One session of the hardware encoder.
struct Encoder {
    session: CFRetained<VTCompressionSession>,
    shared: Arc<Shared>,
    /// The frame properties that ask for a keyframe, made once.
    key_frame: Retained<NSDictionary<NSString, objc2::runtime::AnyObject>>,
}

// SAFETY: a compression session may be used from any thread. Frames go in from one thread at a
// time, the feed's own once it is open, and the rest of what is held here is immutable once the
// session is open.
unsafe impl Send for Encoder {}
// SAFETY: as above.
unsafe impl Sync for Encoder {}

/// Called by the encoder with each frame it was handed, in order.
unsafe extern "C-unwind" fn output(
    shared: *mut c_void,
    tag: *mut c_void,
    status: i32,
    flags: VTEncodeInfoFlags,
    sample: *mut CMSampleBuffer,
) {
    // SAFETY: `shared` is the pointer given when the session was made, kept alive by the `Encoder`
    // until the session is invalidated. The sample, when there is one, is alive for this call.
    let (shared, sample) = unsafe { (&*shared.cast::<Shared>(), sample.as_ref()) };
    shared.pending.fetch_sub(1, Ordering::Relaxed);
    let sample = sample.filter(|_| status == 0 && !flags.contains(VTEncodeInfoFlags::FrameDropped));
    if tag as usize == PRIME {
        // SAFETY: a plain accessor on a live sample buffer.
        *shared.format.lock() = sample.and_then(|s| unsafe { s.format_description() });
        return;
    }
    (shared.on_frame)(tag as usize, sample);
}

impl Encoder {
    fn open(spec: &Spec, on_frame: OnFrame) -> Result<Self, String> {
        let shared = Arc::new(Shared { pending: AtomicU32::new(0), format: Mutex::new(None), on_frame });
        let set = |session: &VTCompressionSession, key: &CFString, value: &objc2::runtime::AnyObject| {
            let value: *const objc2::runtime::AnyObject = value;
            // SAFETY: a live session; every value passed below is of the type its key takes.
            let status = unsafe { VTSessionSetProperty(session, key, Some(&*value.cast::<CFType>())) };
            if status != 0 {
                log::warn!("encoder would not take {key}: {status}");
            }
        };
        // SAFETY: VideoToolbox calls with live arguments. `shared` outlives the session: see `Drop`.
        unsafe {
            let yes = NSNumber::new_bool(true);
            let hardware = dict(&[(kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder, &yes)]);
            let (nw, nh, nf) =
                (NSNumber::new_i32(spec.w as i32), NSNumber::new_i32(spec.h as i32), NSNumber::new_u32(spec.format));
            let source = dict(&[
                (kCVPixelBufferPixelFormatTypeKey, &nf),
                (kCVPixelBufferWidthKey, &nw),
                (kCVPixelBufferHeightKey, &nh),
            ]);
            let mut out: *mut VTCompressionSession = std::ptr::null_mut();
            let status = VTCompressionSession::create(
                None,
                spec.w as i32,
                spec.h as i32,
                if spec.hevc { kCMVideoCodecType_HEVC } else { kCMVideoCodecType_H264 },
                Some(bridged(&hardware)),
                Some(bridged(&source)),
                None,
                Some(output),
                Arc::as_ptr(&shared).cast_mut().cast(),
                NonNull::from(&mut out),
            );
            let session = NonNull::new(out)
                .filter(|_| status == 0)
                .map(|s| CFRetained::from_raw(s))
                .ok_or_else(|| format!("The encoder would not open ({status})"))?;

            // A live source: the encoder keeps pace rather than looking ahead, and with no
            // B-frames the file is easier to scrub and cut.
            set(&session, kVTCompressionPropertyKey_RealTime, &yes);
            set(&session, kVTCompressionPropertyKey_AllowFrameReordering, &NSNumber::new_bool(false));
            set(&session, kVTCompressionPropertyKey_AverageBitRate, &NSNumber::new_i32(spec.bitrate));
            set(&session, kVTCompressionPropertyKey_ExpectedFrameRate, &NSNumber::new_f64(spec.fps));
            set(&session, kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration, &NSNumber::new_f64(2.0));
            if !spec.hevc {
                set(&session, kVTCompressionPropertyKey_ProfileLevel, object(kVTProfileLevel_H264_High_AutoLevel));
            }
            // Capture cards deliver BT.709 video, or BT.601 below high
            // definition. Saying so in the file stops players from guessing.
            let (primaries, matrix) = match ColorMatrix::assumed(spec.h) {
                ColorMatrix::Bt601 => {
                    (kCMFormatDescriptionColorPrimaries_SMPTE_C, kCMFormatDescriptionYCbCrMatrix_ITU_R_601_4)
                }
                _ => (kCMFormatDescriptionColorPrimaries_ITU_R_709_2, kCMFormatDescriptionYCbCrMatrix_ITU_R_709_2),
            };
            set(&session, kVTCompressionPropertyKey_ColorPrimaries, object(primaries));
            set(
                &session,
                kVTCompressionPropertyKey_TransferFunction,
                object(kCMFormatDescriptionTransferFunction_ITU_R_709_2),
            );
            set(&session, kVTCompressionPropertyKey_YCbCrMatrix, object(matrix));
            // A picture squeezed into the frame is marked as such, so
            // players stretch it back out.
            if let Some((num, den)) = spec.pixel_aspect {
                let (num, den) = (NSNumber::new_i32(num), NSNumber::new_i32(den));
                let shape = dict(&[
                    (kCMFormatDescriptionKey_PixelAspectRatioHorizontalSpacing, &num),
                    (kCMFormatDescriptionKey_PixelAspectRatioVerticalSpacing, &den),
                ]);
                set(&session, kVTCompressionPropertyKey_PixelAspectRatio, &shape);
            }
            session.prepare_to_encode_frames();

            let key_frame = dict(&[(kVTEncodeFrameOptionKey_ForceKeyFrame, object(kCFBooleanTrue.unwrap()))]);
            Ok(Self { session, shared, key_frame })
        }
    }

    /// Encode one blank frame, timed at `before`, and wait for it. The
    /// frame is thrown away: it is there to learn what the stream is, which
    /// a writer must be told before it takes a frame. `before` must be
    /// earlier than any frame to come.
    fn prime(&self, before: CMTime) -> Result<CFRetained<CMFormatDescription>, String> {
        let pool = self.pool().ok_or("The encoder has no frames to lend")?;
        let mut out = std::ptr::null_mut();
        // SAFETY: `out` is a valid place for the pool's result, an owned reference `CFRetained`
        // takes over. The session is live, and waiting for it here is the point.
        unsafe {
            CVPixelBufferPool::create_pixel_buffer(None, &pool, NonNull::from(&mut out));
            let frame = NonNull::new(out).map(|p| CFRetained::from_raw(p)).ok_or("The encoder lent no frame")?;
            if !self.encode(&frame, before, true, PRIME) {
                return Err("The encoder refused its first frame".into());
            }
            self.session.complete_frames(objc2_core_media::kCMTimeInvalid);
        }
        self.shared.format.lock().take().ok_or_else(|| "The encoder produced nothing".into())
    }

    fn pool(&self) -> Option<CFRetained<CVPixelBufferPool>> {
        // SAFETY: an accessor on a live session.
        unsafe { self.session.pixel_buffer_pool() }
    }

    /// Hand in the frame taken at `pts`, waiting if the encoder has no
    /// room for it. It comes back through the callback with `tag`. False
    /// if the encoder refused it.
    fn encode(&self, frame: &CVPixelBuffer, pts: CMTime, key: bool, tag: usize) -> bool {
        self.shared.pending.fetch_add(1, Ordering::Relaxed);
        let properties = key.then(|| bridged(&self.key_frame));
        // SAFETY: a live pixel buffer handed to a live session, from one thread at a time: the one
        // that opens it, then the feed's.
        // The tag is carried as a number and never followed as a pointer.
        let status = unsafe {
            self.session.encode_frame(
                frame,
                pts,
                objc2_core_media::kCMTimeInvalid,
                properties,
                tag as *mut c_void,
                std::ptr::null_mut(),
            )
        };
        if status != 0 {
            self.shared.pending.fetch_sub(1, Ordering::Relaxed);
            log::debug!("encoder refused a frame: {status}");
        }
        status == 0
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: a live session. Once it has handed back what it holds and been invalidated it
        // makes no more calls, so `shared` can go.
        unsafe {
            self.session.complete_frames(objc2_core_media::kCMTimeInvalid);
            self.session.invalidate();
        }
    }
}

/// A writer's video track, taking compressed frames as they are.
pub struct Track {
    input: Retained<AVAssetWriterInput>,
    gate: Gate,
}

impl Track {
    pub fn new(input: Retained<AVAssetWriterInput>) -> Self {
        Self { input, gate: Gate::default() }
    }

    /// Take what the encoder handed back for a frame meant for this
    /// track: the frame, to go in `cut` earlier than it was taken, or
    /// nothing if the encoder dropped it. False if the writer did not get
    /// it, whatever the reason: the frames after it lean on it, or on a
    /// keyframe that was asked for in its place, so the track then waits
    /// for the next keyframe.
    fn offer(&mut self, sample: Option<&CMSampleBuffer>, cut: Option<CMTime>) -> bool {
        let taken = match (sample, cut) {
            (Some(sample), Some(cut)) => self.take(sample, cut),
            _ => false,
        };
        if !taken {
            self.gate.lost();
        }
        taken
    }

    /// Append a frame, `cut` earlier than it was taken. False if the
    /// writer did not get it.
    fn take(&mut self, sample: &CMSampleBuffer, cut: CMTime) -> bool {
        if !self.gate.admit(is_key(sample)) {
            return false;
        }
        // SAFETY: a readiness read and an append on a live writer input, under the taps' mutex,
        // which is the only place video is written. Each buffer is alive for the call.
        unsafe {
            self.input.isReadyForMoreMediaData()
                && if cut.value == 0 {
                    self.input.appendSampleBuffer(sample)
                } else {
                    crate::record::moved_earlier(sample, cut).is_some_and(|moved| self.input.appendSampleBuffer(&moved))
                }
        }
    }
}

/// The recording's end of a feed.
pub struct RecordingTap {
    /// Which recording: a late frame from the one before must not land in this one.
    /// Under `Route::IDS`.
    pub id: u32,
    pub track: Track,
    /// Paused time before each span of the recording's timeline.
    pub cuts: Vec<CMTime>,
    /// Frames handed to the encoder for this recording and not yet back.
    pub in_flight: Arc<AtomicU32>,
}

/// The writers a feed's frames are copied to.
#[derive(Default)]
pub struct Taps {
    pub recording: Option<RecordingTap>,
    /// The replay buffer's track and its number: a late frame for the
    /// buffer before must not land in this one.
    pub replay: Option<(u8, Track)>,
}

// SAFETY: the writer inputs are only ever used under the mutex the taps sit behind.
unsafe impl Send for Taps {}

/// Frames written and frames lost, for the recording and for the replay buffer.
#[derive(Clone, Default)]
pub struct Counts {
    pub written: Arc<AtomicU32>,
    pub skipped: Arc<AtomicU32>,
    pub replay_frames: Arc<AtomicU32>,
    pub replay_skipped: Arc<AtomicU32>,
}

/// One encoder and the writers attached to it.
pub struct Feed {
    pub spec: Spec,
    encoder: Arc<Encoder>,
    format: CFRetained<CMFormatDescription>,
    counts: Counts,
    taps: Arc<Mutex<Taps>>,
    /// A writer missed a frame and needs a keyframe to carry on from.
    want_key: Arc<AtomicBool>,
    /// The encoder or a writer refused something. Their owners look into it.
    troubled: Arc<AtomicBool>,
    /// Frames in a row the encoder has refused.
    refused: Arc<AtomicU32>,
    /// Frames waiting for the encoder, and the way in for more. The
    /// capture queue never waits on the encoder itself: a thread of the
    /// feed's own hands the frames over.
    queued: Arc<AtomicU32>,
    queue: Option<std::sync::mpsc::Sender<Job>>,
    feeder: Option<std::thread::JoinHandle<()>>,
    /// Frames waiting or in the encoder at which the feed counts as behind.
    behind_at: u32,
}

// SAFETY: the format is immutable, the encoder is `Send` and `Sync`, and the rest is atomics, a
// mutex, and the queue's sender and thread handle, whose jobs are `Send`.
unsafe impl Send for Feed {}
// SAFETY: as above.
unsafe impl Sync for Feed {}

/// Frames in a row an encoder refuses before it counts as stopped: half a second or less of them.
const STOPPED: u32 = 30;

impl Feed {
    /// Open the encoder. `before` is a time earlier than any frame to come.
    pub fn open(spec: Spec, before: CMTime, counts: Counts) -> Result<Arc<Self>, String> {
        let taps = Arc::new(Mutex::new(Taps::default()));
        let (want_key, troubled) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)));
        let (to, again, trouble) = (taps.clone(), want_key.clone(), troubled.clone());
        let tally = counts.clone();
        let on_frame: OnFrame = Box::new(move |tag, sample| {
            let route = Route::unpack(tag);
            let mut taps = to.lock();
            // SAFETY: reading a constant the framework never changes.
            let zero = unsafe { objc2_core_media::kCMTimeZero };
            let mut lost = false;
            let recording = route.recording.and_then(|(id, span)| {
                let tap = taps.recording.as_mut().filter(|tap| tap.id == id)?;
                tap.in_flight.fetch_sub(1, Ordering::Relaxed);
                Some((&mut tap.track, tap.cuts.get(span as usize).copied(), &tally.written, &tally.skipped))
            });
            if let Some((track, cut, written, skipped)) = recording {
                let taken = track.offer(sample, cut);
                lost |= !taken;
                if taken { written } else { skipped }.fetch_add(1, Ordering::Relaxed);
            }
            let buffer = route.replay.and_then(|id| taps.replay.as_mut().filter(|(buffer, _)| *buffer == id));
            if let Some((_, track)) = buffer {
                let taken = track.offer(sample, Some(zero));
                lost |= !taken;
                if taken { &tally.replay_frames } else { &tally.replay_skipped }.fetch_add(1, Ordering::Relaxed);
            }
            if lost {
                again.store(true, Ordering::Relaxed);
                trouble.store(true, Ordering::Relaxed);
            }
        });
        let encoder = Arc::new(Encoder::open(&spec, on_frame)?);
        let format = encoder.prime(before)?;
        let (refused, queued) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
        let (queue, jobs) = std::sync::mpsc::channel::<Job>();
        let (session, again, trouble, refusals, waiting) =
            (encoder.clone(), want_key.clone(), troubled.clone(), refused.clone(), queued.clone());
        let feeder = std::thread::Builder::new()
            .name("encoder-feed".into())
            .spawn(move || {
                for job in jobs {
                    // The encoder counts it from here, so it stops waiting first
                    // and is never counted twice.
                    waiting.fetch_sub(1, Ordering::Relaxed);
                    let taken = session.encode(&job.frame, job.pts, job.key, job.tag);
                    if taken {
                        refusals.store(0, Ordering::Relaxed);
                        continue;
                    }
                    refusals.fetch_add(1, Ordering::Relaxed);
                    trouble.store(true, Ordering::Relaxed);
                    // The keyframe that was asked for is still owed, and the
                    // frame will not come back: its writers are told so here.
                    again.fetch_or(job.key, Ordering::Relaxed);
                    (session.shared.on_frame)(job.tag, None);
                }
            })
            .map_err(|e| e.to_string())?;
        let behind_at = ((spec.fps * BEHIND_SECONDS).round() as u32).max(16);
        Ok(Arc::new(Self {
            spec,
            encoder,
            format,
            counts,
            taps,
            want_key,
            troubled,
            refused,
            queued,
            queue: Some(queue),
            feeder: Some(feeder),
            behind_at,
        }))
    }

    /// What the stream is: what a writer needs to know to take its frames.
    pub fn format(&self) -> &CMFormatDescription {
        &self.format
    }

    /// Frames of the size and kind the encoder takes, for a copy that is drawn on.
    pub fn pool(&self) -> Option<CFRetained<CVPixelBufferPool>> {
        self.encoder.pool()
    }

    pub fn taps(&self) -> parking_lot::MutexGuard<'_, Taps> {
        self.taps.lock()
    }

    /// Take recording `id` off the feed, if it is on it. Frames of its
    /// still in the encoder will find no file to go to, so they are
    /// counted as skipped here.
    pub fn release_recording(&self, id: u32) {
        let mut taps = self.taps.lock();
        if let Some(tap) = taps.recording.take_if(|tap| tap.id == id) {
            self.counts.skipped.fetch_add(tap.in_flight.swap(0, Ordering::Relaxed), Ordering::Relaxed);
        }
    }

    /// Take replay buffer `id` off the feed, if it is on it.
    pub fn release_replay(&self, id: u8) {
        self.taps.lock().replay.take_if(|(buffer, _)| *buffer == id);
    }

    /// True if more frames are waiting on the encoder than a busy stretch explains.
    pub fn behind(&self) -> bool {
        let held = self.queued.load(Ordering::Relaxed) + self.encoder.shared.pending.load(Ordering::Relaxed);
        held >= self.behind_at
    }

    /// True once if something was refused since the last call.
    pub fn take_trouble(&self) -> bool {
        self.troubled.swap(false, Ordering::Relaxed)
    }

    /// True if the encoder has stopped taking frames.
    pub fn stopped(&self) -> bool {
        self.refused.load(Ordering::Relaxed) >= STOPPED
    }

    /// Count as an encoder that has stopped, for a test of what follows.
    #[cfg(test)]
    pub fn give_up(&self) {
        self.refused.store(STOPPED, Ordering::Relaxed);
    }

    /// Encode the frame taken at `pts` for the writers in `route`, as a
    /// keyframe if `key` or if a writer is waiting for one. Returns at
    /// once: the frame waits its turn and comes back to its writers when
    /// encoded, or as a loss if the encoder refuses it. False if it could
    /// not be handed over at all, in which case it will not come back.
    pub fn encode(&self, frame: &CVPixelBuffer, pts: CMTime, key: bool, route: Route) -> bool {
        let key = self.want_key.swap(false, Ordering::Relaxed) || key;
        // SAFETY: a live pixel buffer, kept alive by this reference until it has been encoded.
        let frame = unsafe { CFRetained::retain(NonNull::from(frame)) };
        self.queued.fetch_add(1, Ordering::Relaxed);
        let sent =
            self.queue.as_ref().is_some_and(|queue| queue.send(Job { frame, pts, key, tag: route.pack() }).is_ok());
        if !sent {
            self.queued.fetch_sub(1, Ordering::Relaxed);
            self.refused.fetch_add(1, Ordering::Relaxed);
            self.troubled.store(true, Ordering::Relaxed);
            // The keyframe that was asked for is still owed.
            self.want_key.fetch_or(key, Ordering::Relaxed);
        }
        sent
    }
}

impl Drop for Feed {
    fn drop(&mut self) {
        // The thread ends once it has handed over what is waiting. Only then is the encoder
        // let go, by this, its last owner.
        self.queue = None;
        if let Some(feeder) = self.feeder.take() {
            let _ = feeder.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seconds(s: f64) -> CMTime {
        // SAFETY: making a plain time value.
        unsafe { CMTime::with_seconds(s, 1_000_000) }
    }

    #[test]
    fn a_route_survives_the_trip_through_the_encoder() {
        for route in [
            Route { recording: None, replay: Some(0) },
            Route { recording: Some((1, 0)), replay: None },
            Route { recording: Some((7, 3)), replay: Some(5) },
            // Many recordings, many pauses and many restarts of the buffer into a long session.
            Route { recording: Some((0x00ab_cdef, 70_000)), replay: Some(31) },
        ] {
            assert_eq!(Route::unpack(route.pack()), route);
        }
        // Nothing a real frame carries looks like the frame that primes the encoder.
        assert_ne!(Route { recording: Some((0x00ff_ffff, u32::MAX)), replay: Some(31) }.pack(), PRIME);
    }

    #[test]
    fn a_writer_that_lost_a_frame_waits_for_the_next_keyframe() {
        let mut gate = Gate::default();
        // A stream is joined part way: nothing can be decoded before a keyframe.
        assert!(!gate.admit(false));
        assert!(gate.admit(true));
        assert!(gate.admit(false));
        // A frame the writer could not take breaks the chain the later ones lean on.
        gate.lost();
        assert!(!gate.admit(false));
        assert!(!gate.admit(false));
        assert!(gate.admit(true));
        assert!(gate.admit(false));
    }

    #[test]
    fn the_replay_buffer_gets_a_keyframe_at_the_start_of_each_fragment() {
        // Counted from 100 s, at 60 frames a second.
        let mut keys = KeySchedule::new(seconds(100.0), 1);
        let due: Vec<i64> = (0..150)
            // SAFETY: making a plain time value.
            .filter(|i| keys.due(unsafe { CMTime::new(100 * 60 + i, 60) }))
            .collect();
        assert_eq!(due, vec![0, 60, 120]);
        // A frame that arrives late still opens its fragment, and the next
        // fragment starts where it would have.
        let mut keys = KeySchedule::new(seconds(100.0), 1);
        assert!(keys.due(seconds(100.0)));
        assert!(!keys.due(seconds(100.9)));
        assert!(keys.due(seconds(102.3)));
        assert!(!keys.due(seconds(102.9)));
        assert!(keys.due(seconds(103.0)));
    }
}
