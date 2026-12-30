//! Media Foundation capture backend, with sound from WASAPI.
//!
//! The session picks the device's own media type and turns every converter
//! off, so uncompressed modes reach the GPU untouched and MJPEG reaches the
//! decoder in `jpeg.rs` as the device sent it. One thread waits on the
//! device and does nothing else; a second decodes and delivers, so a slow
//! frame costs a frame and never stalls the USB stream.

use std::collections::HashMap;
use std::ops::{Deref, DerefMut};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{sync_channel, Receiver, SyncSender, TrySendError};
use std::sync::{Arc, LazyLock, Once};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use windows::core::{GUID, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_DevNode_PropertyW, CM_Get_Device_Interface_PropertyW, CM_Locate_DevNodeW, CM_LOCATE_DEVNODE_PHANTOM,
    CR_SUCCESS,
};
use windows::Win32::Devices::Properties::{
    DEVPKEY_Device_ContainerId, DEVPKEY_Device_InstanceId, DEVPROPTYPE, DEVPROP_TYPE_GUID, DEVPROP_TYPE_STRING,
};
use windows::Win32::Foundation::{CloseHandle, ERROR_SUCCESS, E_ACCESSDENIED, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    IAudioCaptureClient, IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator, AUDCLNT_BUFFERFLAGS_SILENT,
    AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, WAVEFORMATEX,
};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::Win32::System::Com::{CoCreateInstance, CoIncrementMTAUsage, CoTaskMemFree, CLSCTX_ALL};
use windows::Win32::System::Registry::{RegGetValueW, HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetCurrentThread, SetPriorityClass, SetThreadPriority, WaitForSingleObject,
    ABOVE_NORMAL_PRIORITY_CLASS, THREAD_PRIORITY_HIGHEST,
};

use super::jpeg::Decoder;
use super::{
    is_capture_card, ColorMatrix, Failed, FourCc, FrameInfo, FrameSlot, Negotiated, Permission, PixelLayout, Plane,
    StartRequest, VideoDevice, VideoMode,
};
use crate::record::Time;

/// What the system's privacy settings call this app, and where they are.
pub const ACCESS_NAME: &str = "desktop apps";
pub const CAMERA_SETTINGS: &str = "Settings › Privacy & security › Camera";
pub const MICROPHONE_SETTINGS: &str = "Settings › Privacy & security › Microphone";

/// Start Media Foundation and COM for the whole process. Every function here
/// that touches either calls this first.
pub fn init() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: plain start-up calls. The multithreaded apartment stays for the life of the
        // process, so any thread that sets up no apartment of its own can use COM objects.
        unsafe {
            if let Err(e) = CoIncrementMTAUsage() {
                log::error!("COM did not start: {e}");
            }
            if let Err(e) = MFStartup(MF_VERSION, MFSTARTUP_FULL) {
                log::error!("Media Foundation did not start: {e}");
            }
            // With every core taken by other programs at the same priority, 4K60 fell to 9 fps.
            if let Err(e) = SetPriorityClass(GetCurrentProcess(), ABOVE_NORMAL_PRIORITY_CLASS) {
                log::warn!("priority: {e}");
            }
        }
        // The threads that share the work on each frame, which the capture's own thread waits for.
        let shared = rayon::ThreadPoolBuilder::new().start_handler(|_| raise_priority());
        if let Err(e) = shared.build_global() {
            log::warn!("frame threads: {e}");
        }
    });
}

/// A COM object that may be used from any thread.
pub struct Shared<T>(pub T);

// SAFETY: only wrapped round Media Foundation and WASAPI objects, which are free-threaded.
unsafe impl<T> Send for Shared<T> {}
// SAFETY: as above.
unsafe impl<T> Sync for Shared<T> {}

impl<T> Deref for Shared<T> {
    type Target = T;
    fn deref(&self) -> &T {
        &self.0
    }
}

// ---------------------------------------------------------------------------
// Time
// ---------------------------------------------------------------------------

/// A moment, or a length of time, in units of 100 ns: on the clock that
/// Media Foundation and WASAPI both stamp their samples with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Default)]
pub struct Ticks(pub i64);

impl Time for Ticks {
    const ZERO: Self = Self(0);
    fn seconds(self) -> f64 {
        self.0 as f64 / 1e7
    }
    fn plus(self, other: Self) -> Self {
        Self(self.0 + other.0)
    }
    fn minus(self, other: Self) -> Self {
        Self(self.0 - other.0)
    }
    fn is_zero(self) -> bool {
        self.0 == 0
    }
}

// ---------------------------------------------------------------------------
// Frames
// ---------------------------------------------------------------------------

/// Buffers handed back when the last user of a frame is done with it, so
/// that a session settles on a few and never allocates.
type Pool = Arc<Mutex<Vec<Vec<u8>>>>;

/// A pooled buffer holding one picture.
struct Pixels {
    data: Vec<u8>,
    pool: Pool,
}

impl Pixels {
    fn take(pool: &Pool) -> Self {
        Self { data: pool.lock().pop().unwrap_or_default(), pool: pool.clone() }
    }
}

impl Drop for Pixels {
    fn drop(&mut self) {
        self.pool.lock().push(std::mem::take(&mut self.data));
    }
}

impl Deref for Pixels {
    type Target = Vec<u8>;
    fn deref(&self) -> &Vec<u8> {
        &self.data
    }
}

impl DerefMut for Pixels {
    fn deref_mut(&mut self) -> &mut Vec<u8> {
        &mut self.data
    }
}

/// One captured frame. Clones share the pixels, which nothing writes to
/// once the frame has been delivered.
#[derive(Clone)]
pub struct Frame {
    pub info: FrameInfo,
    /// Device timestamp.
    pub time: Ticks,
    pixels: Arc<Pixels>,
}

impl Frame {
    /// Debug text of what the frame came with.
    pub fn describe(&self) -> String {
        format!("{:?} full_range={} {:?} {} bytes", self.info.layout, self.info.full_range, self.info.matrix, {
            self.pixels.len()
        })
    }

    /// Run `f` over the frame's pixel planes. Never `None` here; it can be
    /// where a frame's memory has to be locked to be read.
    pub fn with_planes<R>(&self, f: impl FnOnce(&[Plane]) -> R) -> Option<R> {
        let width = self.info.width as usize;
        Some(match self.info.layout {
            PixelLayout::Nv12 => {
                let (luma, chroma) = self.pixels.split_at(width * self.info.height as usize);
                f(&[Plane { data: luma, stride: width }, Plane { data: chroma, stride: width }])
            }
            PixelLayout::Uyvy | PixelLayout::Yuyv => f(&[Plane { data: &self.pixels, stride: width * 2 }]),
            PixelLayout::Bgra => f(&[Plane { data: &self.pixels, stride: width * 4 }]),
        })
    }

    #[cfg(test)]
    pub fn from_pixels(info: FrameInfo, time: Ticks, data: Vec<u8>) -> Self {
        Self { info, time, pixels: Arc::new(Pixels { data, pool: Pool::default() }) }
    }
}

/// Bytes one picture takes with no padding, and the bytes and rows of each plane.
fn planes_of(layout: PixelLayout, width: usize, height: usize) -> Vec<(usize, usize)> {
    match layout {
        PixelLayout::Nv12 => vec![(width, height), (width, height / 2)],
        PixelLayout::Uyvy | PixelLayout::Yuyv => vec![(width * 2, height)],
        PixelLayout::Bgra => vec![(width * 4, height)],
    }
}

/// Copy a picture whose rows are `stride` bytes apart into one without
/// padding. `false` if `from` is too short to hold it.
fn copy_picture(from: &[u8], stride: usize, planes: &[(usize, usize)], to: &mut Vec<u8>) -> bool {
    to.clear();
    let rows: usize = planes.iter().map(|p| p.1).sum();
    if stride == 0 || from.len() < stride * rows.max(1) - (stride - planes[planes.len() - 1].0.min(stride)) {
        return false;
    }
    if planes.iter().all(|p| p.0 == stride) {
        to.extend_from_slice(&from[..stride * rows]);
        return true;
    }
    let mut lines = from.chunks(stride);
    for &(bytes, rows) in planes {
        for line in lines.by_ref().take(rows) {
            let Some(line) = line.get(..bytes) else {
                return false;
            };
            to.extend_from_slice(line);
        }
    }
    true
}

// ---------------------------------------------------------------------------
// Sample taps (recording)
// ---------------------------------------------------------------------------

/// A block of the capture device's sound.
pub struct AudioBlock {
    /// When the first sample was captured, on the same clock as frames.
    pub time: Ticks,
    /// Interleaved, `AUDIO_CHANNELS` at `AUDIO_RATE`.
    pub samples: Vec<f32>,
}

/// Every session's sound is asked for in this form. Windows converts.
pub const AUDIO_RATE: u32 = 48_000;
pub const AUDIO_CHANNELS: usize = 2;

/// Receives every frame and block of sound as it arrives, on the capture
/// threads. The recorder implements this so it can write the device's own
/// frames with their own timestamps.
pub trait SampleTap: Send + Sync {
    fn video(&self, frame: &Frame);
    fn audio(&self, block: AudioBlock);
}

// ---------------------------------------------------------------------------
// Media types
// ---------------------------------------------------------------------------

/// The four-character code of a video subtype. Media Foundation's subtypes
/// are such a code, or an old Direct3D format number, in a fixed GUID.
#[allow(non_upper_case_globals)]
fn fourcc_of(subtype: &GUID) -> FourCc {
    match *subtype {
        MFVideoFormat_RGB32 | MFVideoFormat_ARGB32 => FourCc::new(b"BGRA"),
        _ => FourCc(subtype.data1.swap_bytes()),
    }
}

/// True for the formats the app draws or decodes, and can record. RGB is
/// left out: its rows run from the bottom up, and no device seen offers it alone.
fn usable(fourcc: FourCc) -> bool {
    fourcc == MJPEG || PixelLayout::of(fourcc.0).is_some_and(|(layout, _)| layout != PixelLayout::Bgra)
}

const MJPEG: FourCc = FourCc::new(b"MJPG");

/// An attribute holding two numbers: a size, or a fraction.
fn pair(kind: &IMFMediaType, key: &GUID) -> Option<(u32, u32)> {
    // SAFETY: reads an attribute by a key that outlives the call.
    let both = unsafe { kind.GetUINT64(key) }.ok()?;
    Some(((both >> 32) as u32, both as u32))
}

fn rate(kind: &IMFMediaType, key: &GUID) -> Option<f64> {
    pair(kind, key).filter(|r| r.1 != 0).map(|(n, d)| f64::from(n) / f64::from(d))
}

/// The modes a device's media types make, leaving out those that Windows adds
/// to the list itself. For a mode offered only as MJPEG it lists an NV12 one
/// beside it, which is its own decoder's output. That one would look like
/// the better picture, being uncompressed, and is the worse: a colour
/// resolution halved downwards, and later. It gives itself away by not
/// saying how far apart its rows are.
fn device_modes(types: &[(usize, usize, IMFMediaType)]) -> Vec<VideoMode> {
    let all: Vec<(VideoMode, bool)> = types
        .iter()
        .filter_map(|(stream, index, kind)| {
            // SAFETY: reads an attribute by a key that outlives the call.
            let rows_known = unsafe { kind.GetUINT32(&MF_MT_DEFAULT_STRIDE) }.is_ok();
            Some((mode_of(kind, *stream, *index)?, rows_known))
        })
        .collect();
    let decoded = |mode: &VideoMode| {
        all.iter().any(|(m, _)| {
            m.compressed && (m.width, m.height) == (mode.width, mode.height) && (m.max_fps - mode.max_fps).abs() < 0.01
        })
    };
    let kept = all.iter().filter(|(mode, rows_known)| mode.compressed || *rows_known || !decoded(mode));
    kept.map(|(mode, _)| mode.clone()).collect()
}

fn mode_of(kind: &IMFMediaType, stream: usize, index: usize) -> Option<VideoMode> {
    // SAFETY: reads an attribute by a key that outlives the call.
    let fourcc = fourcc_of(&unsafe { kind.GetGUID(&MF_MT_SUBTYPE) }.ok()?);
    let (width, height) = pair(kind, &MF_MT_FRAME_SIZE)?;
    let max_fps = rate(kind, &MF_MT_FRAME_RATE)?;
    if !usable(fourcc) || width == 0 || height == 0 {
        return None;
    }
    Some(VideoMode {
        width,
        height,
        fourcc,
        max_fps,
        min_fps: rate(kind, &MF_MT_FRAME_RATE_RANGE_MIN).map_or(max_fps, |min| min.min(max_fps)),
        compressed: fourcc == MJPEG,
        format_index: index,
        range_index: stream,
    })
}

// ---------------------------------------------------------------------------
// Enumeration and permissions
// ---------------------------------------------------------------------------

struct Found {
    id: String,
    name: String,
    activate: IMFActivate,
}

fn string(activate: &IMFActivate, key: &GUID) -> Option<String> {
    let (mut text, mut length) = (PWSTR::null(), 0);
    // SAFETY: on success the call hands over a null-terminated string, freed here once.
    unsafe {
        activate.GetAllocatedString(key, &mut text, &mut length).ok()?;
        let out = text.to_string().ok();
        CoTaskMemFree(Some(text.0 as *const _));
        out
    }
}

fn find_cameras() -> windows::core::Result<Vec<Found>> {
    init();
    let mut attributes = None;
    let (mut list, mut count) = (std::ptr::null_mut(), 0);
    // SAFETY: the out pointers are valid. The call hands over an array of `count` objects, each
    // taken out of it once, and the array itself is freed once.
    let devices: Vec<IMFActivate> = unsafe {
        MFCreateAttributes(&mut attributes, 1)?;
        let attributes = attributes.ok_or(windows::core::Error::empty())?;
        attributes.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID)?;
        MFEnumDeviceSources(&attributes, &mut list, &mut count)?;
        let devices = (0..count as usize).filter_map(|i| list.add(i).read()).collect();
        CoTaskMemFree(Some(list as *const _));
        devices
    };
    Ok(devices
        .into_iter()
        .filter_map(|activate| {
            let id = string(&activate, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK)?;
            let name = string(&activate, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME)?;
            Some(Found { id, name, activate })
        })
        .collect())
}

/// Every media type a device lists, with the stream and place it has.
fn media_types(activate: &IMFActivate) -> windows::core::Result<Vec<(usize, usize, IMFMediaType)>> {
    // SAFETY: Media Foundation calls on objects created here. The source is shut down before it
    // is let go, which it needs to be.
    unsafe {
        let source: IMFMediaSource = activate.ActivateObject()?;
        let read = || {
            let mut all = Vec::new();
            let presentation = source.CreatePresentationDescriptor()?;
            for stream in 0..presentation.GetStreamDescriptorCount()? {
                let (mut selected, mut descriptor) = (Default::default(), None);
                presentation.GetStreamDescriptorByIndex(stream, &mut selected, &mut descriptor)?;
                let handler = descriptor.ok_or(windows::core::Error::empty())?.GetMediaTypeHandler()?;
                if handler.GetMajorType()? != MFMediaType_Video {
                    continue;
                }
                for index in 0..handler.GetMediaTypeCount()? {
                    all.push((stream as usize, index as usize, handler.GetMediaTypeByIndex(index)?));
                }
            }
            Ok(all)
        };
        let all = read();
        let _ = source.Shutdown();
        let _ = activate.ShutdownObject();
        all
    }
}

/// Reading a device's modes opens it, and the device watcher asks once a
/// second, so they are read once for as long as the device stays connected.
/// A device that would not say is asked again after a while.
fn modes_of(device: &Found) -> Vec<VideoMode> {
    const ASK_AGAIN: Duration = Duration::from_secs(10);
    let mut known = MODES.lock();
    if let Some((asked, modes)) = known.get(&device.id) {
        if !modes.is_empty() || asked.elapsed() < ASK_AGAIN {
            return modes.clone();
        }
    }
    let modes: Vec<VideoMode> = match media_types(&device.activate) {
        Ok(types) => device_modes(&types),
        Err(e) => {
            log::warn!("{}: could not read its modes: {e}", device.name);
            Vec::new()
        }
    };
    known.insert(device.id.clone(), (Instant::now(), modes.clone()));
    modes
}

/// Modes by device, and when they were read.
type KnownModes = HashMap<String, (Instant, Vec<VideoMode>)>;

static MODES: LazyLock<Mutex<KnownModes>> = LazyLock::new(Default::default);

pub fn video_devices() -> Vec<VideoDevice> {
    let found = match find_cameras() {
        Ok(found) => found,
        Err(e) => {
            log::warn!("could not list cameras: {e}");
            return Vec::new();
        }
    };
    // A device back from being unplugged can offer other modes, on a slower port for one.
    MODES.lock().retain(|id, _| found.iter().any(|d| d.id == *id));
    let device = |d: &Found| VideoDevice {
        id: d.id.clone(),
        name: d.name.clone(),
        unit: instance_of(&d.id).and_then(|i| unit_of(&i)),
        modes: modes_of(d),
    };
    found.iter().map(device).collect()
}

/// The device instance behind a camera's symbolic link.
fn instance_of(link: &str) -> Option<String> {
    let mut text = [0u16; 400];
    let (mut kind, mut bytes) = (DEVPROPTYPE::default(), size_of_val(&text) as u32);
    // SAFETY: the buffer is as long as `bytes` says, and the link outlives the call.
    let result = unsafe {
        let link = HSTRING::from(link);
        let out = Some(text.as_mut_ptr().cast());
        CM_Get_Device_Interface_PropertyW(&link, &DEVPKEY_Device_InstanceId, &mut kind, out, &mut bytes, 0)
    };
    let text = String::from_utf16_lossy(text.get(..bytes as usize / 2)?);
    (result == CR_SUCCESS && kind == DEVPROP_TYPE_STRING).then(|| text.trim_end_matches('\0').to_string())
}

/// The physical device that an instance is a part of: what Windows calls its
/// container, which every function of one USB device shares.
fn unit_of(instance: &str) -> Option<String> {
    /// Stands for the computer itself, with all that is built into it.
    const COMPUTER: GUID = GUID::from_u128(0x00000000_0000_0000_ffff_ffffffffffff);
    let mut container = GUID::zeroed();
    let (mut kind, mut bytes) = (DEVPROPTYPE::default(), size_of::<GUID>() as u32);
    // SAFETY: the value goes into a GUID, whose size the call is told, and the strings outlive
    // the calls. A device just unplugged is still found, and still has its container.
    let result = unsafe {
        let mut node = 0;
        let found = CM_Locate_DevNodeW(&mut node, &HSTRING::from(instance), CM_LOCATE_DEVNODE_PHANTOM);
        if found != CR_SUCCESS {
            return None;
        }
        let out = Some((&raw mut container).cast());
        CM_Get_DevNode_PropertyW(node, &DEVPKEY_Device_ContainerId, &mut kind, out, &mut bytes, 0)
    };
    let known = result == CR_SUCCESS && kind == DEVPROP_TYPE_GUID;
    (known && container != COMPUTER && container != GUID::zeroed()).then(|| format!("{container:?}"))
}

/// The physical device an audio device is part of, by its endpoint id.
pub fn unit_of_sound(id: &str) -> Option<String> {
    unit_of(&format!("SWD\\MMDEVAPI\\{id}"))
}

/// Raw media types, for diagnosing what a device really offers.
pub fn dump_formats(name: &str) {
    let found = find_cameras().unwrap_or_default();
    for device in found.iter().filter(|d| d.name.to_lowercase().contains(&name.to_lowercase())) {
        println!("{}", device.name);
        let types = match media_types(&device.activate) {
            Ok(types) => types,
            Err(e) => {
                println!("  could not read its modes: {e}");
                continue;
            }
        };
        for (stream, index, kind) in types {
            // SAFETY: reads attributes by keys that outlive the calls.
            let (subtype, number) = unsafe {
                (kind.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default(), |key: &GUID| {
                    kind.GetUINT32(key).map_or("-".to_string(), |v| v.to_string())
                })
            };
            let (w, h) = pair(&kind, &MF_MT_FRAME_SIZE).unwrap_or_default();
            println!(
                "[{stream}:{index}] {} {w}x{h} {:.3} fps (from {:.3})  matrix {} range {} primaries {} transfer {}  \
                 stride {}{}",
                fourcc_of(&subtype).as_string(),
                rate(&kind, &MF_MT_FRAME_RATE).unwrap_or_default(),
                rate(&kind, &MF_MT_FRAME_RATE_RANGE_MIN).unwrap_or_default(),
                number(&MF_MT_YUV_MATRIX),
                number(&MF_MT_VIDEO_NOMINAL_RANGE),
                number(&MF_MT_VIDEO_PRIMARIES),
                number(&MF_MT_TRANSFER_FUNCTION),
                number(&MF_MT_DEFAULT_STRIDE),
                if usable(fourcc_of(&subtype)) { "" } else { "  (not used)" },
            );
        }
    }
}

/// The user's answer in Settings, Privacy, for one kind of device. An app
/// that is not from the Store cannot ask; it is let in or it is not, by a
/// switch for the whole computer, one for the user, and one for all such apps.
fn permission(kind: &str) -> Permission {
    let key = format!("Software\\Microsoft\\Windows\\CurrentVersion\\CapabilityAccessManager\\ConsentStore\\{kind}");
    let denied = |root: HKEY, key: &str| {
        let mut value = [0u16; 16];
        let mut bytes = std::mem::size_of_val(&value) as u32;
        // SAFETY: the buffer is as long as `bytes` says, and the strings outlive the call.
        let read = unsafe {
            RegGetValueW(
                root,
                &HSTRING::from(key),
                &HSTRING::from("Value"),
                RRF_RT_REG_SZ,
                None,
                Some(value.as_mut_ptr().cast()),
                Some(&mut bytes),
            )
        };
        read == ERROR_SUCCESS && String::from_utf16_lossy(&value).trim_end_matches('\0') == "Deny"
    };
    let unpackaged = format!("{key}\\NonPackaged");
    if denied(HKEY_LOCAL_MACHINE, &key) || denied(HKEY_CURRENT_USER, &key) || denied(HKEY_CURRENT_USER, &unpackaged) {
        Permission::Denied
    } else {
        Permission::Granted
    }
}

pub fn camera_permission() -> Permission {
    permission("webcam")
}

pub fn microphone_permission() -> Permission {
    permission("microphone")
}

/// There is nothing to ask on Windows, so this only gives the answer.
pub fn request_camera(done: impl Fn(bool) + Send + 'static) {
    done(camera_permission() == Permission::Granted);
}

pub fn request_microphone(done: impl Fn(bool) + Send + 'static) {
    done(microphone_permission() == Permission::Granted);
}

// ---------------------------------------------------------------------------
// Session
// ---------------------------------------------------------------------------

/// Run one piece of the capture thread's work. Nothing to set up here.
pub(super) fn scope<R>(work: impl FnOnce() -> R) -> R {
    work()
}

/// An open device. Dropping it closes the device.
pub(super) struct Session {
    stopping: Arc<AtomicBool>,
    source: Shared<IMFMediaSource>,
    /// Closed by the reader when it returns.
    reading: Receiver<()>,
    threads: Vec<JoinHandle<()>>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Relaxed);
        // The reader notices at the next frame. A device that has gone quiet has to be shut
        // down under it instead.
        let _ = self.reading.recv_timeout(Duration::from_millis(300));
        // SAFETY: shutting a source down is allowed from any thread at any time, and makes a
        // read in progress return.
        let _ = unsafe { self.source.Shutdown() };
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

fn explain(e: &windows::core::Error) -> String {
    match e.code() {
        MF_E_HW_MFT_FAILED_START_STREAMING | MF_E_VIDEO_RECORDING_DEVICE_PREEMPTED => {
            "Device is in use by another app".into()
        }
        MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED => "Device was disconnected".into(),
        E_ACCESSDENIED => "Windows blocked the device. Check Camera under Privacy & security in Settings".into(),
        code => format!("{} ({:#010x})", e.message(), code.0),
    }
}

/// How the frames of the chosen mode are to be read.
#[derive(Clone, Copy)]
struct Format {
    width: usize,
    height: usize,
    /// `None` for MJPEG, which is decoded to `Yuyv`.
    layout: Option<PixelLayout>,
    stride: usize,
    full_range: bool,
    matrix: ColorMatrix,
}

impl Format {
    #[allow(non_upper_case_globals)]
    fn of(kind: &IMFMediaType, mode: &VideoMode, card: bool) -> Self {
        let (width, height) = (mode.width as usize, mode.height as usize);
        let layout = PixelLayout::of(mode.fourcc.0).filter(|_| !mode.compressed);
        // SAFETY: reads attributes by keys that outlive the calls.
        let number = |key: &GUID| unsafe { kind.GetUINT32(key) }.ok().map(|v| v as i32);
        let tight = layout.map_or(0, |(l, _)| planes_of(l, width, height)[0].0);
        let tagged = match number(&MF_MT_YUV_MATRIX).map(MFVideoTransferMatrix) {
            Some(MFVideoTransferMatrix_BT709) => Some(ColorMatrix::Bt709),
            Some(MFVideoTransferMatrix_BT601) => Some(ColorMatrix::Bt601),
            Some(MFVideoTransferMatrix_BT2020_10 | MFVideoTransferMatrix_BT2020_12) => Some(ColorMatrix::Bt2020),
            _ => None,
        };
        let wide = number(&MF_MT_VIDEO_NOMINAL_RANGE) == Some(MFNominalRange_0_255.0);
        // A webcam's JPEG is an ordinary one: BT.601, using every code value. A capture card
        // packs the video signal it was given into JPEG as it is. Its media types say full
        // range all the same, as they do for any JPEG, so that is not asked.
        let photo = mode.compressed && !card;
        Self {
            width,
            height,
            layout: layout.map(|l| l.0),
            stride: number(&MF_MT_DEFAULT_STRIDE)
                .map(|s| s.unsigned_abs() as usize)
                .filter(|s| *s >= tight)
                .unwrap_or(tight),
            full_range: photo || !mode.compressed && (wide || layout.is_some_and(|l| l.1)),
            matrix: if photo { ColorMatrix::Bt601 } else { tagged.unwrap_or(ColorMatrix::assumed(height)) },
        }
    }
}

/// A sample on its way from the thread that waits to the one that decodes.
struct Arrival {
    sample: Shared<IMFSample>,
    time: Ticks,
    at: Instant,
}

/// Arrivals that may wait to be decoded. More than one so that a single
/// slow frame is caught up on; few, since every one waiting is latency.
const WAITING: usize = 3;

pub(super) fn open(
    req: &StartRequest,
    slot: &Arc<FrameSlot>,
    tap: &Option<Arc<dyn SampleTap>>,
    failed: Failed,
) -> Result<(Session, Negotiated), String> {
    init();
    let found = find_cameras().map_err(|e| explain(&e))?;
    let device = found.iter().find(|d| d.id == req.device_id).ok_or("Device is no longer connected")?;
    let stream = req.mode.range_index as u32;
    let mut fps = req.mode.max_fps;
    // SAFETY: Media Foundation calls on objects created here, with pointers that outlive them. A
    // source that is not handed on in a session is shut down.
    let (source, reader, kind) = unsafe {
        let source: IMFMediaSource = device.activate.ActivateObject().map_err(|e| explain(&e))?;
        let mut set_up = || -> windows::core::Result<_> {
            let mut attributes = None;
            MFCreateAttributes(&mut attributes, 2)?;
            let attributes = attributes.ok_or(windows::core::Error::empty())?;
            attributes.SetUINT32(&MF_READWRITE_DISABLE_CONVERTERS, 1)?;
            attributes.SetUINT32(&MF_LOW_LATENCY, 1)?;
            let reader = MFCreateSourceReaderFromMediaSource(&source, &attributes)?;
            reader.SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)?;
            reader.SetStreamSelection(stream, true)?;
            let kind = reader.GetNativeMediaType(stream, req.mode.format_index as u32)?;
            // The device's own fraction is left alone at the top of a range, so 59.94 stays exact.
            if (req.fps - fps).abs() >= 0.01 && req.fps < fps && req.fps >= req.mode.min_fps {
                fps = req.fps;
                let (n, d) = ((fps * 1000.0).round() as u64, 1000u64);
                kind.SetUINT64(&MF_MT_FRAME_RATE, n << 32 | d)?;
            }
            reader.SetCurrentMediaType(stream, None, &kind)?;
            Ok((reader, kind))
        };
        match set_up() {
            Ok((reader, kind)) => (source.clone(), reader, kind),
            Err(e) => {
                let _ = source.Shutdown();
                return Err(explain(&e));
            }
        }
    };
    let offered = mode_of(&kind, req.mode.range_index, req.mode.format_index);
    if offered.is_none_or(|m| (m.width, m.height, m.fourcc) != (req.mode.width, req.mode.height, req.mode.fourcc)) {
        // SAFETY: the source is not used again.
        let _ = unsafe { source.Shutdown() };
        return Err("Device modes changed; pick the resolution again".into());
    }
    let format = Format::of(&kind, &req.mode, is_capture_card(&device.name, &device.id));

    let stopping = Arc::new(AtomicBool::new(false));
    let (arrivals, waiting) = sync_channel::<Arrival>(WAITING);
    let (reading_tx, reading) = sync_channel::<()>(0);
    let mut threads = Vec::new();
    {
        let (slot, tap) = (slot.clone(), tap.clone());
        let decode = move || deliver(format, waiting, &slot, tap.as_deref());
        threads.push(std::thread::Builder::new().name("frames".into()).spawn(decode).map_err(|e| e.to_string())?);
    }
    {
        let (slot, stopping, reader) = (slot.clone(), stopping.clone(), Shared(reader));
        let read = move || {
            let result = read(&reader, stream, &arrivals, &slot, &stopping);
            // The reader has to be gone before the session is, or the device stays open.
            drop(reader);
            if let (Err(e), false) = (result, stopping.load(Ordering::Relaxed)) {
                failed(e);
            }
            drop(reading_tx);
        };
        threads.push(std::thread::Builder::new().name("device".into()).spawn(read).map_err(|e| e.to_string())?);
    }
    if let (Some(id), Some(tap)) = (req.audio_device_id.clone(), tap.clone()) {
        let stopping = stopping.clone();
        let listen = move || {
            // Sound is optional: a failure here must not cost the picture.
            if let Err(e) = listen(&id, &*tap, &stopping) {
                log::warn!("sound for recordings: {e}");
            }
        };
        threads.push(std::thread::Builder::new().name("sound".into()).spawn(listen).map_err(|e| e.to_string())?);
    }
    let negotiated =
        Negotiated { width: req.mode.width, height: req.mode.height, fps, signal: Some(req.mode.signal()) };
    Ok((Session { stopping, source: Shared(source), reading, threads }, negotiated))
}

fn raise_priority() {
    // SAFETY: the handle is a constant that stands for the calling thread.
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
}

/// Wait on the device and pass on what it sends, until told to stop.
fn read(
    reader: &IMFSourceReader,
    stream: u32,
    arrivals: &SyncSender<Arrival>,
    slot: &FrameSlot,
    stopping: &AtomicBool,
) -> Result<(), String> {
    raise_priority();
    let mut begun = false;
    while !stopping.load(Ordering::Relaxed) {
        let (mut flags, mut stamp, mut sample) = (0u32, 0i64, None);
        // SAFETY: the out pointers are valid for the call.
        unsafe { reader.ReadSample(stream, 0, None, Some(&mut flags), Some(&mut stamp), Some(&mut sample)) }
            .map_err(|e| explain(&e))?;
        let at = Instant::now();
        if flags & (MF_SOURCE_READERF_ENDOFSTREAM.0 | MF_SOURCE_READERF_ERROR.0) as u32 != 0 {
            return Err("Device stopped sending video".into());
        }
        let Some(sample) = sample else {
            // The device says that it has nothing for this moment, as it does while it starts.
            if begun && flags & MF_SOURCE_READERF_STREAMTICK.0 as u32 != 0 {
                slot.dropped();
            }
            continue;
        };
        begun = true;
        // SAFETY: reads an attribute by a key that outlives the call.
        let time = unsafe { sample.GetUINT64(&MFSampleExtension_DeviceTimestamp) }.map_or(stamp, |t| t as i64);
        match arrivals.try_send(Arrival { sample: Shared(sample), time: Ticks(time), at }) {
            Ok(()) => {}
            Err(TrySendError::Full(_)) => slot.dropped(),
            Err(TrySendError::Disconnected(_)) => return Err("Decoding stopped".into()),
        }
    }
    Ok(())
}

/// The bytes of a sample, given to `f`.
fn with_bytes<R>(sample: &IMFSample, f: impl FnOnce(&[u8]) -> R) -> windows::core::Result<R> {
    // SAFETY: a locked buffer's pointer is good for the length it gives until it is unlocked,
    // after `f` is done with the slice.
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer()?;
        let (mut start, mut length) = (std::ptr::null_mut(), 0);
        buffer.Lock(&mut start, None, Some(&mut length))?;
        let bytes = if start.is_null() { &[][..] } else { std::slice::from_raw_parts(start, length as usize) };
        let out = f(bytes);
        buffer.Unlock()?;
        Ok(out)
    }
}

/// Where finished frames go.
struct Output<'a> {
    format: Format,
    slot: &'a FrameSlot,
    tap: Option<&'a dyn SampleTap>,
    begun: AtomicBool,
}

/// A frame's pixels, or why there are none.
type Filled = Result<Pixels, String>;

impl Output<'_> {
    fn hand_out(&self, filled: Filled, time: Ticks, at: Instant) {
        let pixels = match filled {
            Ok(pixels) => pixels,
            // Devices send a few empty or partial frames as they start.
            Err(e) => {
                if self.begun.load(Ordering::Relaxed) {
                    self.slot.dropped();
                }
                log::debug!("frame skipped: {e}");
                return;
            }
        };
        self.begun.store(true, Ordering::Relaxed);
        let format = &self.format;
        let info = FrameInfo {
            width: format.width as u32,
            height: format.height as u32,
            layout: format.layout.unwrap_or(PixelLayout::Yuyv),
            full_range: format.full_range,
            matrix: format.matrix,
            decoded: false,
            normalized: false,
            pts: time.seconds(),
            arrived: at,
        };
        let frame = Frame { info, time, pixels: Arc::new(pixels) };
        // The screen first. Nothing the recorder does can change the frame or hold it up.
        self.slot.push(frame.clone());
        if let Some(tap) = self.tap {
            tap.video(&frame);
        }
    }
}

/// A frame being decoded on another thread.
struct Coming {
    filled: Receiver<Filled>,
    time: Ticks,
    at: Instant,
}

/// Threads for decoding whole frames side by side. Not the ones that share
/// the work on a single frame: a thread of those that waits for its share of
/// a recorder's conversion would take up a whole decode meanwhile, and hold
/// the conversion up for as long as that takes.
fn decoding_threads() -> Result<rayon::ThreadPool, rayon::ThreadPoolBuildError> {
    rayon::ThreadPoolBuilder::new()
        .num_threads((rayon::current_num_threads() * 3 / 4).clamp(1, 4))
        .thread_name(|_| "jpeg".into())
        .start_handler(|_| raise_priority())
        // The frame is reported as failed by its channel closing.
        .panic_handler(|_| log::error!("the JPEG decoder panicked"))
        .build()
}

/// Turn arrivals into frames and hand them out, until there are no more.
///
/// A frame is finished before the next is begun, and a JPEG with restart
/// markers is shared between the cores meanwhile. One without them can only
/// be decoded by one core, which at 4K60 takes most of a frame's time or
/// more. From a device that sends those, a few are decoded side by side, and
/// a second thread hands them out in the order they came. That raises the
/// rate, and while the computer keeps up no frame waits for another.
fn deliver(format: Format, waiting: Receiver<Arrival>, slot: &FrameSlot, tap: Option<&dyn SampleTap>) {
    raise_priority();
    let decoder = Arc::new(Decoder::new());
    let (pool, coded) = (Pool::default(), Pool::default());
    let planes = planes_of(format.layout.unwrap_or(PixelLayout::Yuyv), format.width, format.height);
    let output = Output { format, slot, tap, begun: AtomicBool::new(false) };
    let compressed = format.layout.is_none();
    // Whether this device's frames divide, once one has been read.
    let mut divides = if compressed { None } else { Some(true) };
    std::thread::scope(|scope| {
        let mut ahead: Option<(rayon::ThreadPool, SyncSender<Coming>)> = None;
        for Arrival { sample, time, at } in waiting {
            if divides.is_none() {
                divides = with_bytes(&sample, |bytes| decoder.divides(bytes)).ok().flatten();
                if divides == Some(false) {
                    match decoding_threads() {
                        Ok(threads) => {
                            // With the one being waited for, as many as there are threads.
                            let (tx, coming) = sync_channel::<Coming>(threads.current_num_threads() - 1);
                            let output = &output;
                            scope.spawn(move || {
                                raise_priority();
                                for Coming { filled, time, at } in coming {
                                    let filled = filled.recv().unwrap_or_else(|_| Err("decoding stopped".into()));
                                    output.hand_out(filled, time, at);
                                }
                            });
                            ahead = Some((threads, tx));
                        }
                        Err(e) => log::warn!("decoding one frame at a time: {e}"),
                    }
                }
            }
            let mut pixels = Pixels::take(&pool);
            if let Some((threads, ahead)) = &ahead {
                let mut jpeg = Pixels::take(&coded);
                let copied = with_bytes(&sample, |bytes| {
                    jpeg.clear();
                    jpeg.extend_from_slice(bytes);
                });
                // The device gets its buffer back before anything else.
                drop(sample);
                let (tx, filled) = sync_channel(1);
                // Waits while enough are under way, and the arrivals behind it wait or are dropped.
                if ahead.send(Coming { filled, time, at }).is_err() {
                    return;
                }
                let decoder = decoder.clone();
                threads.spawn(move || {
                    let decoded = match copied {
                        Ok(()) => decoder.decode(&jpeg, format.width, format.height, &mut pixels),
                        Err(_) => Err("no data"),
                    };
                    let _ = tx.send(decoded.map(|()| pixels).map_err(String::from));
                });
                continue;
            }
            let filled = with_bytes(&sample, |bytes| {
                if compressed {
                    decoder.decode(bytes, format.width, format.height, &mut pixels)
                } else if copy_picture(bytes, format.stride, &planes, &mut pixels) {
                    Ok(())
                } else {
                    Err("frame cut short")
                }
            });
            drop(sample);
            let filled = filled.map_err(|e| e.to_string()).and_then(|r| r.map_err(String::from));
            output.hand_out(filled.map(|()| pixels), time, at);
        }
    });
}

/// Read the capture device's sound and hand it to the tap, until told to stop.
fn listen(id: &str, tap: &dyn SampleTap, stopping: &AtomicBool) -> windows::core::Result<()> {
    struct Event(HANDLE);
    impl Drop for Event {
        fn drop(&mut self) {
            // SAFETY: the handle was created below and is closed once.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
    raise_priority();
    let frame_bytes = AUDIO_CHANNELS * size_of::<f32>();
    let format = WAVEFORMATEX {
        wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
        nChannels: AUDIO_CHANNELS as u16,
        nSamplesPerSec: AUDIO_RATE,
        nAvgBytesPerSec: AUDIO_RATE * frame_bytes as u32,
        nBlockAlign: frame_bytes as u16,
        wBitsPerSample: 32,
        cbSize: 0,
    };
    // SAFETY: COM calls on objects created here, with pointers that outlive them. A captured
    // packet is read only between `GetBuffer` and `ReleaseBuffer`, for the length it was given with.
    unsafe {
        let all: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = all.GetDevice(PCWSTR(HSTRING::from(id).as_ptr()))?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        let options = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
            | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
            | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        // Room for a fifth of a second, so that a busy moment loses nothing.
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, options, 2_000_000, 0, &format, None)?;
        let ready = Event(CreateEventW(None, false, false, None)?);
        client.SetEventHandle(ready.0)?;
        let capture: IAudioCaptureClient = client.GetService()?;
        client.Start()?;
        let mut next = Ticks::ZERO;
        let mut listen = || -> windows::core::Result<()> {
            while !stopping.load(Ordering::Relaxed) {
                if WaitForSingleObject(ready.0, 100) != WAIT_OBJECT_0 {
                    continue;
                }
                while capture.GetNextPacketSize()? > 0 {
                    let (mut data, mut frames, mut flags, mut stamp) = (std::ptr::null_mut(), 0u32, 0u32, 0u64);
                    capture.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut stamp))?;
                    let count = frames as usize * AUDIO_CHANNELS;
                    let samples = if data.is_null() || flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 {
                        vec![0.0; count]
                    } else {
                        std::slice::from_raw_parts(data.cast::<f32>(), count).to_vec()
                    };
                    capture.ReleaseBuffer(frames)?;
                    let stamped = flags & AUDCLNT_BUFFERFLAGS_TIMESTAMP_ERROR.0 as u32 == 0;
                    let time = if stamped || next.is_zero() { Ticks(stamp as i64) } else { next };
                    next = time.plus(Ticks(i64::from(frames) * 10_000_000 / i64::from(AUDIO_RATE)));
                    tap.audio(AudioBlock { time, samples });
                }
            }
            Ok(())
        };
        // Stopped whichever way that ended, before the event it signals is closed.
        let result = listen();
        let _ = client.Stop();
        drop(capture);
        drop(client);
        drop(ready);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subtypes_give_their_codes() {
        assert_eq!(fourcc_of(&MFVideoFormat_NV12), FourCc::new(b"NV12"));
        assert_eq!(fourcc_of(&MFVideoFormat_MJPG), MJPEG);
        assert_eq!(fourcc_of(&MFVideoFormat_YUY2).friendly(), "YUY2");
        assert!(!usable(fourcc_of(&MFVideoFormat_RGB32)));
        assert!(!usable(fourcc_of(&MFVideoFormat_H264)));
    }

    /// A media type as a device lists it.
    fn listed(subtype: &GUID, size: (u64, u64), fps: u64, stride: Option<u32>) -> IMFMediaType {
        init();
        // SAFETY: sets attributes on a fresh media type by keys that outlive the calls.
        unsafe {
            let kind = MFCreateMediaType().unwrap();
            kind.SetGUID(&MF_MT_SUBTYPE, subtype).unwrap();
            kind.SetUINT64(&MF_MT_FRAME_SIZE, size.0 << 32 | size.1).unwrap();
            kind.SetUINT64(&MF_MT_FRAME_RATE, fps << 32 | 1).unwrap();
            if let Some(stride) = stride {
                kind.SetUINT32(&MF_MT_DEFAULT_STRIDE, stride).unwrap();
            }
            kind
        }
    }

    #[test]
    fn modes_windows_decodes_itself_are_left_out() {
        let types = [
            // The shape of what a ShadowCast 3 lists.
            (0, 0, listed(&MFVideoFormat_MJPG, (3840, 2160), 60, None)),
            (0, 1, listed(&MFVideoFormat_NV12, (3840, 2160), 60, None)),
            (0, 2, listed(&MFVideoFormat_MJPG, (3840, 2160), 30, None)),
            (0, 3, listed(&MFVideoFormat_NV12, (3840, 2160), 30, Some(3840))),
            (0, 4, listed(&MFVideoFormat_H264, (1920, 1080), 60, None)),
            // A camera that does not say, with no MJPEG it could have come from.
            (1, 0, listed(&MFVideoFormat_YUY2, (640, 480), 30, None)),
        ];
        let kept: Vec<_> = device_modes(&types).iter().map(|m| (m.range_index, m.format_index)).collect();
        assert_eq!(kept, [(0, 0), (0, 2), (0, 3), (1, 0)]);
    }

    #[test]
    fn padding_is_left_behind() {
        // NV12, 4x2, rows 6 bytes apart.
        let from = [1, 2, 3, 4, 0, 0, 5, 6, 7, 8, 0, 0, 9, 10, 11, 12, 0, 0];
        let planes = planes_of(PixelLayout::Nv12, 4, 2);
        let mut to = Vec::new();
        assert!(copy_picture(&from, 6, &planes, &mut to));
        assert_eq!(to, (1..=12).collect::<Vec<u8>>());
        // The last row may come without its padding, but not short.
        assert!(copy_picture(&from[..16], 6, &planes, &mut to));
        assert!(!copy_picture(&from[..15], 6, &planes, &mut to));
        assert!(copy_picture(&[7; 12], 4, &planes, &mut to));
        assert!(!copy_picture(&[7; 11], 4, &planes, &mut to));
    }

    #[test]
    fn a_dropped_frame_gives_its_buffer_back() {
        let pool = Pool::default();
        let mut pixels = Pixels::take(&pool);
        pixels.resize(100, 1);
        let address = pixels.as_ptr();
        drop(pixels);
        assert_eq!(Pixels::take(&pool).as_ptr(), address);
    }

    fn webcam_and_card(mode: &VideoMode) -> [Format; 2] {
        init();
        // SAFETY: a fresh media type with no attributes set.
        let kind = unsafe { MFCreateMediaType() }.unwrap();
        [Format::of(&kind, mode, false), Format::of(&kind, mode, true)]
    }

    #[test]
    fn a_cards_jpeg_is_video_and_a_webcams_is_a_photo() {
        let mut mode = VideoMode {
            width: 1920,
            height: 1080,
            fourcc: MJPEG,
            max_fps: 60.0,
            min_fps: 60.0,
            compressed: true,
            format_index: 0,
            range_index: 0,
        };
        let [webcam, card] = webcam_and_card(&mode);
        assert_eq!((webcam.full_range, webcam.matrix), (true, ColorMatrix::Bt601));
        assert_eq!((card.full_range, card.matrix), (false, ColorMatrix::Bt709));
        (mode.fourcc, mode.compressed) = (FourCc::new(b"NV12"), false);
        for format in webcam_and_card(&mode) {
            assert_eq!((format.full_range, format.matrix, format.stride), (false, ColorMatrix::Bt709, 1920));
        }
    }

    /// Keeps what a recorder would be given.
    #[derive(Default)]
    struct Kept(Mutex<Vec<(i64, Vec<u8>)>>);

    impl SampleTap for Kept {
        fn video(&self, frame: &Frame) {
            let pixels = frame.pixels.iter().copied().step_by(97).collect();
            self.0.lock().push((frame.time.0, pixels));
        }
        fn audio(&self, _: AudioBlock) {}
    }

    fn sample(bytes: &[u8]) -> Shared<IMFSample> {
        // SAFETY: a new buffer is filled up to the length it was made with, while it is locked.
        unsafe {
            let buffer = MFCreateMemoryBuffer(bytes.len() as u32).unwrap();
            let mut start = std::ptr::null_mut();
            buffer.Lock(&mut start, None, None).unwrap();
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), start, bytes.len());
            buffer.Unlock().unwrap();
            buffer.SetCurrentLength(bytes.len() as u32).unwrap();
            let sample = MFCreateSample().unwrap();
            sample.AddBuffer(&buffer).unwrap();
            Shared(sample)
        }
    }

    fn jpeg_format(width: usize, height: usize) -> Format {
        let matrix = ColorMatrix::Bt709;
        Format { width, height, layout: None, stride: 0, full_range: false, matrix }
    }

    /// Run frames through `deliver` as fast as it takes them. Gives what
    /// reached the recorder, how many were dropped, and how long it took.
    fn delivered(size: (usize, usize), frames: &[&[u8]]) -> (Vec<(i64, Vec<u8>)>, u64, Duration) {
        init();
        let (slot, kept) = (FrameSlot::new(|| {}), Kept::default());
        let samples: Vec<_> = frames.iter().map(|f| sample(f)).collect();
        let (tx, waiting) = sync_channel(WAITING);
        let began = Instant::now();
        std::thread::scope(|scope| {
            scope.spawn(|| deliver(jpeg_format(size.0, size.1), waiting, &slot, Some(&kept)));
            for (i, sample) in samples.into_iter().enumerate() {
                tx.send(Arrival { sample, time: Ticks(i as i64), at: Instant::now() }).unwrap();
            }
            drop(tx);
        });
        (kept.0.into_inner(), slot.stats.dropped.load(Ordering::Relaxed), began.elapsed())
    }

    #[test]
    fn frames_decoded_side_by_side_come_out_whole_and_in_order() {
        let whole: [&[u8]; 3] = [
            include_bytes!("testdata/422.jpg"),
            include_bytes!("testdata/420.jpg"),
            include_bytes!("testdata/444.jpg"),
        ];
        let divided: &[u8] = include_bytes!("testdata/422r.jpg");
        let decoder = Decoder::new();
        let sampled = |jpeg: &[u8]| {
            let mut out = Vec::new();
            decoder.decode(jpeg, 96, 72, &mut out).unwrap();
            out.into_iter().step_by(97).collect::<Vec<u8>>()
        };
        // Damaged frames fail at once, and so finish ahead of those before them.
        let of = |i: usize| match i % 7 {
            0 | 4 => &whole[0][..60],
            5 => divided,
            _ => whole[i % 3],
        };
        for first in [whole[0], divided] {
            let mut frames: Vec<&[u8]> = vec![first];
            frames.extend((1..400).map(of));
            let (kept, dropped, _) = delivered((96, 72), &frames);
            let good: Vec<usize> = (0..frames.len()).filter(|i| frames[*i].len() > 60).collect();
            assert_eq!(kept.iter().map(|k| k.0 as usize).collect::<Vec<_>>(), good);
            assert_eq!(dropped as usize, frames.len() - good.len());
            for (at, pixels) in &kept {
                assert!(*pixels == sampled(frames[*at as usize]), "frame {at}");
            }
        }
    }

    /// Prints the rate that frames can be taken at. `NIGHTPORT_JPEG` and
    /// `NIGHTPORT_JPEG_SIZE` are as for `time_per_jpeg`.
    #[test]
    #[ignore]
    fn rate_of_jpegs() {
        let jpeg = std::fs::read(std::env::var("NIGHTPORT_JPEG").expect("NIGHTPORT_JPEG")).unwrap();
        let size = std::env::var("NIGHTPORT_JPEG_SIZE").expect("NIGHTPORT_JPEG_SIZE");
        let (w, h) = size.split_once('x').unwrap();
        let (kept, dropped, took) = delivered((w.parse().unwrap(), h.parse().unwrap()), &vec![&jpeg[..]; 300]);
        println!("{} KB: {:.0} fps, {dropped} dropped", jpeg.len() / 1000, kept.len() as f64 / took.as_secs_f64());
    }

    /// Does what a recorder does to every frame, a conversion shared between
    /// the cores, and keeps how long each took.
    #[derive(Default)]
    struct Converting(Mutex<Vec<f64>>);

    impl SampleTap for Converting {
        fn video(&self, frame: &Frame) {
            use rayon::prelude::*;
            let began = Instant::now();
            let mut out = vec![0u8; frame.pixels.len()];
            let rows = frame.info.width as usize * 2 * 16;
            out.par_chunks_mut(rows).zip(frame.pixels.par_chunks(rows)).for_each(|(to, from)| {
                to.iter_mut().zip(from).for_each(|(to, from)| *to = (u16::from(*from) * 219 / 255) as u8 + 16);
            });
            std::hint::black_box(&out);
            self.0.lock().push(began.elapsed().as_secs_f64() * 1e3);
        }
        fn audio(&self, _: AudioBlock) {}
    }

    /// Sends JPEGs at 60 a second for ten seconds, and prints what was lost
    /// and how long a recorder's conversion took beside them.
    #[test]
    #[ignore]
    fn recording_beside_jpegs() {
        init();
        let jpeg = std::fs::read(std::env::var("NIGHTPORT_JPEG").expect("NIGHTPORT_JPEG")).unwrap();
        let size = std::env::var("NIGHTPORT_JPEG_SIZE").expect("NIGHTPORT_JPEG_SIZE");
        let (w, h) = size.split_once('x').unwrap();
        let format = jpeg_format(w.parse().unwrap(), h.parse().unwrap());
        let (slot, tap) = (FrameSlot::new(|| {}), Converting::default());
        let (tx, waiting) = sync_channel(WAITING);
        let mut lost = 0;
        std::thread::scope(|scope| {
            scope.spawn(|| deliver(format, waiting, &slot, Some(&tap)));
            let began = Instant::now();
            for i in 0..600u32 {
                std::thread::sleep((began + Duration::from_secs(1) / 60 * i).saturating_duration_since(Instant::now()));
                let arrival = Arrival { sample: sample(&jpeg), time: Ticks(i64::from(i)), at: Instant::now() };
                lost += u32::from(tx.try_send(arrival).is_err());
            }
            drop(tx);
        });
        let mut times = tap.0.into_inner();
        times.sort_by(f64::total_cmp);
        let at = |part: f64| times[((times.len() - 1) as f64 * part) as usize];
        println!("lost {lost} of 600; conversion median {:.1} ms, 95% {:.1}, worst {:.1}", at(0.5), at(0.95), at(1.0));
    }

    /// Needs `NIGHTPORT_UNITS` to hold a camera's instance id and an audio
    /// device's endpoint id with `|` between, of one device that has been
    /// connected to this computer at some time.
    #[test]
    #[ignore]
    fn a_cards_picture_and_sound_are_one_unit() {
        let ids = std::env::var("NIGHTPORT_UNITS").expect("NIGHTPORT_UNITS");
        let (camera, sound) = ids.split_once('|').unwrap();
        let unit = unit_of(camera);
        println!("{unit:?}");
        assert!(unit.is_some());
        assert_eq!(unit, unit_of_sound(sound));
    }

    #[test]
    fn an_unknown_device_has_no_unit() {
        assert_eq!(unit_of("USB\\VID_0000&PID_0000\\none"), None);
        assert_eq!(unit_of_sound("none"), None);
        assert_eq!(instance_of("none"), None);
    }
}
