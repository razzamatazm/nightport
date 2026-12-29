//! AVFoundation capture backend.
//!
//! The session picks an exact device format (resolution, rate, pixel format)
//! instead of a preset, and asks the data output for whatever pixel format the
//! device delivers natively, so uncompressed modes reach the GPU untouched.

use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::Instant;

use block2::RcBlock;
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::rc::{autoreleasepool, Retained};
use objc2::runtime::{AnyObject, Bool, NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{define_class, msg_send, AllocAnyThread, DefinedClass};
use objc2_av_foundation::{
    AVAuthorizationStatus, AVCaptureAudioDataOutput, AVCaptureAudioDataOutputSampleBufferDelegate, AVCaptureConnection,
    AVCaptureDevice, AVCaptureDeviceDiscoverySession, AVCaptureDeviceInput, AVCaptureDevicePosition,
    AVCaptureDeviceType, AVCaptureDeviceTypeBuiltInWideAngleCamera, AVCaptureDeviceTypeContinuityCamera,
    AVCaptureDeviceTypeExternal, AVCaptureOutput, AVCaptureSession, AVCaptureVideoDataOutput,
    AVCaptureVideoDataOutputSampleBufferDelegate, AVMediaType, AVMediaTypeAudio, AVMediaTypeVideo,
};
use objc2_avf_audio::{
    AVFormatIDKey, AVLinearPCMBitDepthKey, AVLinearPCMIsBigEndianKey, AVLinearPCMIsFloatKey,
    AVLinearPCMIsNonInterleaved,
};
use objc2_core_audio_types::kAudioFormatLinearPCM;
use objc2_core_foundation::{CFRetained, CFString};
use objc2_core_media::{
    kCMMediaType_Audio, kCMMediaType_Video, CMSampleBuffer, CMTime, CMVideoFormatDescriptionGetDimensions,
};
use objc2_core_video::{
    kCVImageBufferYCbCrMatrixKey, kCVImageBufferYCbCrMatrix_ITU_R_2020, kCVImageBufferYCbCrMatrix_ITU_R_601_4,
    kCVImageBufferYCbCrMatrix_ITU_R_709_2, kCVPixelBufferPixelFormatTypeKey, CVPixelBuffer,
    CVPixelBufferGetBaseAddress, CVPixelBufferGetBaseAddressOfPlane, CVPixelBufferGetBytesPerRow,
    CVPixelBufferGetBytesPerRowOfPlane, CVPixelBufferGetHeight, CVPixelBufferGetHeightOfPlane,
    CVPixelBufferGetPixelFormatType, CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags,
    CVPixelBufferUnlockBaseAddress,
};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString};
use parking_lot::Mutex;

use super::{
    ColorMatrix, FourCc, FrameInfo, FrameSlot, Negotiated, Permission, PixelLayout, Plane, VideoDevice, VideoMode,
};

// ---------------------------------------------------------------------------
// Frames
// ---------------------------------------------------------------------------

/// One captured frame. Holds the capture pool's pixel buffer alive; nothing is
/// copied until the renderer uploads it.
pub struct Frame {
    pub info: FrameInfo,
    buf: CFRetained<CVPixelBuffer>,
}

// SAFETY: the pixel buffer is not written after it is delivered and CoreVideo retain/release
// is thread-safe.
unsafe impl Send for Frame {}

impl Frame {
    /// Debug text of everything CoreVideo attached to this buffer.
    pub fn describe(&self) -> String {
        let cf: &objc2_core_foundation::CFType = self.buf.as_ref();
        format!(
            "attachments={:?}",
            self.buf.attachments(objc2_core_video::CVAttachmentMode::ShouldPropagate).map(|d| {
                let d: &objc2_core_foundation::CFType = d.as_ref();
                objc2_core_foundation::CFCopyDescription(Some(d)).map(|s| s.to_string())
            })
        ) + &format!(
            " buf={:?}",
            objc2_core_foundation::CFCopyDescription(Some(cf)).map(|s| s
                .to_string()
                .chars()
                .take(1500)
                .collect::<String>())
        )
    }

    /// Run `f` over the frame's pixel planes. `None` if the buffer could
    /// not be locked for reading.
    pub fn with_planes<R>(&self, f: impl FnOnce(&[Plane]) -> R) -> Option<R> {
        let buf: &CVPixelBuffer = &self.buf;
        let _lock = Locked::read(buf)?;
        let result = {
            // SAFETY: the buffer is locked for reading, so the plane's address and stride describe
            // memory that stays valid until `_lock` is dropped.
            let plane = |i: usize| unsafe {
                let stride = CVPixelBufferGetBytesPerRowOfPlane(buf, i);
                let h = CVPixelBufferGetHeightOfPlane(buf, i);
                let ptr = CVPixelBufferGetBaseAddressOfPlane(buf, i) as *const u8;
                Plane { data: std::slice::from_raw_parts(ptr, stride * h), stride }
            };
            match self.info.layout {
                PixelLayout::Nv12 => f(&[plane(0), plane(1)]),
                // SAFETY: as for the planes above: locked, and the slice spans exactly stride times
                // height.
                _ => unsafe {
                    let stride = CVPixelBufferGetBytesPerRow(buf);
                    let h = CVPixelBufferGetHeight(buf);
                    let ptr = CVPixelBufferGetBaseAddress(buf) as *const u8;
                    f(&[Plane { data: std::slice::from_raw_parts(ptr, stride * h), stride }])
                },
            }
        };
        Some(result)
    }
}

const FMT_420V: u32 = FourCc::new(b"420v").0;
const FMT_420F: u32 = FourCc::new(b"420f").0;
const FMT_2VUY: u32 = FourCc::new(b"2vuy").0;
const FMT_YUVS: u32 = FourCc::new(b"yuvs").0;
const FMT_BGRA: u32 = FourCc::new(b"BGRA").0;

/// Pixel formats the renderer can take directly, in no particular order.
const RENDERABLE: [u32; 5] = [FMT_420V, FMT_420F, FMT_2VUY, FMT_YUVS, FMT_BGRA];

/// A pixel buffer's memory, locked until this is dropped.
pub struct Locked<'a> {
    buf: &'a CVPixelBuffer,
    flags: CVPixelBufferLockFlags,
}

impl<'a> Locked<'a> {
    /// Lock for reading. `None` if CoreVideo refuses.
    pub fn read(buf: &'a CVPixelBuffer) -> Option<Self> {
        Self::lock(buf, CVPixelBufferLockFlags::ReadOnly)
    }

    /// Lock for reading and writing. `None` if CoreVideo refuses.
    pub fn write(buf: &'a CVPixelBuffer) -> Option<Self> {
        Self::lock(buf, CVPixelBufferLockFlags::empty())
    }

    fn lock(buf: &'a CVPixelBuffer, flags: CVPixelBufferLockFlags) -> Option<Self> {
        // SAFETY: `buf` is a live pixel buffer; a lock that succeeds is released in `drop`.
        (unsafe { CVPixelBufferLockBaseAddress(buf, flags) } == 0).then_some(Self { buf, flags })
    }
}

impl Drop for Locked<'_> {
    fn drop(&mut self) {
        // SAFETY: balances the lock taken in `lock`, with the same flags.
        unsafe {
            CVPixelBufferUnlockBaseAddress(self.buf, self.flags);
        }
    }
}
/// The buffer's YCbCr matrix tag, if it has one.
pub fn matrix_tag(buf: &CVPixelBuffer) -> Option<ColorMatrix> {
    // SAFETY: the key is a CoreVideo constant and a null mode pointer is allowed.
    let tag =
        unsafe { buf.attachment(kCVImageBufferYCbCrMatrixKey, std::ptr::null_mut()) }?.downcast::<CFString>().ok()?;
    // This runs for every frame, so the tags are compared as they are
    // rather than copied out into strings.
    let tag: &CFString = &tag;
    // SAFETY: reading CoreVideo's constant strings.
    unsafe {
        if tag == kCVImageBufferYCbCrMatrix_ITU_R_709_2 {
            Some(ColorMatrix::Bt709)
        } else if tag == kCVImageBufferYCbCrMatrix_ITU_R_601_4 {
            Some(ColorMatrix::Bt601)
        } else if tag == kCVImageBufferYCbCrMatrix_ITU_R_2020 {
            Some(ColorMatrix::Bt2020)
        } else {
            None
        }
    }
}

// ---------------------------------------------------------------------------
// Sample taps (recording)
// ---------------------------------------------------------------------------

/// Receives every sample buffer on the capture queue. The recorder implements
/// this so it can append the device's own buffers with their own timestamps.
pub trait SampleTap: Send + Sync {
    /// `decoded` is true for frames that came through the system decoder.
    /// Returns true if the tap rewrote the frame's levels in place to
    /// ordinary limited range.
    fn video(&self, sample: &CMSampleBuffer, decoded: bool) -> bool;
    fn audio(&self, sample: &CMSampleBuffer);
}

// ---------------------------------------------------------------------------
// Delegate
// ---------------------------------------------------------------------------

struct DelegateIvars {
    slot: Arc<FrameSlot>,
    tap: Option<Arc<dyn SampleTap>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop impl.
    #[unsafe(super(NSObject))]
    #[ivars = DelegateIvars]
    struct SampleDelegate;

    impl SampleDelegate {
        // Video and audio data outputs deliver through the same selector, so
        // one method serves both protocols.
        #[unsafe(method(captureOutput:didOutputSampleBuffer:fromConnection:))]
        fn did_output(&self, _output: &AVCaptureOutput, sample: &CMSampleBuffer, _conn: &AVCaptureConnection) {
            self.handle(sample);
        }

        #[unsafe(method(captureOutput:didDropSampleBuffer:fromConnection:))]
        fn did_drop(&self, _output: &AVCaptureOutput, _sample: &CMSampleBuffer, _conn: &AVCaptureConnection) {
            self.ivars().slot.dropped();
        }
    }

    unsafe impl NSObjectProtocol for SampleDelegate {}
    unsafe impl AVCaptureVideoDataOutputSampleBufferDelegate for SampleDelegate {}
    unsafe impl AVCaptureAudioDataOutputSampleBufferDelegate for SampleDelegate {}
);

impl SampleDelegate {
    fn new(slot: Arc<FrameSlot>, tap: Option<Arc<dyn SampleTap>>) -> Retained<Self> {
        let this = Self::alloc().set_ivars(DelegateIvars { slot, tap });
        // SAFETY: `this` was just allocated with its ivars set, and NSObject's init has no other
        // preconditions.
        unsafe { msg_send![super(this), init] }
    }

    fn handle(&self, sample: &CMSampleBuffer) {
        let ivars = self.ivars();
        // SAFETY: plain accessors on a sample buffer that stays alive for this call.
        let media = unsafe { sample.format_description() }.map(|d| unsafe { d.media_type() });
        if media == Some(kCMMediaType_Audio) {
            if let Some(tap) = &ivars.tap {
                tap.audio(sample);
            }
            return;
        }
        if media != Some(kCMMediaType_Video) {
            return;
        }
        // SAFETY: plain accessors on a sample buffer that stays alive for this call.
        let Some(buf) = (unsafe { sample.image_buffer() }) else {
            return;
        };
        let tag = matrix_tag(&buf);
        let decoded = tag.is_none();
        let normalized = ivars.tap.as_ref().is_some_and(|tap| tap.video(sample, decoded));
        let format = CVPixelBufferGetPixelFormatType(&buf);
        let Some((layout, full_range)) = PixelLayout::of(format) else {
            return;
        };
        let width = CVPixelBufferGetWidth(&buf) as u32;
        let height = CVPixelBufferGetHeight(&buf) as u32;
        // SAFETY: plain accessors on a sample buffer that stays alive for this call.
        let pts = unsafe { sample.presentation_time_stamp().seconds() };
        ivars.slot.push(Frame {
            info: FrameInfo {
                width,
                height,
                layout,
                full_range,
                // Untagged: HD sources are 709 by convention, SD are 601.
                matrix: tag.unwrap_or(ColorMatrix::assumed(height as usize)),
                decoded,
                normalized,
                pts,
                arrived: Instant::now(),
            },
            buf,
        });
    }
}

// ---------------------------------------------------------------------------
// Enumeration and permissions
// ---------------------------------------------------------------------------

fn media_video() -> &'static AVMediaType {
    // SAFETY: reading an AVFoundation constant.
    unsafe { AVMediaTypeVideo }.expect("AVMediaTypeVideo")
}

fn media_audio() -> &'static AVMediaType {
    // SAFETY: reading an AVFoundation constant.
    unsafe { AVMediaTypeAudio }.expect("AVMediaTypeAudio")
}

fn discover(types: &[&AVCaptureDeviceType], media: &AVMediaType) -> Retained<NSArray<AVCaptureDevice>> {
    // SAFETY: device discovery with valid arguments; callable from any thread.
    unsafe {
        let types = NSArray::from_slice(types);
        AVCaptureDeviceDiscoverySession::discoverySessionWithDeviceTypes_mediaType_position(
            &types,
            Some(media),
            AVCaptureDevicePosition::Unspecified,
        )
        .devices()
    }
}

fn modes_of(device: &AVCaptureDevice) -> Vec<VideoMode> {
    let mut modes: Vec<VideoMode> = Vec::new();
    // SAFETY: read-only queries on a device and the format objects it owns.
    unsafe {
        for (format_index, format) in device.formats().iter().enumerate() {
            let desc = format.formatDescription();
            let dims = CMVideoFormatDescriptionGetDimensions(&desc);
            let fourcc = FourCc(desc.media_sub_type());
            // macOS decodes a UVC device's MJPEG stream itself and lists the
            // mode as 4:2:0, right after the real 4:2:0 mode of the same
            // size. A second listing of the same size and code is that
            // decoded stream.
            let compressed = modes.iter().any(|m| {
                m.format_index != format_index
                    && m.width == dims.width as u32
                    && m.height == dims.height as u32
                    && m.fourcc == fourcc
            });
            for (range_index, range) in format.videoSupportedFrameRateRanges().iter().enumerate() {
                modes.push(VideoMode {
                    width: dims.width as u32,
                    height: dims.height as u32,
                    fourcc,
                    compressed,
                    max_fps: range.maxFrameRate(),
                    min_fps: range.minFrameRate(),
                    format_index,
                    range_index,
                });
            }
        }
    }
    modes
}

pub fn video_devices() -> Vec<VideoDevice> {
    // SAFETY: read-only queries on devices returned by discovery.
    autoreleasepool(|_| unsafe {
        let types = [
            AVCaptureDeviceTypeExternal,
            AVCaptureDeviceTypeBuiltInWideAngleCamera,
            AVCaptureDeviceTypeContinuityCamera,
        ];
        discover(&types, media_video())
            .iter()
            .map(|d| VideoDevice {
                id: d.uniqueID().to_string(),
                name: d.localizedName().to_string(),
                modes: modes_of(&d),
            })
            .collect()
    })
}

/// Raw format descriptions, for diagnosing what a device really offers.
pub fn dump_formats(name: &str) {
    // SAFETY: read-only queries on devices returned by discovery.
    autoreleasepool(|_| unsafe {
        let types = [AVCaptureDeviceTypeExternal, AVCaptureDeviceTypeBuiltInWideAngleCamera];
        for d in discover(&types, media_video()).iter() {
            if !d.localizedName().to_string().to_lowercase().contains(&name.to_lowercase()) {
                continue;
            }
            for (i, f) in d.formats().iter().enumerate() {
                let desc = f.formatDescription();
                let cf: &objc2_core_foundation::CFType = desc.as_ref();
                println!("[{i}] {:?}\n    {:?}", f, objc2_core_foundation::CFCopyDescription(Some(cf)));
            }
        }
    })
}

fn permission(media: &AVMediaType) -> Permission {
    // SAFETY: a class method given a valid media type.
    match unsafe { AVCaptureDevice::authorizationStatusForMediaType(media) } {
        AVAuthorizationStatus::Authorized => Permission::Granted,
        AVAuthorizationStatus::NotDetermined => Permission::NotDetermined,
        _ => Permission::Denied,
    }
}

pub fn camera_permission() -> Permission {
    permission(media_video())
}

pub fn microphone_permission() -> Permission {
    permission(media_audio())
}

fn request(media: &AVMediaType, done: impl Fn(bool) + Send + 'static) {
    let block = RcBlock::new(move |granted: Bool| done(granted.as_bool()));
    // SAFETY: AVFoundation copies the block and calls it once; the closure is Send.
    unsafe { AVCaptureDevice::requestAccessForMediaType_completionHandler(media, &block) };
}

/// Ask for camera access. `done` runs on an arbitrary queue.
pub fn request_camera(done: impl Fn(bool) + Send + 'static) {
    request(media_video(), done);
}

pub fn request_microphone(done: impl Fn(bool) + Send + 'static) {
    request(media_audio(), done);
}

// ---------------------------------------------------------------------------
// Session
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct StartRequest {
    pub device_id: String,
    pub mode: VideoMode,
    pub fps: f64,
    /// Audio device to carry in the same session, so recordings get audio on
    /// the session clock. Monitoring does not use this path.
    pub audio_device_id: Option<String>,
}

#[derive(Clone, Debug)]
pub enum CaptureState {
    Idle,
    Starting,
    Running(Negotiated),
    Failed(String),
}

struct Session {
    session: Retained<AVCaptureSession>,
    device: Retained<AVCaptureDevice>,
    video_out: Retained<AVCaptureVideoDataOutput>,
    audio_out: Option<Retained<AVCaptureAudioDataOutput>>,
    _delegate: Retained<SampleDelegate>,
    _queue: DispatchRetained<DispatchQueue>,
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: the session, outputs and device are alive; this undoes what `open` set up, including
        // the configuration lock it left held.
        unsafe {
            self.video_out.setSampleBufferDelegate_queue(None, None);
            if let Some(a) = &self.audio_out {
                a.setSampleBufferDelegate_queue(None, None);
            }
            self.session.stopRunning();
            self.device.unlockForConfiguration();
        }
    }
}

fn err(e: Retained<objc2_foundation::NSError>) -> String {
    e.localizedDescription().to_string()
}

fn open(
    req: &StartRequest,
    slot: &Arc<FrameSlot>,
    tap: &Option<Arc<dyn SampleTap>>,
) -> Result<(Session, Negotiated), String> {
    // SAFETY: AVFoundation calls on objects created or looked up here. The device is locked before its
    // format is set, and every early return after that releases the lock.
    unsafe {
        let device = AVCaptureDevice::deviceWithUniqueID(&NSString::from_str(&req.device_id))
            .ok_or("Device is no longer connected")?;
        let formats = device.formats();
        let format = formats.iter().nth(req.mode.format_index).ok_or("Device no longer offers that mode")?;
        let desc = format.formatDescription();
        let dims = CMVideoFormatDescriptionGetDimensions(&desc);
        if dims.width as u32 != req.mode.width || dims.height as u32 != req.mode.height {
            return Err("Device modes changed; pick the resolution again".into());
        }
        let device_fourcc = FourCc(desc.media_sub_type());

        let session = AVCaptureSession::new();
        session.beginConfiguration();

        let input = AVCaptureDeviceInput::deviceInputWithDevice_error(&device).map_err(err)?;
        if !session.canAddInput(&input) {
            return Err("Device is in use by another app".into());
        }
        session.addInput(&input);

        // Holding the configuration lock for the life of the session stops
        // AVFoundation from swapping the format back to a preset's choice.
        device.lockForConfiguration().map_err(err)?;
        device.setActiveFormat(&format);
        let ranges = format.videoSupportedFrameRateRanges();
        let mut fps = req.fps;
        let duration = match ranges.iter().nth(req.mode.range_index) {
            // At the top of a range, use the device's own duration so 59.94
            // and friends stay exact.
            Some(r) if (r.maxFrameRate() - req.fps).abs() < 0.01 => r.minFrameDuration(),
            Some(r) => {
                fps = req.fps.clamp(r.minFrameRate(), r.maxFrameRate());
                CMTime::new(1000, (fps * 1000.0).round() as i32)
            }
            None => CMTime::new(1000, (fps * 1000.0).round() as i32),
        };
        device.setActiveVideoMinFrameDuration(duration);
        device.setActiveVideoMaxFrameDuration(duration);

        let delegate = SampleDelegate::new(slot.clone(), tap.clone());
        let queue = DispatchQueue::new("arcade.capture", None);

        let video_out = AVCaptureVideoDataOutput::new();
        video_out.setAlwaysDiscardsLateVideoFrames(true);
        if !session.canAddOutput(&video_out) {
            device.unlockForConfiguration();
            return Err("Could not attach a video output".into());
        }
        session.addOutput(&video_out);

        // The first available format is the one that needs no conversion.
        // Take the first the renderer understands.
        let available: Vec<u32> =
            video_out.availableVideoCVPixelFormatTypes().iter().map(|n| n.unsignedIntValue()).collect();
        log::info!(
            "device format {} offers outputs {:?}",
            device_fourcc.as_string(),
            available.iter().map(|f| FourCc(*f).as_string()).collect::<Vec<_>>()
        );
        // Ask for the device's own format so nothing is converted on the way
        // in. A decoded MJPEG stream is taken as 4:2:2, which is what the
        // decoder produces. Failing both, the first format we can draw.
        let native = if req.mode.signal().compressed { FMT_2VUY } else { device_fourcc.0 };
        let chosen = if RENDERABLE.contains(&native) && available.contains(&native) {
            native
        } else {
            available.iter().copied().find(|f| RENDERABLE.contains(f)).unwrap_or(FMT_420V)
        };
        let key: &NSString = kCVPixelBufferPixelFormatTypeKey.as_ref();
        let value = NSNumber::new_u32(chosen);
        let value: &AnyObject = &value;
        let settings = NSDictionary::from_slices(&[key], &[value]);
        video_out.setVideoSettings(Some(&settings));
        video_out.setSampleBufferDelegate_queue(Some(ProtocolObject::from_ref(&*delegate)), Some(&queue));

        let mut audio_out = None;
        if let Some(id) = &req.audio_device_id {
            // Audio is optional: a failure here must not cost the picture.
            if let Some(audio_dev) = AVCaptureDevice::deviceWithUniqueID(&NSString::from_str(id)) {
                if let Ok(audio_in) = AVCaptureDeviceInput::deviceInputWithDevice_error(&audio_dev) {
                    let out = AVCaptureAudioDataOutput::new();
                    if session.canAddInput(&audio_in) && session.canAddOutput(&out) {
                        session.addInput(&audio_in);
                        session.addOutput(&out);
                        // One known sample layout, so a microphone can be
                        // mixed into recordings without format juggling.
                        let (pcm, bits) = (NSNumber::new_u32(kAudioFormatLinearPCM), NSNumber::new_u32(32));
                        let (yes, no) = (NSNumber::new_bool(true), NSNumber::new_bool(false));
                        let pairs: [(&NSString, &AnyObject); 5] = [
                            (AVFormatIDKey.unwrap(), &pcm),
                            (AVLinearPCMBitDepthKey.unwrap(), &bits),
                            (AVLinearPCMIsFloatKey.unwrap(), &yes),
                            (AVLinearPCMIsBigEndianKey.unwrap(), &no),
                            (AVLinearPCMIsNonInterleaved.unwrap(), &no),
                        ];
                        let keys: Vec<&NSString> = pairs.iter().map(|p| p.0).collect();
                        let values: Vec<&AnyObject> = pairs.iter().map(|p| p.1).collect();
                        out.setAudioSettings(Some(&NSDictionary::from_slices(&keys, &values)));
                        out.setSampleBufferDelegate_queue(Some(ProtocolObject::from_ref(&*delegate)), Some(&queue));
                        audio_out = Some(out);
                    }
                }
            }
        }

        session.commitConfiguration();
        session.startRunning();
        if !session.isRunning() {
            device.unlockForConfiguration();
            return Err("Capture session failed to start".into());
        }

        let negotiated =
            Negotiated { width: dims.width as u32, height: dims.height as u32, fps, signal: Some(req.mode.signal()) };
        Ok((Session { session, device, video_out, audio_out, _delegate: delegate, _queue: queue }, negotiated))
    }
}

enum Cmd {
    Start(StartRequest),
    Stop,
}

/// Owns a capture session on its own thread, so opening a device (which
/// blocks for the better part of a second) never stalls the UI.
pub struct Capture {
    tx: Sender<Cmd>,
    state: Arc<Mutex<CaptureState>>,
    pub slot: Arc<FrameSlot>,
}

impl Capture {
    pub fn new(tap: Option<Arc<dyn SampleTap>>, wake: impl Fn() + Send + Sync + Clone + 'static) -> Self {
        let (tx, rx) = channel();
        let state = Arc::new(Mutex::new(CaptureState::Idle));
        let slot = FrameSlot::new(wake.clone());
        {
            let state = state.clone();
            let slot = slot.clone();
            std::thread::Builder::new()
                .name("capture".into())
                .spawn(move || worker(rx, state, slot, tap, wake))
                .expect("spawn capture thread");
        }
        Self { tx, state, slot }
    }

    pub fn start(&self, req: StartRequest) {
        *self.state.lock() = CaptureState::Starting;
        let _ = self.tx.send(Cmd::Start(req));
    }

    pub fn stop(&self) {
        *self.state.lock() = CaptureState::Idle;
        let _ = self.tx.send(Cmd::Stop);
    }

    pub fn state(&self) -> CaptureState {
        self.state.lock().clone()
    }
}

fn worker(
    rx: Receiver<Cmd>,
    state: Arc<Mutex<CaptureState>>,
    slot: Arc<FrameSlot>,
    tap: Option<Arc<dyn SampleTap>>,
    wake: impl Fn(),
) {
    let mut session: Option<Session> = None;
    while let Ok(mut cmd) = rx.recv() {
        // Only the newest request matters.
        while let Ok(next) = rx.try_recv() {
            cmd = next;
        }
        autoreleasepool(|_| {
            // Release the device before reopening it.
            session = None;
            slot.take();
            match cmd {
                Cmd::Stop => {}
                Cmd::Start(req) => match open(&req, &slot, &tap) {
                    Ok((s, negotiated)) => {
                        session = Some(s);
                        let mut st = state.lock();
                        // A stop may have landed while the device was opening.
                        if matches!(*st, CaptureState::Starting) {
                            *st = CaptureState::Running(negotiated);
                        }
                    }
                    Err(e) => *state.lock() = CaptureState::Failed(e),
                },
            }
        });
        wake();
    }
}
