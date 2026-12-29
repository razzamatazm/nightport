//! The video encoder: a Media Foundation transform, driven directly.
//!
//! A sink writer would do this for a file, but hands nothing back, and the
//! replay buffer needs the compressed frames themselves. So the transform is
//! fed here, on a thread of its own, and what it makes goes to whoever
//! opened it. Frames wait in a queue while it opens or is busy.

use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windows::core::{Interface, GUID};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::{VARIANT, VT_BOOL, VT_UI4};

use super::mp4::{has_parameters, Format};
use crate::capture::{init, ColorMatrix, Shared, Ticks};

/// One compressed frame, as an Annex B stream. A keyframe carries the
/// parameters a decoder needs to start on it.
pub struct Coded {
    pub time: Ticks,
    pub key: bool,
    pub data: Vec<u8>,
}

/// An uncompressed NV12 picture without padding.
pub type Picture = Arc<Shared<IMFMediaBuffer>>;

enum Message {
    Frame {
        picture: Picture,
        time: Ticks,
        key: bool,
    },
    /// Something the transform had to say.
    Event(MF_EVENT_TYPE),
    /// The transform will say nothing more, and why.
    Silent(String),
    Finish,
}

pub struct Encoder {
    tx: Sender<Message>,
    queued: Arc<AtomicUsize>,
    room: usize,
    thread: Option<JoinHandle<()>>,
}

/// What the encoder's owner is told: a frame, or why there will be no more.
pub type Output = Box<dyn FnMut(Result<Coded, String>) + Send>;

/// How much may wait for the transform. Once it runs it keeps up, but opening
/// it takes a third of a second or more, every time and not just the first.
const QUEUE_SECONDS: f64 = 1.0;

impl Encoder {
    /// Returns at once. `output` is called on the encoder's own thread.
    pub fn open(format: Format, bitrate: u32, mut output: Output) -> Result<Self, String> {
        let (tx, rx) = channel();
        let queued = Arc::new(AtomicUsize::new(0));
        let (events, waiting) = (tx.clone(), queued.clone());
        let work = move || {
            if let Err(e) = run(format, bitrate, &rx, events, &waiting, &mut output) {
                output(Err(e));
            }
        };
        let thread = std::thread::Builder::new().name("encoder".into()).spawn(work).map_err(|e| e.to_string())?;
        let room = ((QUEUE_SECONDS / format.frame) as usize).max(8);
        Ok(Self { tx, queued, room, thread: Some(thread) })
    }

    /// True if it is so far behind that it may soon have no room.
    pub fn behind(&self) -> bool {
        self.queued.load(Ordering::Relaxed) * 4 > self.room * 3
    }

    /// True if there is room for a frame.
    pub fn ready(&self) -> bool {
        self.queued.load(Ordering::Relaxed) < self.room
    }

    /// Give it a frame. `key` makes it a keyframe.
    pub fn push(&self, picture: Picture, time: Ticks, key: bool) {
        self.queued.fetch_add(1, Ordering::Relaxed);
        // A send only fails once the thread has gone, which it has said why.
        let _ = self.tx.send(Message::Frame { picture, time, key });
    }
}

impl Drop for Encoder {
    /// Waits until every frame given has come out.
    fn drop(&mut self) {
        let _ = self.tx.send(Message::Finish);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

// ---------------------------------------------------------------------------
// Samples in and out of a transform
// ---------------------------------------------------------------------------

/// A sample holding a copy of `bytes`.
pub fn sample_of(bytes: &[u8]) -> windows::core::Result<Shared<IMFSample>> {
    // SAFETY: the buffer is made as long as `bytes`, and written only while it is locked.
    unsafe {
        let buffer = MFCreateMemoryBuffer(bytes.len() as u32)?;
        let mut start = std::ptr::null_mut();
        buffer.Lock(&mut start, None, None)?;
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), start, bytes.len());
        buffer.Unlock()?;
        buffer.SetCurrentLength(bytes.len() as u32)?;
        let sample = MFCreateSample()?;
        sample.AddBuffer(&buffer)?;
        Ok(Shared(sample))
    }
}

/// A copy of what a sample holds.
pub fn bytes_of(sample: &IMFSample) -> windows::core::Result<Vec<u8>> {
    // SAFETY: a locked buffer's pointer is good for the length it gives until it is unlocked.
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer()?;
        let (mut start, mut length) = (std::ptr::null_mut(), 0);
        buffer.Lock(&mut start, None, Some(&mut length))?;
        let bytes =
            if start.is_null() { Vec::new() } else { std::slice::from_raw_parts(start, length as usize).to_vec() };
        buffer.Unlock()?;
        Ok(bytes)
    }
}

pub enum Taken {
    Sample(IMFSample),
    /// The transform wants more input first.
    Nothing,
    /// The transform has settled on another output type, which has to be accepted.
    Changed,
}

/// Take one sample from a transform.
pub fn take_output(transform: &IMFTransform) -> windows::core::Result<Taken> {
    // SAFETY: the transform is live and used by this thread alone. Both of the buffer's objects
    // are taken out of it exactly once, whatever the call returned.
    unsafe {
        let info = transform.GetOutputStreamInfo(0)?;
        let brings_its_own = (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
        let ours = if info.dwFlags & brings_its_own == 0 {
            let sample = MFCreateSample()?;
            sample.AddBuffer(&MFCreateMemoryBuffer(info.cbSize.max(1 << 16))?)?;
            Some(sample)
        } else {
            None
        };
        let mut buffers = [MFT_OUTPUT_DATA_BUFFER { pSample: ManuallyDrop::new(ours), ..Default::default() }];
        let mut status = 0;
        let result = transform.ProcessOutput(0, &mut buffers, &mut status);
        let [mut buffer] = buffers;
        drop(ManuallyDrop::take(&mut buffer.pEvents));
        let sample = ManuallyDrop::take(&mut buffer.pSample);
        match result {
            Ok(()) => Ok(sample.map_or(Taken::Nothing, Taken::Sample)),
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(Taken::Nothing),
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => Ok(Taken::Changed),
            Err(e) => Err(e),
        }
    }
}

// ---------------------------------------------------------------------------
// Opening
// ---------------------------------------------------------------------------

fn both(a: u32, b: u32) -> u64 {
    u64::from(a) << 32 | u64::from(b)
}

/// Pixels a second from which an encoder is told to hurry, and how much, from
/// 100 for the best picture to 0 for the most speed. An RTX 3070 Ti left to
/// itself encodes two 4K streams at 53 fps each, too few for a recording and
/// the replay buffer at 4K60. At 10 it does 114.
const MANY_PIXELS: f64 = 300e6;
const FAST: u32 = 10;

/// The media type of one side of the encoder.
fn describe(format: &Format, subtype: &GUID) -> windows::core::Result<IMFMediaType> {
    let (primaries, transfer, matrix) = match format.matrix {
        ColorMatrix::Bt709 => (MFVideoPrimaries_BT709, MFVideoTransFunc_709, MFVideoTransferMatrix_BT709),
        ColorMatrix::Bt601 => (MFVideoPrimaries_SMPTE170M, MFVideoTransFunc_709, MFVideoTransferMatrix_BT601),
        ColorMatrix::Bt2020 => (MFVideoPrimaries_BT2020, MFVideoTransFunc_2020, MFVideoTransferMatrix_BT2020_10),
    };
    let rate = (1000.0 / format.frame).round() as u32;
    // SAFETY: sets attributes on a fresh media type by keys that outlive the calls.
    unsafe {
        let kind = MFCreateMediaType()?;
        kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        kind.SetGUID(&MF_MT_SUBTYPE, subtype)?;
        kind.SetUINT64(&MF_MT_FRAME_SIZE, both(format.width as u32, format.height as u32))?;
        kind.SetUINT64(&MF_MT_FRAME_RATE, both(rate, 1000))?;
        kind.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, both(1, 1))?;
        kind.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        kind.SetUINT32(&MF_MT_VIDEO_PRIMARIES, primaries.0 as u32)?;
        kind.SetUINT32(&MF_MT_TRANSFER_FUNCTION, transfer.0 as u32)?;
        kind.SetUINT32(&MF_MT_YUV_MATRIX, matrix.0 as u32)?;
        kind.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        Ok(kind)
    }
}

/// Encoders for a format, hardware first, in the system's order of merit.
fn candidates(hevc: bool) -> Vec<IMFActivate> {
    init();
    let subtype = if hevc { MFVideoFormat_HEVC } else { MFVideoFormat_H264 };
    let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: subtype };
    let mut all = Vec::new();
    for kinds in [MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SYNCMFT] {
        let (mut list, mut count) = (std::ptr::null_mut(), 0);
        // SAFETY: the out pointers are valid. The call hands over an array of `count` objects,
        // each taken out of it once, and the array itself is freed once.
        unsafe {
            let flags = kinds | MFT_ENUM_FLAG_SORTANDFILTER;
            if MFTEnumEx(MFT_CATEGORY_VIDEO_ENCODER, flags, None, Some(&output), &mut list, &mut count).is_ok()
                && !list.is_null()
            {
                all.extend((0..count as usize).filter_map(|i| list.add(i).read()));
                CoTaskMemFree(Some(list as *const _));
            }
        }
    }
    all
}

/// Whether this computer can encode HEVC. Asked of the system once.
pub fn has_hevc() -> bool {
    static KNOWN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *KNOWN.get_or_init(|| !candidates(true).is_empty())
}

fn set(codec: &ICodecAPI, key: &GUID, value: u32) -> bool {
    let mut variant = VARIANT::default();
    // SAFETY: the type set says which member of the union is set. Neither needs freeing.
    unsafe {
        let inner = &mut *variant.Anonymous.Anonymous;
        if *key == CODECAPI_AVLowLatencyMode {
            inner.vt = VT_BOOL;
            inner.Anonymous.boolVal = (value != 0).into();
        } else {
            inner.vt = VT_UI4;
            inner.Anonymous.ulVal = value;
        }
        codec.SetValue(key, &variant).is_ok()
    }
}

struct Open {
    transform: IMFTransform,
    codec: Option<ICodecAPI>,
    /// Set when the transform works in its own time and says what it wants.
    events: Option<IMFMediaEventGenerator>,
}

impl Open {
    fn new(activate: &IMFActivate, format: &Format, bitrate: u32) -> windows::core::Result<Self> {
        // SAFETY: Media Foundation calls on objects created here.
        unsafe {
            // Held from the start by what shuts it down, since any step below can fail.
            let mut open = Self { transform: activate.ActivateObject()?, codec: None, events: None };
            let transform = open.transform.clone();
            if let Ok(attributes) = transform.GetAttributes() {
                if attributes.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                    attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
                    open.events = Some(transform.cast()?);
                }
                let _ = attributes.SetUINT32(&MF_LOW_LATENCY, 1);
            }
            open.codec = transform.cast().ok();
            if let Some(codec) = &open.codec {
                // Each of these is a wish. An encoder without one still makes a good file.
                let pixels = (format.width * format.height) as f64 / format.frame;
                let speed = (CODECAPI_AVEncCommonQualityVsSpeed, FAST);
                for (key, value) in [
                    (CODECAPI_AVEncCommonRateControlMode, eAVEncCommonRateControlMode_PeakConstrainedVBR.0 as u32),
                    (CODECAPI_AVEncCommonMeanBitRate, bitrate),
                    (CODECAPI_AVEncCommonMaxBitRate, bitrate / 2 * 3),
                    (CODECAPI_AVEncMPVDefaultBPictureCount, 0),
                    // Keyframes are asked for by time. This only bounds an encoder that cannot be asked.
                    (CODECAPI_AVEncMPVGOPSize, (2.0 / format.frame).round() as u32),
                    (CODECAPI_AVLowLatencyMode, 1),
                ]
                .into_iter()
                .chain((pixels > MANY_PIXELS).then_some(speed))
                {
                    if !set(codec, &key, value) {
                        log::debug!("encoder: will not take {value} for {key:?}");
                    }
                }
            }
            let output = describe(format, if format.hevc { &MFVideoFormat_HEVC } else { &MFVideoFormat_H264 })?;
            output.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
            let profile =
                if format.hevc { eAVEncH265VProfile_Main_420_8.0 as u32 } else { eAVEncH264VProfile_High.0 as u32 };
            output.SetUINT32(&MF_MT_MPEG2_PROFILE, profile)?;
            transform.SetOutputType(0, &output, 0)?;
            let input = describe(format, &MFVideoFormat_NV12)?;
            input.SetUINT32(&MF_MT_DEFAULT_STRIDE, format.width as u32)?;
            transform.SetInputType(0, &input, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(open)
        }
    }

    fn give(&self, picture: &IMFMediaBuffer, time: Ticks, key: bool, frame: f64) -> windows::core::Result<()> {
        if let (true, Some(codec)) = (key, &self.codec) {
            set(codec, &CODECAPI_AVEncVideoForceKeyFrame, 1);
        }
        // SAFETY: calls on live objects. The sample holds the picture for as long as the
        // transform needs it.
        unsafe {
            let sample = MFCreateSample()?;
            sample.AddBuffer(picture)?;
            sample.SetSampleTime(time.0)?;
            sample.SetSampleDuration((frame * 1e7) as i64)?;
            self.transform.ProcessInput(0, &sample, 0)
        }
    }

    /// The parameters of the stream, as the output type carries them.
    fn header(&self) -> Vec<u8> {
        // SAFETY: the blob is read into a buffer of the size it was said to have.
        unsafe {
            let read = || {
                let kind = self.transform.GetOutputCurrentType(0)?;
                let mut blob = vec![0; kind.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER)? as usize];
                kind.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut blob, None)?;
                windows::core::Result::Ok(blob)
            };
            read().unwrap_or_default()
        }
    }

    /// Take one frame out and pass it on. `false` if there was none.
    fn take(&self, hevc: bool, output: &mut Output) -> windows::core::Result<bool> {
        match take_output(&self.transform)? {
            Taken::Nothing => Ok(false),
            // SAFETY: calls on a live transform, used by this thread alone.
            Taken::Changed => unsafe {
                self.transform.SetOutputType(0, &self.transform.GetOutputAvailableType(0, 0)?, 0)?;
                Ok(true)
            },
            Taken::Sample(sample) => {
                let mut data = bytes_of(&sample)?;
                // SAFETY: reads from a live sample.
                let (time, key) = unsafe {
                    (sample.GetSampleTime()?, sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0)
                };
                if key && !has_parameters(&data, hevc) {
                    data = [self.header(), data].concat();
                }
                output(Ok(Coded { time: Ticks(time), key, data }));
                Ok(true)
            }
        }
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        // SAFETY: the transform is not used again. Shutting it down makes a wait for its events end.
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            if let Ok(shutdown) = self.transform.cast::<IMFShutdown>() {
                let _ = shutdown.Shutdown();
            }
        }
    }
}

fn run(
    format: Format,
    bitrate: u32,
    rx: &Receiver<Message>,
    events: Sender<Message>,
    queued: &AtomicUsize,
    output: &mut Output,
) -> Result<(), String> {
    let began = Instant::now();
    let name = if format.hevc { "HEVC" } else { "H.264" };
    let mut problem = format!("This computer has no {name} encoder");
    let opened = candidates(format.hevc).iter().find_map(|activate| {
        Open::new(activate, &format, bitrate)
            .inspect_err(|e| {
                log::info!("{name} encoder passed over: {e}");
                problem = format!("The {name} encoder would not open: {}", e.message());
            })
            .ok()
    });
    let open = opened.ok_or(problem)?;
    log::info!("{name} encoder opened in {} ms", began.elapsed().as_millis());
    let explain = |e: windows::core::Error| format!("The {name} encoder stopped: {}", e.message());

    let Some(generator) = open.events.clone().map(Shared) else {
        drop(events);
        return run_in_step(&format, &open, rx, queued, output).map_err(explain);
    };
    let listen = move || {
        // The whole wrapper is moved here, not the object in it.
        let generator = generator;
        loop {
            // SAFETY: waits on a live object. Shutting the transform down ends the wait.
            let event =
                unsafe { generator.GetEvent(MF_EVENT_FLAG_NONE).and_then(|e| Ok((e.GetType()?, e.GetStatus()?))) };
            let message = match event {
                Ok((kind, status)) if status.is_ok() => Message::Event(MF_EVENT_TYPE(kind as i32)),
                Ok((_, status)) => Message::Silent(status.message()),
                Err(e) => Message::Silent(e.message()),
            };
            let over = matches!(message, Message::Silent(_));
            if events.send(message).is_err() || over {
                return;
            }
        }
    };
    let listener =
        std::thread::Builder::new().name("encoder-events".into()).spawn(listen).map_err(|e| e.to_string())?;
    let result = run_on_events(&format, &open, rx, queued, output);
    drop(open);
    let _ = listener.join();
    result.map_err(|e| format!("The {name} encoder stopped: {e}"))
}

/// Drive an encoder that says when it wants a frame and when it has one.
#[allow(non_upper_case_globals)] // Names from Windows.
fn run_on_events(
    format: &Format,
    open: &Open,
    rx: &Receiver<Message>,
    queued: &AtomicUsize,
    output: &mut Output,
) -> Result<(), String> {
    let mut waiting = VecDeque::new();
    let (mut wanted, mut finishing, mut draining) = (0usize, false, false);
    loop {
        // An encoder that has been told to finish answers soon, or never will.
        let limit = if draining { Duration::from_secs(5) } else { Duration::from_secs(3600) };
        match rx.recv_timeout(limit) {
            Err(_) if draining => return Err("it did not finish".into()),
            Err(_) => {}
            Ok(Message::Frame { picture, time, key }) => waiting.push_back((picture, time, key)),
            Ok(Message::Finish) => finishing = true,
            Ok(Message::Silent(why)) => return Err(why),
            Ok(Message::Event(METransformNeedInput)) => wanted += 1,
            Ok(Message::Event(METransformHaveOutput)) => {
                open.take(format.hevc, output).map_err(|e| e.message())?;
            }
            Ok(Message::Event(METransformDrainComplete)) => return Ok(()),
            Ok(Message::Event(_)) => {}
        }
        while wanted > 0 {
            let Some((picture, time, key)) = waiting.pop_front() else { break };
            wanted -= 1;
            open.give(&picture, time, key, format.frame).map_err(|e| e.message())?;
            queued.fetch_sub(1, Ordering::Relaxed);
        }
        if finishing && !draining && waiting.is_empty() {
            draining = true;
            // SAFETY: a call on a live transform, used by this thread alone.
            unsafe { open.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0) }.map_err(|e| e.message())?;
        }
    }
}

/// Drive an encoder that works while it is called.
fn run_in_step(
    format: &Format,
    open: &Open,
    rx: &Receiver<Message>,
    queued: &AtomicUsize,
    output: &mut Output,
) -> windows::core::Result<()> {
    for message in rx {
        let last = matches!(message, Message::Finish);
        match message {
            Message::Frame { picture, time, key } => {
                open.give(&picture, time, key, format.frame)?;
                queued.fetch_sub(1, Ordering::Relaxed);
            }
            // SAFETY: a call on a live transform, used by this thread alone.
            Message::Finish => unsafe { open.transform.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)? },
            Message::Event(_) | Message::Silent(_) => continue,
        }
        while open.take(format.hevc, output)? {}
        if last {
            break;
        }
    }
    Ok(())
}
