//! Platform-neutral capture: modes, frames, and the thread that owns a
//! session. The backends are AVFoundation (macos.rs) and Media Foundation
//! (windows.rs), behind the same surface.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::Instant;

use parking_lot::Mutex;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::*;
#[cfg(windows)]
mod jpeg;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

/// Found in the names that capture cards give themselves.
const CARD_NAMES: [&str; 14] = [
    "shadowcast",
    "genki",
    "elgato",
    "avermedia",
    "cam link",
    "capture",
    "hdmi",
    "mirabox",
    "ripsaw",
    "live gamer",
    "nzxt signal",
    "evga xr1",
    "usb3 video",
    "usb3.0 video",
];

/// Webcams from makers of capture cards.
const WEBCAM_NAMES: [&str; 3] = ["facecam", "webcam", "live streamer cam"];

/// USB makers whose video devices are all capture chips. MacroSilicon's are
/// inside most cards sold without a well-known name, and those call
/// themselves anything. The larger makers sell webcams as well.
const CARD_MAKERS: [&str; 2] = ["534d", "345f"];

/// True when a device is a capture card, as far as its name and id tell,
/// rather than a camera.
pub fn is_capture_card(name: &str, id: &str) -> bool {
    let (name, id) = (name.to_lowercase(), id.to_lowercase());
    // Windows writes the maker as "vid_534d"; macOS ends its id with maker and product, "0x1420000534d2109".
    let maker = match id.split_once("vid_") {
        Some((_, rest)) => rest.get(..4),
        None if id.starts_with("0x") => id.len().checked_sub(8).and_then(|at| id.get(at..at + 4)),
        None => None,
    };
    if maker.is_some_and(|m| CARD_MAKERS.contains(&m)) {
        return true;
    }
    // Not to be confused with "USB Video Device", which is what Windows calls a webcam.
    name == "usb video" || CARD_NAMES.iter().any(|h| name.contains(h)) && !WEBCAM_NAMES.iter().any(|h| name.contains(h))
}

/// Four-character code, as the device reports it.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct FourCc(pub u32);

impl FourCc {
    pub const fn new(s: &[u8; 4]) -> Self {
        Self(u32::from_be_bytes(*s))
    }
    pub fn as_string(self) -> String {
        let b = self.0.to_be_bytes();
        if b.iter().all(|c| c.is_ascii_graphic() || *c == b' ') {
            String::from_utf8_lossy(&b).into_owned()
        } else {
            format!("{:#010x}", self.0)
        }
    }
    /// True when the device sends compressed frames that are decoded here.
    pub fn is_compressed(self) -> bool {
        self.rank() == 3
    }
    /// Lower keeps more of the signal.
    pub fn rank(self) -> u32 {
        match &self.0.to_be_bytes() {
            b"BGRA" => 0,
            b"2vuy" | b"yuvs" | b"v210" | b"UYVY" | b"YUY2" => 1,
            b"420v" | b"420f" | b"x420" | b"xf20" | b"NV12" => 2,
            _ => 3,
        }
    }
    /// Chroma detail the format carries.
    pub fn chroma(self) -> &'static str {
        match self.rank() {
            0 => "4:4:4",
            1 => "4:2:2",
            2 => "4:2:0",
            _ => "compressed",
        }
    }
    /// Name a human recognises from capture card spec sheets.
    pub fn friendly(self) -> &'static str {
        match &self.0.to_be_bytes() {
            b"420v" | b"420f" | b"NV12" => "NV12",
            b"2vuy" | b"UYVY" => "UYVY",
            b"yuvs" | b"YUY2" => "YUY2",
            b"dmb1" | b"jpeg" | b"mjpg" | b"MJPG" => "MJPEG",
            b"BGRA" => "BGRA",
            b"avc1" => "H.264",
            b"hvc1" => "HEVC",
            _ => "other",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct VideoMode {
    pub width: u32,
    pub height: u32,
    pub fourcc: FourCc,
    /// Highest frame rate in this range.
    pub max_fps: f64,
    pub min_fps: f64,
    /// True when the device sends this mode compressed, to be decoded on
    /// arrival. macOS reports such modes with an uncompressed code, so this is
    /// inferred by the backend rather than read from `fourcc`.
    pub compressed: bool,
    /// Backend index of the device format this mode came from.
    pub format_index: usize,
    /// Backend index of the frame rate range inside that format. Windows
    /// lists each rate as a format of its own, and this is the device's
    /// stream instead.
    pub range_index: usize,
}

/// How a mode carries the picture, as far as the user cares.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Signal {
    pub fourcc: FourCc,
    pub compressed: bool,
}

impl Signal {
    /// Lower keeps more of the picture.
    pub fn rank(self) -> u32 {
        if self.compressed {
            3
        } else {
            self.fourcc.rank()
        }
    }
    pub fn label(self) -> String {
        if self.compressed {
            "MJPEG (compressed)".to_string()
        } else {
            format!("{} {} uncompressed", self.fourcc.friendly(), self.fourcc.chroma())
        }
    }
    /// Stable key for settings.
    pub fn key(self) -> String {
        format!("{}{}", self.fourcc.as_string(), if self.compressed { "+c" } else { "" })
    }
}

impl VideoMode {
    pub fn signal(&self) -> Signal {
        Signal { fourcc: self.fourcc, compressed: self.compressed || self.fourcc.is_compressed() }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct VideoDevice {
    pub id: String,
    pub name: String,
    /// The physical device this is a part of, where the system says. A
    /// card's sound input is another part of the same one.
    pub unit: Option<String>,
    pub modes: Vec<VideoMode>,
}

impl VideoDevice {
    pub fn is_card(&self) -> bool {
        is_capture_card(&self.name, &self.id)
    }

    /// Distinct resolutions, largest first.
    pub fn resolutions(&self) -> Vec<(u32, u32)> {
        let mut v: Vec<(u32, u32)> = self.modes.iter().map(|m| (m.width, m.height)).collect();
        v.sort_by(|a, b| (b.0 * b.1).cmp(&(a.0 * a.1)).then(b.0.cmp(&a.0)));
        v.dedup();
        v
    }

    /// Distinct frame rates offered at a resolution, highest first.
    pub fn frame_rates(&self, w: u32, h: u32) -> Vec<f64> {
        let mut v: Vec<f64> = self.modes.iter().filter(|m| m.width == w && m.height == h).map(|m| m.max_fps).collect();
        v.sort_by(|a, b| b.partial_cmp(a).unwrap());
        v.dedup_by(|a, b| (*a - *b).abs() < 0.01);
        v
    }

    /// Signals offered at an exact resolution and rate, best first.
    pub fn signals(&self, w: u32, h: u32, fps: f64) -> Vec<Signal> {
        let mut v: Vec<Signal> = self
            .modes
            .iter()
            .filter(|m| m.width == w && m.height == h && (m.max_fps - fps).abs() < 0.01)
            .map(|m| m.signal())
            .collect();
        v.sort_by_key(|s| s.rank());
        v.dedup();
        v
    }

    /// Pick the mode for a request: nearest resolution, then nearest rate,
    /// then the named signal if given, otherwise the one that keeps the most
    /// of the picture (4:2:2 over 4:2:0 over compressed).
    pub fn pick_mode(&self, w: u32, h: u32, fps: f64, signal: Option<&str>) -> Option<&VideoMode> {
        let score = |m: &VideoMode| -> (u64, u64, u32) {
            let res = ((m.width as i64 - w as i64).abs() + (m.height as i64 - h as i64).abs()) as u64;
            let rate = ((m.max_fps - fps).abs() * 1000.0) as u64;
            let sig = m.signal();
            let fmt = if signal == Some(sig.key().as_str()) { 0 } else { 1 + sig.rank() };
            (res, rate, fmt)
        };
        self.modes.iter().min_by_key(|m| score(m))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PixelLayout {
    /// Two planes: full-res Y, half-res interleaved CbCr.
    Nv12,
    /// Packed 4:2:2, byte order Cb Y0 Cr Y1.
    Uyvy,
    /// Packed 4:2:2, byte order Y0 Cb Y1 Cr.
    Yuyv,
    /// Packed 8-bit BGRA.
    Bgra,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ColorMatrix {
    Bt601,
    Bt709,
    Bt2020,
}

impl ColorMatrix {
    /// The matrix to assume for a picture `height` lines tall that does not
    /// say: high definition is BT.709, anything smaller BT.601.
    pub fn assumed(height: usize) -> Self {
        if height >= 720 {
            Self::Bt709
        } else {
            Self::Bt601
        }
    }
}

impl PixelLayout {
    /// How a CoreVideo or Media Foundation pixel format is laid out and whether it is full
    /// range. `None` for formats the app does not handle.
    pub fn of(format: u32) -> Option<(Self, bool)> {
        Some(match &format.to_be_bytes() {
            b"420v" | b"NV12" => (Self::Nv12, false),
            b"420f" => (Self::Nv12, true),
            b"2vuy" | b"UYVY" => (Self::Uyvy, false),
            b"yuvs" | b"YUY2" => (Self::Yuyv, false),
            b"BGRA" => (Self::Bgra, true),
            _ => return None,
        })
    }
}

pub struct Plane<'a> {
    pub data: &'a [u8],
    pub stride: usize,
}

/// What the session actually negotiated, for the status readout.
#[derive(Clone, Debug, Default)]
pub struct Negotiated {
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    pub signal: Option<Signal>,
}

/// Counters the capture thread updates and the UI reads.
#[derive(Default)]
pub struct CaptureStats {
    pub frames: AtomicU64,
    pub dropped: AtomicU64,
}

/// Latest-frame mailbox. The capture thread overwrites, the renderer takes.
/// A frame the renderer never got to is simply replaced: showing the newest
/// frame is always right for a live view.
pub struct FrameSlot {
    latest: Mutex<Option<Frame>>,
    pub stats: CaptureStats,
    intervals: Mutex<FpsMeter>,
    wake: Box<dyn Fn() + Send + Sync>,
}

impl FrameSlot {
    pub fn new(wake: impl Fn() + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            latest: Mutex::new(None),
            stats: CaptureStats::default(),
            intervals: Mutex::new(FpsMeter::default()),
            wake: Box::new(wake),
        })
    }

    pub fn push(&self, frame: Frame) {
        self.intervals.lock().tick(frame.info.pts);
        self.stats.frames.fetch_add(1, Ordering::Relaxed);
        *self.latest.lock() = Some(frame);
        (self.wake)();
    }

    pub fn take(&self) -> Option<Frame> {
        self.latest.lock().take()
    }

    pub fn dropped(&self) {
        self.stats.dropped.fetch_add(1, Ordering::Relaxed);
    }

    /// Frame rate measured from device timestamps over the last second.
    pub fn measured_fps(&self) -> f64 {
        self.intervals.lock().fps()
    }
}

#[derive(Default)]
struct FpsMeter {
    stamps: std::collections::VecDeque<f64>,
}

impl FpsMeter {
    fn tick(&mut self, pts: f64) {
        if let Some(&last) = self.stamps.back() {
            if pts < last || pts - last > 1.0 {
                self.stamps.clear();
            }
        }
        self.stamps.push_back(pts);
        while self.stamps.len() > 2 && pts - self.stamps[0] > 1.0 {
            self.stamps.pop_front();
        }
    }
    fn fps(&self) -> f64 {
        if self.stamps.len() < 2 {
            return 0.0;
        }
        let span = self.stamps.back().unwrap() - self.stamps[0];
        if span <= 0.0 {
            0.0
        } else {
            (self.stamps.len() - 1) as f64 / span
        }
    }
}

#[derive(Clone)]
pub struct FrameInfo {
    pub width: u32,
    pub height: u32,
    pub layout: PixelLayout,
    pub full_range: bool,
    pub matrix: ColorMatrix,
    /// True when the frame went through the system's JPEG decoder rather than
    /// straight off the wire, which on macOS shows as a buffer without colour
    /// tags. Never on Windows: JPEG is decoded here, to the values the device
    /// coded.
    pub decoded: bool,
    /// True when the recorder has already rewritten this frame's levels to
    /// ordinary limited range.
    pub normalized: bool,
    /// Device presentation timestamp in seconds.
    pub pts: f64,
    pub arrived: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Permission {
    Granted,
    Denied,
    NotDetermined,
}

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

/// Told when a session that opened stops by itself, with what to show.
type Failed = Box<dyn Fn(String) + Send>;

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
    wake: impl Fn() + Send + Clone + 'static,
) {
    let mut session: Option<Session> = None;
    while let Ok(mut cmd) = rx.recv() {
        // Only the newest request matters.
        while let Ok(next) = rx.try_recv() {
            cmd = next;
        }
        scope(|| {
            // Release the device before reopening it.
            session = None;
            slot.take();
            let Cmd::Start(req) = cmd else { return };
            let failed: Failed = {
                let (state, wake) = (state.clone(), wake.clone());
                Box::new(move |e| {
                    let mut st = state.lock();
                    // Not after a stop: the user is done with this session.
                    if !matches!(*st, CaptureState::Idle) {
                        *st = CaptureState::Failed(e);
                    }
                    drop(st);
                    wake();
                })
            };
            match open(&req, &slot, &tap, failed) {
                Ok((s, negotiated)) => {
                    session = Some(s);
                    let mut st = state.lock();
                    // A stop may have landed while the device was opening.
                    if matches!(*st, CaptureState::Starting) {
                        *st = CaptureState::Running(negotiated);
                    }
                }
                Err(e) => *state.lock() = CaptureState::Failed(e),
            }
        });
        wake();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(w: u32, h: u32, fps: f64, fourcc: &[u8; 4], compressed: bool, format_index: usize) -> VideoMode {
        VideoMode {
            width: w,
            height: h,
            fourcc: FourCc::new(fourcc),
            compressed,
            max_fps: fps,
            min_fps: fps,
            format_index,
            range_index: 0,
        }
    }

    /// The shape of what a ShadowCast 3 reports on macOS.
    fn card() -> VideoDevice {
        VideoDevice {
            id: "card".into(),
            name: "Card".into(),
            unit: None,
            modes: vec![
                mode(1280, 720, 120.0, b"yuvs", false, 0),
                mode(1280, 720, 60.0, b"yuvs", false, 0),
                mode(1280, 720, 60.0, b"420v", false, 1),
                mode(1280, 720, 120.0, b"420v", true, 2),
                mode(1280, 720, 60.0, b"420v", true, 2),
                mode(1920, 1080, 60.0, b"yuvs", false, 3),
                mode(1920, 1080, 120.0, b"420v", false, 4),
                mode(1920, 1080, 60.0, b"420v", false, 4),
                mode(3840, 2160, 30.0, b"420v", false, 5),
                mode(3840, 2160, 60.0, b"420v", true, 6),
                mode(3840, 2160, 30.0, b"420v", true, 6),
            ],
        }
    }

    #[test]
    fn capture_cards_are_told_from_webcams() {
        let stick = r"\\?\usb#vid_534d&pid_2109&mi_00#7&1&0&0000#{e5323777-f976-4f5b-9b55-b94699c46e44}\global";
        let webcam = r"\\?\usb#vid_046d&pid_0825&mi_00#7&1&0&0000#{e5323777-f976-4f5b-9b55-b94699c46e44}\global";
        for (name, id) in [
            ("ShadowCast 3", ""),
            ("USB Video", webcam),
            ("USB3. 0 capture", ""),
            ("C1-2 USB3 Video", ""),
            ("Game Capture HD60 X", ""),
            ("Elgato 4K X", ""),
            ("Cam Link 4K", ""),
            ("Live Gamer Ultra-Video", ""),
            ("Razer Ripsaw HD HDMI", ""),
            ("Anything", stick),
            ("Anything", "0x1420000534d2109"),
        ] {
            assert!(is_capture_card(name, id), "{name} {id}");
        }
        for (name, id) in [
            ("USB Video Device", webcam),
            ("Elgato Facecam MK.2", ""),
            ("AVerMedia Live Streamer CAM 313", ""),
            ("Razer Kiyo Pro", ""),
            ("FaceTime HD Camera", "0x8020000005ac8514"),
            ("Camera", "0x534d"),
            ("Camera", ""),
        ] {
            assert!(!is_capture_card(name, id), "{name} {id}");
        }
    }

    #[test]
    fn best_signal_keeps_the_most_chroma() {
        let card = card();
        assert_eq!(card.pick_mode(1920, 1080, 60.0, None).unwrap().format_index, 3);
        assert_eq!(card.pick_mode(1280, 720, 120.0, None).unwrap().format_index, 0);
    }

    #[test]
    fn uncompressed_beats_compressed_at_the_same_rate() {
        let card = card();
        assert_eq!(card.pick_mode(3840, 2160, 30.0, None).unwrap().format_index, 5);
        // Only the compressed mode reaches 4K60.
        assert_eq!(card.pick_mode(3840, 2160, 60.0, None).unwrap().format_index, 6);
    }

    #[test]
    fn a_named_signal_wins() {
        let card = card();
        let m = card.pick_mode(1280, 720, 60.0, Some("420v+c")).unwrap();
        assert!(m.compressed);
        let m = card.pick_mode(1280, 720, 60.0, Some("420v")).unwrap();
        assert_eq!(m.format_index, 1);
    }

    #[test]
    fn rate_matters_more_than_signal() {
        let card = card();
        let m = card.pick_mode(1920, 1080, 120.0, None).unwrap();
        assert_eq!((m.format_index, m.max_fps), (4, 120.0));
    }

    #[test]
    fn signals_are_listed_best_first() {
        let labels: Vec<String> = card().signals(1280, 720, 60.0).iter().map(|s| s.label()).collect();
        assert_eq!(labels, ["YUY2 4:2:2 uncompressed", "NV12 4:2:0 uncompressed", "MJPEG (compressed)"]);
    }

    #[test]
    fn frame_rates_are_distinct_and_descending() {
        assert_eq!(card().frame_rates(1280, 720), [120.0, 60.0]);
    }
}
