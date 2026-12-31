//! The replay buffer on macOS. The recorder runs two asset writers beside
//! the one a recording uses: one for the picture, handed the same compressed
//! frames a recording gets, and one for the sound. Neither writes a file.
//! Each hands back its output a second at a time, as fragments of a
//! fragmented MP4, the picture's each beginning on a keyframe, and the
//! `Ring` keeps the newest of them. They are two writers because one
//! writer will not make fragments from a picture it is handed compressed
//! and a sound it compresses itself.
//!
//! A save copies nothing through an encoder. The fragments that cover the
//! stretch asked for go to two scratch files, and those files' compressed
//! samples are copied into an ordinary MP4, stopping at the frame that was
//! on screen at the press.

use std::io::Write;
use std::path::Path;
use std::sync::atomic::Ordering;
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

use super::{Kind, FRAGMENT_SECONDS};

type Ring = super::Ring<Vec<u8>>;
type Clip = super::Clip<Vec<u8>>;
type Fragment = super::Fragment<Vec<u8>>;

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

    let picture = spill(&clip.header, &clip.fragments)?;
    let sound = clip.sound.as_ref().map(|(header, fragments)| spill(header, fragments)).transpose()?;
    copy_samples(&picture, sound.as_deref(), path, &clip, frame)
}

/// Write one writer's fragments out as they are: a fragmented MP4.
fn spill(header: &[u8], fragments: &[Fragment]) -> Result<tempfile::TempPath, String> {
    let root = crate::settings::scratch_root().map_err(|e| e.to_string())?;
    let mut file = tempfile::Builder::new()
        .prefix("nightport-replay-")
        .suffix(".mp4")
        .tempfile_in(root)
        .map_err(|e| e.to_string())?;
    file.write_all(header).map_err(|e| e.to_string())?;
    for fragment in fragments {
        file.write_all(&fragment.data).map_err(|e| e.to_string())?;
    }
    Ok(file.into_temp_path())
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
        let Some(first) = video.next.as_ref().map(|s| s.presentation_time_stamp()) else {
            return Err("the buffer holds no picture".into());
        };
        if !writer.startWriting() {
            return Err(described(writer.error(), "Could not start writing"));
        }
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
            // Only a writer that started successfully owns this file.
            let _ = std::fs::remove_file(to);
            return Err(described(writer.error(), "The file could not be finished"));
        }
        Ok(last_picture - begins + frame)
    }
}

// Feed a generated second of video to the same MP4 writer a recording uses,
// exercising the replay spill without opening a camera or an encoder.
#[cfg(test)]
pub(crate) fn write_test_recording(source: &Path, recording: &Path) {
    let ring = Ring::new(0., 15);
    ring.set_header(Kind::Picture, vec![]);
    ring.push(Kind::Picture, 0., 1., std::fs::read(source).unwrap());
    save(&ring, 1., 1., 1. / 30., recording).unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replay_tracks_spill_under_the_test_directory_when_set() {
        use crate::settings;
        if !settings::in_test_child() {
            let root = tempfile::tempdir().unwrap();
            settings::rerun_test_in_child(&root.path().join("data"), None);
            return;
        }
        let root = settings::data_dir().unwrap();
        let picture = spill(b"picture", &[]).unwrap();
        let sound = spill(b"sound", &[]).unwrap();
        assert_eq!(picture.parent().unwrap().canonicalize().unwrap(), root.canonicalize().unwrap());
        assert_eq!(sound.parent(), picture.parent());
        assert_eq!(std::fs::read(&picture).unwrap(), b"picture");
        assert_eq!(std::fs::read(&sound).unwrap(), b"sound");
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
