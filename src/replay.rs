//! Instant replay: the last stretch of a session, kept encoded in memory
//! and written to a file when asked.
//!
//! While the buffer is on, the recorder runs two asset writers beside the
//! one a recording uses: one for the picture, handed the same compressed
//! frames a recording gets, and one for the sound. Neither writes a file.
//! Each hands back its output a second at a time, as fragments of a
//! fragmented MP4, the picture's each beginning on a keyframe, and the
//! `Ring` here keeps the newest of them. They are two writers because one
//! writer will not make fragments from a picture it is handed compressed
//! and a sound it compresses itself.
//!
//! A save copies nothing through an encoder. The fragments that cover the
//! stretch asked for go to two scratch files, and those files' compressed
//! samples are copied into an ordinary MP4, stopping at the frame that was
//! on screen at the press.

use std::collections::VecDeque;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol};
use objc2::{define_class, msg_send, AllocAnyThread, DefinedClass};
use objc2_av_foundation::{
    AVAssetReader, AVAssetReaderOutput, AVAssetReaderStatus, AVAssetReaderTrackOutput, AVAssetSegmentReport,
    AVAssetSegmentType, AVAssetWriter, AVAssetWriterDelegate, AVAssetWriterInput, AVAssetWriterStatus, AVFileTypeMPEG4,
    AVMediaType, AVMediaTypeAudio, AVMediaTypeVideo, AVURLAsset,
};
use objc2_core_foundation::CFRetained;
use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_foundation::{NSData, NSString, NSURL};
use parking_lot::Mutex;

/// The buffer lengths on offer, in seconds. The keys 1 to 4 save a tail of
/// each length.
pub const LENGTHS: [u32; 4] = [15, 30, 60, 120];

/// How long each fragment is, and so how far apart the keyframes are. A
/// clip starts on one, so it can be this much shorter than asked for.
pub const FRAGMENT_SECONDS: i64 = 1;

/// Fragments kept beyond the buffer's length. A clip of the full length
/// starts on the first keyframe inside it, and that fragment has to
/// outlast the wait for the one in progress at the press.
const SLACK_SECONDS: f64 = 2.5;

/// One fragment: a keyframe and everything up to the next.
#[derive(Clone)]
struct Fragment {
    /// Where its picture begins and ends on the capture clock, in seconds.
    from: f64,
    to: f64,
    data: Arc<Vec<u8>>,
}

/// Which of the buffer's two writers a fragment came from.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Picture,
    Sound,
}

/// The newest fragments of the replay writers' output.
pub struct Ring {
    inner: Mutex<Inner>,
    /// Set when the writers feeding this ring are gone: nothing more will come.
    closed: AtomicBool,
}

/// One writer's output.
#[derive(Default)]
struct Lane {
    /// The part of the file that describes the track. Every clip starts with it.
    header: Option<Arc<Vec<u8>>>,
    fragments: VecDeque<Fragment>,
    /// What to add to the writer's fragment times to get capture clock times.
    offset: Option<f64>,
    bytes: usize,
}

struct Inner {
    picture: Lane,
    sound: Lane,
    /// Seconds a clip may hold at most: the Length setting.
    keep: f64,
    /// When the buffer began, on the capture clock.
    start: f64,
}

/// How much the ring holds.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Held {
    pub seconds: f64,
    pub bytes: usize,
}

/// What a save writes: fragments in order, and the instant to stop at.
pub struct Clip {
    header: Arc<Vec<u8>>,
    fragments: Vec<Fragment>,
    /// The sound's header and the fragments of it that overlap the picture's.
    sound: Option<(Arc<Vec<u8>>, Vec<Fragment>)>,
    upto: f64,
}

impl Ring {
    pub fn new(start: f64, keep: u32) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(Inner { picture: Lane::default(), sound: Lane::default(), keep: f64::from(keep), start }),
            closed: AtomicBool::new(false),
        })
    }

    /// Change how much is kept. Shortening lets go of the oldest at once.
    pub fn set_keep(&self, keep: u32) {
        let mut inner = self.inner.lock();
        inner.keep = f64::from(keep);
        inner.trim();
    }

    /// Say when the buffer's first picture was taken, once it is known.
    pub fn begin(&self, start: f64) {
        self.inner.lock().start = start;
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
    }

    fn set_header(&self, kind: Kind, data: Vec<u8>) {
        self.inner.lock().lane(kind).header = Some(Arc::new(data));
    }

    /// Take in a fragment that runs `from..to` on its writer's clock.
    fn push(&self, kind: Kind, from: f64, to: f64, data: Vec<u8>) {
        let mut inner = self.inner.lock();
        // A writer may count from the capture clock or from zero. Its
        // first fragment begins where the buffer did, which tells the two apart.
        let start = inner.start;
        let lane = inner.lane(kind);
        let offset = *lane.offset.get_or_insert(if (from - start).abs() < 5.0 { 0.0 } else { start - from });
        lane.bytes += data.len();
        lane.fragments.push_back(Fragment { from: from + offset, to: to + offset, data: Arc::new(data) });
        inner.trim();
    }

    /// Where the newest whole fragment of picture ends, on the capture clock.
    #[cfg(test)]
    fn newest(&self) -> Option<f64> {
        self.inner.lock().picture.fragments.back().map(|f| f.to)
    }

    /// True once the fragments in progress at `upto` have arrived: the
    /// picture's, and the sound's when the buffer carries sound.
    fn holds(&self, upto: f64) -> bool {
        let inner = self.inner.lock();
        let reaches = |lane: &Lane| lane.fragments.back().is_some_and(|f| f.to >= upto);
        reaches(&inner.picture) && (inner.sound.header.is_none() || reaches(&inner.sound))
    }

    /// When the oldest picture that could be saved was taken.
    pub fn oldest(&self) -> f64 {
        let inner = self.inner.lock();
        inner.picture.fragments.front().map_or(inner.start, |f| f.from)
    }

    /// What is held, for the stats overlay and the memory figure. The
    /// seconds are what a save could give, so never more than the length kept.
    pub fn held(&self) -> Held {
        let inner = self.inner.lock();
        let seconds = match (inner.picture.fragments.front(), inner.picture.fragments.back()) {
            (Some(first), Some(last)) => (last.to - first.from).min(inner.keep),
            _ => 0.0,
        };
        let bytes = |lane: &Lane| lane.bytes + lane.header.as_ref().map_or(0, |h| h.len());
        Held { seconds, bytes: bytes(&inner.picture) + bytes(&inner.sound) }
    }

    /// The fragments for a clip of at most `last` seconds ending at `upto`.
    fn clip(&self, upto: f64, last: f64) -> Option<Clip> {
        let inner = self.inner.lock();
        let header = inner.picture.header.clone()?;
        let fragments: Vec<Fragment> = pick(&inner.picture.fragments, upto, last.min(inner.keep)).cloned().collect();
        let begins = fragments.first()?.from;
        // The sound's fragments are cut where its writer chose, not where the picture's are.
        let sound = inner.sound.header.clone().and_then(|header| {
            let overlapping = inner.sound.fragments.iter().filter(|f| f.to > begins && f.from <= upto);
            let fragments: Vec<Fragment> = overlapping.cloned().collect();
            (!fragments.is_empty()).then_some((header, fragments))
        });
        Some(Clip { header, fragments, sound, upto })
    }
}

impl Inner {
    fn lane(&mut self, kind: Kind) -> &mut Lane {
        match kind {
            Kind::Picture => &mut self.picture,
            Kind::Sound => &mut self.sound,
        }
    }

    fn trim(&mut self) {
        let Some(newest) = self.picture.fragments.back().map(|f| f.to) else {
            return;
        };
        let horizon = newest - self.keep - SLACK_SECONDS;
        self.picture.drop_while(|f| f.to <= horizon);
        // Sound is no use without the picture it goes with.
        let Some(oldest) = self.picture.fragments.front().map(|f| f.from) else {
            return;
        };
        self.sound.drop_while(|f| f.to <= oldest);
    }
}

impl Lane {
    /// Let go of the oldest fragments for as long as `gone` says so.
    fn drop_while(&mut self, gone: impl Fn(&Fragment) -> bool) {
        while self.fragments.front().is_some_and(&gone) {
            if let Some(fragment) = self.fragments.pop_front() {
                self.bytes -= fragment.data.len();
            }
        }
    }
}

/// The fragments of a clip of at most `last` seconds that ends at `upto`:
/// from the first that begins inside that stretch, so the clip opens on a
/// keyframe, through the one holding `upto`.
fn pick(fragments: &VecDeque<Fragment>, upto: f64, last: f64) -> impl Iterator<Item = &Fragment> {
    // A frame's worth of give, so a press exactly `last` after a keyframe keeps it.
    let earliest = upto - last - 1e-3;
    fragments.iter().filter(move |f| f.from >= earliest && f.from <= upto)
}

/// The boxes of an MP4 laid end to end in `data`: each one's four-letter
/// type and its contents.
fn boxes(mut data: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    std::iter::from_fn(move || {
        let size = u32::from_be_bytes(data.get(..4)?.try_into().ok()?) as usize;
        let kind: [u8; 4] = data.get(4..8)?.try_into().ok()?;
        // A size of 1 means the real size follows as 64 bits; 0 means the rest of the data.
        let (head, size) = match size {
            0 => (8, data.len()),
            1 => (16, u64::from_be_bytes(data.get(8..16)?.try_into().ok()?) as usize),
            n => (8, n),
        };
        let body = data.get(head..size)?;
        data = &data[size..];
        Some((kind, body))
    })
}

fn inside<'a>(data: &'a [u8], kind: &[u8; 4]) -> impl Iterator<Item = &'a [u8]> + use<'a> {
    let kind = *kind;
    boxes(data).filter(move |(k, _)| *k == kind).map(|(_, body)| body)
}

fn be32(data: &[u8], at: usize) -> Option<u64> {
    Some(u64::from(u32::from_be_bytes(data.get(at..at + 4)?.try_into().ok()?)))
}

/// A field that is 32 bits wide in version 0 of a box and 64 in version 1,
/// `before` such fields into the box.
fn versioned(body: &[u8], before: usize) -> Option<u64> {
    if *body.first()? == 1 {
        Some(u64::from_be_bytes(body.get(4 + 8 * before..12 + 8 * before)?.try_into().ok()?))
    } else {
        be32(body, 4 + 4 * before)
    }
}

/// Where the picture or the sound begins in a fragment, in seconds on the
/// clock its writer counts by: the track's start time in the fragment,
/// over that track's time scale from the header.
fn begins(header: &[u8], fragment: &[u8], sound: bool) -> Option<f64> {
    // Track id, ticks a second, and whether it is sound, from the header's track boxes.
    let tracks: Vec<(u64, f64, bool)> = inside(header, b"moov")
        .flat_map(|moov| inside(moov, b"trak"))
        .filter_map(|trak| {
            // The id follows two times in the track header, the scale two in the media header.
            let id = versioned(inside(trak, b"tkhd").next()?, 2)? & 0xffff_ffff;
            let media = inside(trak, b"mdia").next()?;
            let mdhd = inside(media, b"mdhd").next()?;
            let scale = be32(mdhd, if mdhd.first() == Some(&1) { 20 } else { 12 })?;
            let handler = inside(media, b"hdlr").next()?.get(8..12)?;
            (scale > 0).then_some((id, scale as f64, handler == b"soun"))
        })
        .collect();
    inside(fragment, b"moof").flat_map(|moof| inside(moof, b"traf")).find_map(|traf| {
        let id = be32(inside(traf, b"tfhd").next()?, 4)?;
        let (_, scale, _) = tracks.iter().find(|(track, _, is_sound)| *track == id && *is_sound == sound)?;
        Some(versioned(inside(traf, b"tfdt").next()?, 0)? as f64 / scale)
    })
}

/// How many seconds before a clip's first picture its sound begins, read
/// from the first fragment of each, given with its header. The buffer's
/// two writers are started at the same frame and count from it alike, so
/// their times compare. Negative when the sound begins after the picture.
/// `None` when there is no sound.
fn sound_ahead(picture: (&[u8], &[u8]), sound: (&[u8], &[u8])) -> Option<f64> {
    let (picture, sound) = (begins(picture.0, picture.1, false)?, begins(sound.0, sound.1, true)?);
    log::debug!("clip's picture begins at {picture:.6} s on its writer's clock, its sound at {sound:.6}");
    Some(picture - sound)
}

pub struct SinkIvars {
    ring: Arc<Ring>,
    kind: Kind,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop impl.
    #[unsafe(super(NSObject))]
    #[ivars = SinkIvars]
    /// Receives one of the replay writers' output in place of a file.
    pub struct Sink;

    unsafe impl NSObjectProtocol for Sink {}

    unsafe impl AVAssetWriterDelegate for Sink {
        // Called on a queue of the writer's own, once a second.
        #[unsafe(method(assetWriter:didOutputSegmentData:segmentType:segmentReport:))]
        fn segment(
            &self,
            _writer: &AVAssetWriter,
            data: &NSData,
            kind: AVAssetSegmentType,
            report: Option<&AVAssetSegmentReport>,
        ) {
            let (ring, lane) = (&self.ivars().ring, self.ivars().kind);
            if kind == AVAssetSegmentType::Initialization {
                ring.set_header(lane, data.to_vec());
                return;
            }
            // SAFETY: plain accessors on the report the writer passed in, alive for this call.
            let times = report.and_then(|report| unsafe {
                let media: &AVMediaType = if lane == Kind::Sound { AVMediaTypeAudio? } else { AVMediaTypeVideo? };
                let tracks = report.trackReports();
                let track = tracks.iter().find(|t| t.mediaType().isEqualToString(media))?;
                let from = track.earliestPresentationTimeStamp().seconds();
                Some((from, from + track.duration().seconds()))
            });
            match times {
                Some((from, to)) if to > from => ring.push(lane, from, to, data.to_vec()),
                _ => log::warn!("replay: a fragment came without its times and was dropped"),
            }
        }
    }
);

impl Sink {
    pub fn new(ring: Arc<Ring>, kind: Kind) -> Retained<Self> {
        let this = Self::alloc().set_ivars(SinkIvars { ring, kind });
        // SAFETY: `this` was just allocated with its ivars set, and NSObject's init has no other
        // preconditions.
        unsafe { msg_send![super(this), init] }
    }
}

/// Wait for the fragments in progress at `upto` to arrive, then write the
/// last `last` seconds before `upto` to `path`. `frame` is the time one
/// frame lasts. Returns the length of the clip in seconds.
pub fn save(ring: &Ring, upto: f64, last: f64, frame: f64, path: &Path) -> Result<f64, String> {
    // The fragments holding the press close at the next whole second.
    let deadline = Instant::now() + Duration::from_millis(1000 * FRAGMENT_SECONDS as u64 + 2000);
    while !ring.holds(upto) && !ring.closed.load(Ordering::Relaxed) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let clip = ring.clip(upto, last).ok_or("nothing was buffered")?;
    log::info!(
        "replay clip of {} fragments, from {:.4} to {upto:.4} s on the capture clock",
        clip.fragments.len(),
        clip.fragments[0].from
    );

    static COUNT: AtomicU32 = AtomicU32::new(0);
    let count = COUNT.fetch_add(1, Ordering::Relaxed);
    let scratch =
        |what: &str| std::env::temp_dir().join(format!("arcade-replay-{}-{count}-{what}.mp4", std::process::id()));
    let (picture, sound) = (scratch("picture"), clip.sound.as_ref().map(|_| scratch("sound")));
    let _ = std::fs::remove_file(path);
    let spilled = spill(&clip.header, &clip.fragments, &picture).and_then(|()| match (&clip.sound, &sound) {
        (Some((header, fragments)), Some(sound)) => spill(header, fragments, sound),
        _ => Ok(()),
    });
    let result = spilled.and_then(|()| copy_samples(&picture, sound.as_deref(), path, &clip, frame));
    let _ = std::fs::remove_file(&picture);
    if let Some(sound) = &sound {
        let _ = std::fs::remove_file(sound);
    }
    if result.is_err() {
        let _ = std::fs::remove_file(path);
    }
    result
}

/// Write one writer's fragments out as they are: a fragmented MP4.
fn spill(header: &[u8], fragments: &[Fragment], path: &Path) -> Result<(), String> {
    let mut file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    file.write_all(header).map_err(|e| e.to_string())?;
    for fragment in fragments {
        file.write_all(&fragment.data).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// One track on its way from the scratch file to the clip.
struct Track {
    output: Retained<AVAssetReaderTrackOutput>,
    input: Retained<AVAssetWriterInput>,
    next: Option<Retained<CMSampleBuffer>>,
    /// Seconds to move each sample later by on its way to the clip. See `place_sound`.
    shift: f64,
}

/// The next buffer of `output` that holds samples. A reader also hands
/// out empty buffers that only carry notes about the track.
fn next_sample(output: &AVAssetReaderTrackOutput) -> Option<Retained<CMSampleBuffer>> {
    loop {
        // SAFETY: a read from a live reader output, used from this thread alone.
        let sample = unsafe { output.copyNextSampleBuffer() }?;
        // SAFETY: a plain accessor on a live sample buffer.
        if unsafe { sample.num_samples() } > 0 {
            return Some(sample);
        }
    }
}

impl Track {
    /// Open a track of `reader`'s file for reading its samples as stored.
    fn output(
        reader: &AVAssetReader,
        asset: &AVURLAsset,
        media: &AVMediaType,
    ) -> Result<Retained<AVAssetReaderTrackOutput>, &'static str> {
        // SAFETY: AVFoundation calls with live arguments. The file is local and already written,
        // so the synchronous track list is complete.
        unsafe {
            #[allow(deprecated)]
            let track = asset.tracksWithMediaType(media).firstObject().ok_or("no such track in the buffer")?;
            let output = AVAssetReaderTrackOutput::assetReaderTrackOutputWithTrack_outputSettings(&track, None);
            output.setAlwaysCopiesSampleData(false);
            let as_output: &AVAssetReaderOutput = &output;
            if !reader.canAddOutput(as_output) {
                return Err("the buffer's track cannot be read");
            }
            reader.addOutput(as_output);
            Ok(output)
        }
    }

    /// Read the track's first sample, which says what the samples are, and
    /// give `writer` an input that takes them unchanged.
    fn open(
        output: Retained<AVAssetReaderTrackOutput>,
        writer: &AVAssetWriter,
        media: &AVMediaType,
    ) -> Result<Self, &'static str> {
        // SAFETY: AVFoundation calls with live arguments, before the writer starts.
        unsafe {
            let first = next_sample(&output).ok_or("the buffer's track is empty")?;
            let format = first.format_description().ok_or("the buffer's samples have no format")?;
            let input = AVAssetWriterInput::assetWriterInputWithMediaType_outputSettings_sourceFormatHint(
                media,
                None,
                Some(&format),
            );
            input.setExpectsMediaDataInRealTime(false);
            if !writer.canAddInput(&input) {
                return Err("the file cannot take the buffer's samples");
            }
            writer.addInput(&input);
            Ok(Self { output, input, next: Some(first), shift: 0.0 })
        }
    }

    /// When the waiting sample is seen or heard, in seconds on the scratch
    /// file's picture clock.
    fn time(&self) -> Option<f64> {
        // SAFETY: a plain accessor on a live sample buffer.
        self.next.as_ref().map(|s| unsafe { s.presentation_time_stamp().seconds() } + self.shift)
    }

    /// Put the sound where it belongs against the picture.
    ///
    /// Read back from the scratch files, each track counts from zero, so
    /// the gap between the first picture and the first packet of sound is
    /// lost. The fragments carry both on one clock: the sound begins
    /// `ahead` seconds before `picture`, the scratch file's time for its
    /// first frame.
    fn place_sound(&mut self, picture: f64, ahead: f64) {
        // SAFETY: a plain accessor on a live sample buffer.
        if let Some(first) = self.next.as_ref().map(|s| unsafe { s.presentation_time_stamp().seconds() }) {
            self.shift = picture - ahead - first;
        }
    }

    /// The waiting sample as the clip should get it: moved by `shift`.
    fn placed(&self, sample: &CMSampleBuffer) -> Option<CFRetained<CMSampleBuffer>> {
        // SAFETY: making a plain time value.
        let earlier = unsafe { CMTime::with_seconds(-self.shift, 1_000_000_000) };
        crate::record::moved_earlier(sample, earlier)
    }

    /// Nothing more goes to this track.
    fn end(&mut self) {
        if self.next.take().is_some() {
            // SAFETY: a live writer input, used from this thread alone.
            unsafe { self.input.markAsFinished() };
        }
    }
}

/// Copy the compressed samples of the fragmented files at `from`, the
/// picture, and `sound` into an ordinary MP4 at `to`, up to the instant
/// the clip ends at. Nothing is decoded or encoded. Returns the clip's
/// length in seconds.
fn copy_samples(from: &Path, sound: Option<&Path>, to: &Path, clip: &Clip, frame: f64) -> Result<f64, String> {
    let url = |path: &Path| NSURL::fileURLWithPath(&NSString::from_str(&path.to_string_lossy()));
    let described = |e: Option<Retained<objc2_foundation::NSError>>, otherwise: &str| {
        e.map(|e| e.localizedDescription().to_string()).unwrap_or_else(|| otherwise.into())
    };
    // SAFETY: AVFoundation calls with live, retained arguments, all from this thread. The reader,
    // the writer and their tracks are used by nothing else.
    unsafe {
        let (video_type, audio_type) = (AVMediaTypeVideo.unwrap(), AVMediaTypeAudio.unwrap());
        let asset = AVURLAsset::URLAssetWithURL_options(&url(from), None);
        let reader =
            AVAssetReader::assetReaderWithAsset_error(&asset).map_err(|e| e.localizedDescription().to_string())?;
        let video = Track::output(&reader, &asset, video_type)?;
        if !reader.startReading() {
            return Err(described(reader.error(), "Could not read the buffer back"));
        }
        // The sound has a file and a reader of its own. A clip is still worth having without it.
        let sound_reader = sound.and_then(|path| {
            let asset = AVURLAsset::URLAssetWithURL_options(&url(path), None);
            let reader = AVAssetReader::assetReaderWithAsset_error(&asset).ok()?;
            let output = Track::output(&reader, &asset, audio_type).ok()?;
            reader.startReading().then_some((reader, output))
        });
        if sound.is_some() && sound_reader.is_none() {
            log::warn!("replay: the buffer's sound could not be read back");
        }
        let cancel = || {
            reader.cancelReading();
            if let Some((reader, _)) = &sound_reader {
                reader.cancelReading();
            }
        };
        let audio = sound_reader.as_ref().map(|(_, output)| output.clone());
        let writer = AVAssetWriter::assetWriterWithURL_fileType_error(&url(to), AVFileTypeMPEG4.unwrap())
            .map_err(|e| e.localizedDescription().to_string())?;
        // The file places its sound against its picture in units of this scale. The default,
        // 600 a second, would round the sound up to 1.7 ms early.
        writer.setMovieTimeScale(48_000);
        let mut video = Track::open(video, &writer, video_type)?;
        let mut audio = audio.and_then(|output| Track::open(output, &writer, audio_type).ok());
        if !writer.startWriting() {
            return Err(described(writer.error(), "Could not start writing"));
        }
        let Some(first) = video.next.as_ref().map(|s| s.presentation_time_stamp()) else {
            return Err("the buffer holds no picture".into());
        };
        // The file opens on the first keyframe. Sound from before it is left out by the writer.
        writer.startSessionAtSourceTime(first);
        // The scratch file's clock against the capture clock: its first
        // picture is the first fragment's.
        let begins = first.seconds();
        let opening = &clip.fragments[0];
        let ahead = clip.sound.as_ref().and_then(|(header, fragments)| {
            sound_ahead((&clip.header, &opening.data), (header, &fragments.first()?.data))
        });
        if let (Some(audio), Some(ahead)) = (&mut audio, ahead) {
            audio.place_sound(begins, ahead);
        }
        let ends = begins + (clip.upto - opening.from) + frame * 0.5;
        let mut last_picture = begins;

        let mut stalled = Instant::now();
        loop {
            // Whichever input the writer is ready to take from goes next, as
            // the writer decides how the tracks are interleaved. When both
            // are ready the earlier sample goes first.
            let (video_at, audio_at) = (video.time(), audio.as_ref().and_then(Track::time));
            let ready = |track: &Track| track.next.is_some() && track.input.isReadyForMoreMediaData();
            let (video_ready, audio_ready) = (ready(&video), audio.as_ref().is_some_and(ready));
            let picture = match (video_at, audio_at) {
                (None, None) => break,
                (Some(v), Some(a)) if video_ready && audio_ready => v <= a,
                _ => video_ready,
            };
            if !video_ready && !audio_ready {
                if writer.status() != AVAssetWriterStatus::Writing || stalled.elapsed() > Duration::from_secs(20) {
                    cancel();
                    writer.cancelWriting();
                    return Err(described(writer.error(), "The file stopped taking samples"));
                }
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
            stalled = Instant::now();
            let Some(track) = (if picture { Some(&mut video) } else { audio.as_mut() }) else {
                break;
            };
            let (Some(at), Some(sample)) = (track.time(), track.next.clone()) else {
                break;
            };
            if at >= ends {
                track.end();
                continue;
            }
            // The sound's first fragment can begin up to a second before the picture's.
            // The writer leaves out what comes before the first picture, and needs only
            // the last few packets of it to start the sound cleanly.
            if !picture && at + sample.duration().seconds() < begins - 0.1 {
                match next_sample(&track.output) {
                    Some(next) => track.next = Some(next),
                    None => track.end(),
                }
                continue;
            }
            log::trace!(
                "{} at {:.5} s ({:+.5} from the scratch file), {} samples over {:.5} s",
                if picture { "picture" } else { "sound" },
                at - begins,
                track.shift,
                sample.num_samples(),
                sample.duration().seconds()
            );
            // A block of sound that runs past the end is cut there.
            let (count, length) = (sample.num_samples(), sample.duration().seconds());
            let over = !picture && count > 1 && length > 0.0 && at + length > ends;
            let cut = if over {
                let keep = (((ends - at) / length) * count as f64).ceil().clamp(1.0, count as f64) as usize;
                crate::record::slice(&sample, 0, keep)
            } else {
                None
            };
            let whole: &CMSampleBuffer = cut.as_deref().unwrap_or(&sample);
            let appended = if track.shift == 0.0 {
                track.input.appendSampleBuffer(whole)
            } else {
                track.placed(whole).is_some_and(|moved| track.input.appendSampleBuffer(&moved))
            } && !(over && cut.is_none());
            if !appended {
                cancel();
                writer.cancelWriting();
                return Err(described(writer.error(), "The file refused a sample"));
            }
            if picture {
                last_picture = at;
            }
            match next_sample(&track.output) {
                Some(next) => track.next = Some(next),
                None => track.end(),
            }
        }
        video.end();
        if let Some(audio) = &mut audio {
            audio.end();
        }
        if reader.status() == AVAssetReaderStatus::Failed {
            writer.cancelWriting();
            return Err(described(reader.error(), "Could not read the buffer back"));
        }

        let (tx, rx) = std::sync::mpsc::channel();
        let done = RcBlock::new(move || {
            let _ = tx.send(());
        });
        writer.finishWritingWithCompletionHandler(&done);
        let _ = rx.recv_timeout(Duration::from_secs(60));
        if writer.status() != AVAssetWriterStatus::Completed {
            return Err(described(writer.error(), "The file could not be finished"));
        }
        Ok(last_picture - begins + frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A ring fed one-second fragments of `bytes` each, `seconds` of them, from 100.0.
    fn filled(keep: u32, seconds: usize, bytes: usize) -> Arc<Ring> {
        let ring = Ring::new(100.0, keep);
        ring.set_header(Kind::Picture, vec![0; 10]);
        for i in 0..seconds {
            ring.push(Kind::Picture, 100.0 + i as f64, 101.0 + i as f64, vec![0; bytes]);
        }
        ring
    }

    fn span(clip: &Clip) -> (f64, f64) {
        (clip.fragments[0].from, clip.fragments[clip.fragments.len() - 1].to)
    }

    #[test]
    fn the_ring_stops_growing_once_it_is_full() {
        let ring = filled(60, 50, 1000);
        assert_eq!(ring.held(), Held { seconds: 50.0, bytes: 50_010 });
        // Past its length it holds that length and the slack, however long it runs.
        let full = filled(60, 70, 1000).held();
        assert_eq!(full.seconds, 60.0);
        assert_eq!(filled(60, 600, 1000).held(), full);
        assert!(full.bytes <= (60 + SLACK_SECONDS.ceil() as usize) * 1000 + 10, "{full:?}");
    }

    #[test]
    fn a_clip_ends_at_the_press_and_starts_on_a_keyframe_inside_the_length() {
        // Three minutes in, pressed 0.4 s into the fragment in progress.
        let ring = filled(60, 180, 1);
        let upto = 280.4;
        // That fragment has not arrived: the clip waits for it. Once it has:
        ring.push(Kind::Picture, 280.0, 281.0, vec![0; 1]);
        for (last, from) in [(15.0, 266.0), (30.0, 251.0), (60.0, 221.0)] {
            let clip = ring.clip(upto, last).expect("a clip");
            assert_eq!(span(&clip), (from, 281.0), "last {last}");
            // Shorter than asked by less than a fragment, never longer.
            let length = upto - from;
            assert!(length <= last && length > last - FRAGMENT_SECONDS as f64, "last {last}: {length}");
        }
        // Asking for more than the buffer keeps gives the buffer's length.
        assert_eq!(span(&ring.clip(upto, 120.0).expect("a clip")), (221.0, 281.0));
        // A later fragment that slipped in before the clip was cut is left out.
        ring.push(Kind::Picture, 281.0, 282.0, vec![0; 1]);
        assert_eq!(span(&ring.clip(upto, 15.0).expect("a clip")), (266.0, 281.0));
    }

    #[test]
    fn a_short_buffer_gives_what_it_has() {
        let ring = filled(60, 8, 1);
        assert_eq!(span(&ring.clip(107.9, 15.0).expect("a clip")), (100.0, 108.0));
        assert_eq!(span(&ring.clip(107.9, 60.0).expect("a clip")), (100.0, 108.0));
        assert_eq!(ring.oldest(), 100.0);
        // Nothing can be cut before the writer has said what the tracks are.
        assert!(Ring::new(100.0, 60).clip(100.5, 15.0).is_none());
    }

    #[test]
    fn shortening_the_length_lets_go_of_the_oldest() {
        let ring = filled(120, 130, 1000);
        assert_eq!(ring.held().seconds, 120.0);
        ring.set_keep(15);
        assert_eq!(ring.held().seconds, 15.0);
        assert!(ring.held().bytes <= 18_010);
        // Lengthening keeps what is there and grows from it.
        ring.set_keep(60);
        assert_eq!(span(&ring.clip(230.0, 60.0).expect("a clip")).1, 230.0);
    }

    #[test]
    fn fragment_times_counted_from_zero_are_moved_to_the_capture_clock() {
        let ring = Ring::new(5000.25, 60);
        ring.set_header(Kind::Picture, vec![0; 10]);
        ring.push(Kind::Picture, 0.0, 1.0, vec![0; 1]);
        ring.push(Kind::Picture, 1.0, 2.0, vec![0; 1]);
        assert_eq!(ring.oldest(), 5000.25);
        assert_eq!(ring.newest(), Some(5002.25));
    }

    #[test]
    fn a_clip_takes_the_sound_that_overlaps_its_picture() {
        // The sound comes in fragments of its own, a second each like the
        // picture's but cut 0.3 s later, and arriving a little behind.
        let ring = filled(15, 40, 1000);
        ring.set_header(Kind::Sound, vec![0; 5]);
        for i in 0..39 {
            ring.push(Kind::Sound, 100.3 + i as f64, 101.3 + i as f64, vec![0; 100]);
        }
        // The picture in 125.0..140.0; the sound from the fragment that holds 125.0
        // through the last one that has arrived.
        let clip = ring.clip(139.9, 15.0).expect("a clip");
        assert_eq!(span(&clip), (125.0, 140.0));
        let (_, sound) = clip.sound.as_ref().expect("sound");
        assert_eq!((sound[0].from, sound[sound.len() - 1].to), (124.3, 139.3));
        // A shorter clip takes less of both.
        let clip = ring.clip(130.5, 5.0).expect("a clip");
        let (_, sound) = clip.sound.as_ref().expect("sound");
        assert_eq!((span(&clip), sound[0].from, sound[sound.len() - 1].to), ((126.0, 131.0), 125.3, 131.3));
        // Sound older than any picture a clip could show is let go with it,
        // and both count towards what is held.
        let held = ring.held();
        assert_eq!(held.seconds, 15.0);
        let pictures = 18;
        assert_eq!(held.bytes, pictures * 1000 + 10 + pictures * 100 + 5);
        // A buffer with no sound gives a clip with none.
        assert!(filled(15, 40, 1).clip(139.9, 15.0).expect("a clip").sound.is_none());
    }

    #[test]
    fn a_save_waits_for_the_sound_as_well_as_the_picture() {
        let ring = filled(15, 10, 1);
        assert!(ring.holds(109.5));
        assert!(!ring.holds(110.5));
        // With sound, the fragment of each that holds the press must be in.
        ring.set_header(Kind::Sound, vec![0; 5]);
        assert!(!ring.holds(109.5));
        ring.push(Kind::Sound, 100.3, 109.3, vec![0; 1]);
        assert!(!ring.holds(109.5));
        ring.push(Kind::Sound, 109.3, 110.3, vec![0; 1]);
        assert!(ring.holds(109.5));
    }

    /// A box: its size, its type, its contents.
    fn boxed(kind: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
        let body: Vec<u8> = parts.concat();
        [&(body.len() as u32 + 8).to_be_bytes()[..], kind, &body].concat()
    }

    #[test]
    fn a_fragment_says_how_far_its_sound_starts_before_its_picture() {
        let track = |id: u32, scale: u32, handler: &[u8; 4]| {
            // Version 0: flags, two times, then the id or the scale.
            let tkhd = boxed(b"tkhd", &[&[0; 12], &id.to_be_bytes()]);
            let mdhd = boxed(b"mdhd", &[&[0; 12], &scale.to_be_bytes()]);
            let hdlr = boxed(b"hdlr", &[&[0; 8], handler]);
            boxed(b"trak", &[&tkhd, &boxed(b"mdia", &[&mdhd, &hdlr])])
        };
        let header = [
            boxed(b"ftyp", &[b"mp42"]),
            boxed(b"moov", &[&boxed(b"mvhd", &[&[0; 20]]), &track(1, 600, b"vide"), &track(2, 48_000, b"soun")]),
        ]
        .concat();
        // Version 1 start times: the picture at 1000.5 s, the sound 0.04 s before it.
        let run = |id: u32, starts: u64| {
            let tfhd = boxed(b"tfhd", &[&[0; 4], &id.to_be_bytes()]);
            let tfdt = boxed(b"tfdt", &[&[1, 0, 0, 0], &starts.to_be_bytes()]);
            boxed(b"traf", &[&tfhd, &tfdt])
        };
        let moof = boxed(b"moof", &[&boxed(b"mfhd", &[&[0; 8]]), &run(1, 600_300), &run(2, 48_022_080)]);
        let fragment = [moof, boxed(b"mdat", &[&[0; 32]])].concat();
        let both = (&header[..], &fragment[..]);
        let ahead = sound_ahead(both, both).expect("both tracks");
        assert!((ahead - 0.04).abs() < 1e-9, "{ahead}");
        // Version 0 start times read the same way.
        let short = |id: u32, starts: u32| {
            let tfhd = boxed(b"tfhd", &[&[0; 4], &id.to_be_bytes()]);
            boxed(b"traf", &[&tfhd, &boxed(b"tfdt", &[&[0; 4], &starts.to_be_bytes()])])
        };
        let moof = boxed(b"moof", &[&short(1, 600), &short(2, 48_480)]);
        assert!((sound_ahead((&header, &moof), (&header, &moof)).expect("both tracks") + 0.01).abs() < 1e-9);
        // The picture and the sound each in a file of its own, as the buffer keeps them,
        // each numbering its one track 1: the sound's fragment began 0.26 s before the picture's.
        let only =
            |scale: u32, handler: &[u8; 4]| boxed(b"moov", &[&boxed(b"mvhd", &[&[0; 20]]), &track(1, scale, handler)]);
        let (picture, sound) = (only(90_000, b"vide"), only(48_000, b"soun"));
        let starts = |at: u64| boxed(b"moof", &[&run(1, at)]);
        let ahead = sound_ahead((&picture, &starts(90_000 * 500)), (&sound, &starts(48_000 * 500 - 12_480)));
        assert!((ahead.expect("both tracks") - 0.26).abs() < 1e-9, "{ahead:?}");
        // No sound track, or a fragment cut short: nothing to place.
        let silent = boxed(b"moof", &[&short(1, 600)]);
        assert_eq!(sound_ahead((&header, &silent), (&header, &silent)), None);
        assert_eq!(sound_ahead(both, (&header, &fragment[..20])), None);
    }
}
