//! Loopback latency test:
//! `arcade --latency [--mode WxH@FPS] [--signal KEY] [--samples N]`.
//!
//! Needs the Mac's own video output cabled into the capture card, so the
//! card captures a display this process can draw on. A borderless window on
//! that display flips between black and white at random intervals, and each
//! flip is timed from the moment it is drawn to the arrival of the first
//! captured frame that shows it. `docs/verifying.md` says what the number
//! covers.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui_wgpu::{self, wgpu};
use egui::{Color32, ViewportBuilder, ViewportCommand, ViewportId};
use parking_lot::Mutex;

use crate::capture::{self, Capture, CaptureState, Frame, PixelLayout, Plane, StartRequest};
use crate::selftest;

/// Mean luma above this is white. Black arrives at 16 to 30 and white at
/// 200 to 235 depending on how often the range was compressed on the way.
const BRIGHT: f32 = 112.0;
/// All displays stay black this long before the search starts.
const SETTLE: Duration = Duration::from_millis(1500);
/// Black gap before each display is tried, so the last one's white has left
/// the card.
const PROBE_GAP: Duration = Duration::from_millis(600);
/// How long each display is held white while looking for it in the capture.
const PROBE_HOLD: Duration = Duration::from_millis(1200);
/// A flip not seen by then is counted as missed.
const FLIP_TIMEOUT: Duration = Duration::from_secs(3);
const MAX_MISSES: u32 = 5;
const NO_FRAMES: Duration = Duration::from_secs(8);

/// Exit code when no display reaches the card.
const EXIT_NOT_CABLED: i32 = 2;

/// A display as the window server places it: global points, origin at the
/// top left of the main display.
#[derive(Clone, Copy, Debug)]
struct Display {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
    refresh: f64,
}

mod cg {
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct Rect {
        pub x: f64,
        pub y: f64,
        pub width: f64,
        pub height: f64,
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        pub fn CGGetOnlineDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
        pub fn CGDisplayBounds(display: u32) -> Rect;
        pub fn CGDisplayCopyDisplayMode(display: u32) -> *mut std::ffi::c_void;
        pub fn CGDisplayModeGetRefreshRate(mode: *mut std::ffi::c_void) -> f64;
        pub fn CGDisplayModeRelease(mode: *mut std::ffi::c_void);
    }
}

/// Every connected display. The online list, because the active list comes
/// back empty in a process that has not opened a window yet.
fn displays() -> Vec<Display> {
    let mut ids = [0u32; 16];
    let mut count = 0u32;
    // SAFETY: the list pointer is valid for the 16 entries passed as the maximum, and the count
    // pointer for one.
    if unsafe { cg::CGGetOnlineDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) } != 0 {
        return Vec::new();
    }
    ids[..count as usize]
        .iter()
        .map(|&id| {
            // SAFETY: `id` came from the online display list. The mode is checked for null before
            // use and released once, here.
            unsafe {
                let b = cg::CGDisplayBounds(id);
                let mode = cg::CGDisplayCopyDisplayMode(id);
                let refresh = if mode.is_null() {
                    0.0
                } else {
                    let r = cg::CGDisplayModeGetRefreshRate(mode);
                    cg::CGDisplayModeRelease(mode);
                    r
                };
                Display { x: b.x, y: b.y, width: b.width, height: b.height, refresh }
            }
        })
        .collect()
}

/// Mean luma of the middle eighth of the picture, each way.
fn centre_luma(layout: PixelLayout, width: usize, height: usize, plane: &Plane) -> f32 {
    // Bytes per pixel in the first plane, and where the luma (green, for
    // BGRA) sits in each.
    let (step, offset) = match layout {
        PixelLayout::Nv12 => (1, 0),
        PixelLayout::Uyvy => (2, 1),
        PixelLayout::Yuyv => (2, 0),
        PixelLayout::Bgra => (4, 1),
    };
    let (w, h) = ((width / 8).max(1), (height / 8).max(1));
    let (x0, y0) = ((width - w) / 2, (height - h) / 2);
    let mut sum = 0u64;
    let mut n = 0u64;
    for y in (y0..y0 + h).step_by(4) {
        let row = y * plane.stride;
        for x in (x0..x0 + w).step_by(4) {
            if let Some(&v) = plane.data.get(row + x * step + offset) {
                sum += u64::from(v);
                n += 1;
            }
        }
    }
    if n == 0 {
        0.0
    } else {
        sum as f32 / n as f32
    }
}

fn frame_is_bright(frame: &Frame) -> Option<bool> {
    let i = &frame.info;
    frame
        .with_planes(|planes| centre_luma(i.layout, i.width as usize, i.height as usize, &planes[0]))
        .map(|luma| luma > BRIGHT)
}

/// A level change the window has drawn and the capture has not shown yet.
#[derive(Clone, Copy)]
struct Flip {
    at: Instant,
    white: bool,
}

#[derive(Default)]
struct Shared {
    pending: Mutex<Option<Flip>>,
    /// Level of the newest captured frame.
    bright: AtomicBool,
    frames: AtomicU64,
    /// Milliseconds from each flip to the frame that showed it.
    samples: Mutex<Vec<f64>>,
    /// What the card delivers, from the first frame.
    feed: Mutex<Option<String>>,
}

impl Shared {
    /// Called for every captured frame, in arrival order.
    fn saw(&self, bright: bool, arrived: Instant) {
        self.bright.store(bright, Ordering::Relaxed);
        self.frames.fetch_add(1, Ordering::Relaxed);
        let mut pending = self.pending.lock();
        if let Some(flip) = *pending {
            if flip.white == bright && arrived >= flip.at {
                self.samples.lock().push((arrived - flip.at).as_secs_f64() * 1000.0);
                *pending = None;
            }
        }
    }
}

#[derive(Debug, PartialEq)]
struct Summary {
    min: f64,
    median: f64,
    p95: f64,
    max: f64,
}

fn summarise(samples: &[f64]) -> Option<Summary> {
    let mut s = samples.to_vec();
    s.sort_by(f64::total_cmp);
    let at = |p: f64| s[((p * s.len() as f64).ceil() as usize).clamp(1, s.len()) - 1];
    (!s.is_empty()).then(|| Summary { min: s[0], median: at(0.5), p95: at(0.95), max: s[s.len() - 1] })
}

enum Phase {
    /// Everything black, waiting for the card's first frames.
    Settle {
        since: Instant,
    },
    /// Trying one display: black for `PROBE_GAP`, then white.
    Probe {
        display: usize,
        since: Instant,
    },
    Measure {
        display: usize,
        white: bool,
        next_flip: Option<Instant>,
    },
}

enum Outcome {
    Done { display: Display, misses: u32, fps: f64 },
    NotCabled,
    Failed(String),
}

struct Test {
    capture: Capture,
    shared: Arc<Shared>,
    displays: Vec<Display>,
    phase: Phase,
    wanted: usize,
    misses: u32,
    rng: u64,
    outcome: Arc<Mutex<Option<Outcome>>>,
}

impl Test {
    /// Milliseconds until the next flip: 250 to 650, so flips do not fall
    /// into step with the display's or the card's frame clock.
    fn pause(&mut self) -> Duration {
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        Duration::from_micros(250_000 + self.rng % 400_000)
    }

    fn finish(&mut self, ctx: &egui::Context, outcome: Outcome) {
        *self.outcome.lock() = Some(outcome);
        ctx.send_viewport_cmd(ViewportCommand::Close);
    }

    /// Move the test on, and return which displays to cover and which of
    /// them is white for the frame about to be drawn.
    fn step(&mut self, ctx: &egui::Context, now: Instant) -> (std::ops::Range<usize>, Option<usize>) {
        let all = 0..self.displays.len();
        if let CaptureState::Failed(e) = self.capture.state() {
            self.finish(ctx, Outcome::Failed(e));
            return (all, None);
        }
        match self.phase {
            Phase::Settle { since } => {
                let waited = now - since;
                if self.shared.frames.load(Ordering::Relaxed) == 0 {
                    if waited > NO_FRAMES {
                        self.finish(ctx, Outcome::Failed("no frames arrived from the card".into()));
                    }
                } else if waited > SETTLE {
                    self.phase = Phase::Probe { display: 0, since: now };
                }
                (all, None)
            }
            Phase::Probe { display, since } => {
                let waited = now - since;
                if waited < PROBE_GAP {
                    return (all, None);
                }
                if self.shared.bright.load(Ordering::Relaxed) {
                    let d = self.displays[display];
                    println!(
                        "the card is capturing display {} ({:.0}x{:.0} points, {:.0} Hz)",
                        display + 1,
                        d.width,
                        d.height,
                        d.refresh
                    );
                    self.phase = Phase::Measure { display, white: true, next_flip: Some(now + PROBE_GAP) };
                    return (display..display + 1, Some(display));
                }
                if waited > PROBE_GAP + PROBE_HOLD {
                    if display + 1 == self.displays.len() {
                        self.finish(ctx, Outcome::NotCabled);
                        return (all, None);
                    }
                    self.phase = Phase::Probe { display: display + 1, since: now };
                    return (all, None);
                }
                (all, Some(display))
            }
            Phase::Measure { display, mut white, mut next_flip } => {
                let taken = self.shared.samples.lock().len();
                if taken >= self.wanted {
                    let done = Outcome::Done {
                        display: self.displays[display],
                        misses: self.misses,
                        fps: self.capture.slot.measured_fps(),
                    };
                    self.finish(ctx, done);
                    return (display..display + 1, white.then_some(display));
                }
                let pending = *self.shared.pending.lock();
                match (pending, next_flip) {
                    (None, None) => next_flip = Some(now + self.pause()),
                    (None, Some(t)) if now >= t => {
                        white = !white;
                        next_flip = None;
                        *self.shared.pending.lock() = Some(Flip { at: now, white });
                    }
                    (Some(flip), _) if now - flip.at > FLIP_TIMEOUT => {
                        *self.shared.pending.lock() = None;
                        self.misses += 1;
                        if self.misses > MAX_MISSES {
                            self.finish(ctx, Outcome::Failed("the capture stopped following the flashes".into()));
                        }
                    }
                    _ => {}
                }
                self.phase = Phase::Measure { display, white, next_flip };
                (display..display + 1, white.then_some(display))
            }
        }
    }
}

impl eframe::App for Test {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let (covered, white) = self.step(&ctx, Instant::now());
        let taken = self.shared.samples.lock().len();
        ui.label(match self.phase {
            Phase::Settle { .. } => "Waiting for the card".to_string(),
            Phase::Probe { display, .. } => format!("Looking for the card on display {}", display + 1),
            Phase::Measure { .. } => format!("Measuring: {taken} of {}", self.wanted),
        });
        for i in covered {
            let d = self.displays[i];
            let fill = if white == Some(i) { Color32::WHITE } else { Color32::BLACK };
            let builder = ViewportBuilder::default()
                .with_title("Genki Arcade latency test")
                .with_position([d.x as f32, d.y as f32])
                .with_inner_size([d.width as f32, d.height as f32])
                .with_decorations(false)
                .with_window_level(egui::WindowLevel::AlwaysOnTop);
            ctx.show_viewport_immediate(ViewportId::from_hash_of(("flash", i)), builder, |ui, _| {
                ui.painter().rect_filled(ui.max_rect(), 0.0, fill);
            });
        }
        ctx.request_repaint_after(Duration::from_millis(1));
    }
}

/// Run the test. Returns the process exit code.
pub fn run() -> i32 {
    if let Err(e) = selftest::camera_access() {
        eprintln!("latency test failed: {e}");
        return 1;
    }
    let devices = capture::video_devices();
    let want = selftest::arg("--device").unwrap_or_else(|| "shadowcast".into()).to_lowercase();
    let Some(dev) = devices.iter().find(|d| d.name.to_lowercase().contains(&want)) else {
        eprintln!("latency test failed: device not found");
        return 1;
    };
    let (mode, fps) = match selftest::mode_arg(dev) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("latency test failed: {e}");
            return 1;
        }
    };
    let wanted = selftest::arg("--samples").and_then(|s| s.parse().ok()).unwrap_or(100);
    let asked_fps = fps.min(mode.max_fps);
    let mode_line = format!("{}x{} @{asked_fps:.0} {}", mode.width, mode.height, mode.signal().label());
    println!("device {}  mode {mode_line}", dev.name);
    println!("flashing every display to find the card, then {wanted} flips on that one");

    let shared = Arc::new(Shared::default());
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let capture = Capture::new(None, move || {
        let _ = tx.send(());
    });
    {
        let shared = shared.clone();
        let slot = capture.slot.clone();
        std::thread::Builder::new()
            .name("latency".into())
            .spawn(move || {
                while rx.recv().is_ok() {
                    let Some(frame) = slot.take() else { continue };
                    let i = &frame.info;
                    shared.feed.lock().get_or_insert_with(|| format!("{}x{} {:?}", i.width, i.height, i.layout));
                    if let Some(bright) = frame_is_bright(&frame) {
                        shared.saw(bright, i.arrived);
                    }
                }
            })
            .expect("spawn latency thread");
    }
    capture.start(StartRequest { device_id: dev.id.clone(), fps: asked_fps, mode, audio_device_id: None });

    let outcome = Arc::new(Mutex::new(None));
    let test = Test {
        capture,
        shared: shared.clone(),
        displays: displays(),
        phase: Phase::Settle { since: Instant::now() },
        wanted,
        misses: 0,
        rng: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0x9E37_79B9_7F4A_7C15, |d| d.as_nanos() as u64 | 1),
        outcome: outcome.clone(),
    };
    if test.displays.is_empty() {
        eprintln!("latency test failed: no displays found");
        return 1;
    }
    let options = eframe::NativeOptions {
        viewport: ViewportBuilder::default().with_title("Genki Arcade latency test").with_inner_size([320.0, 60.0]),
        renderer: eframe::Renderer::Wgpu,
        wgpu_options: egui_wgpu::WgpuConfiguration {
            surface: egui_wgpu::SurfaceConfig {
                present_mode: wgpu::PresentMode::AutoNoVsync,
                desired_maximum_frame_latency: Some(1),
            },
            ..Default::default()
        },
        ..Default::default()
    };
    let ran = eframe::run_native(
        "Genki Arcade latency test",
        options,
        Box::new(move |_| Ok(Box::new(test) as Box<dyn eframe::App>)),
    );
    if let Err(e) = ran {
        eprintln!("latency test failed: {e}");
        return 1;
    }

    let outcome = outcome.lock().take();
    match outcome {
        Some(Outcome::Done { display, misses, fps }) => {
            let samples = shared.samples.lock().clone();
            let Some(s) = summarise(&samples) else {
                eprintln!("latency test failed: no samples");
                return 1;
            };
            println!("feed {}  measured {fps:.2} fps", shared.feed.lock().clone().unwrap_or_default());
            if fps < asked_fps * 0.9 {
                println!(
                    "WARNING: the card delivered {fps:.0} fps in a {asked_fps:.0} fps mode, so these numbers do not \
                     describe that mode. Set the looped display to 60 Hz (see docs/verifying.md)."
                );
            }
            println!(
                "{} flips, {misses} missed: min {:.1}  median {:.1}  p95 {:.1}  max {:.1} ms",
                samples.len(),
                s.min,
                s.median,
                s.p95,
                s.max
            );
            println!(
                "Covers: this Mac drawing the flip and sending it out at {:.0} Hz, the card, USB, and decoding, \
                 up to the frame reaching the app.",
                display.refresh
            );
            println!("Leaves out: the app's upload and draw (stats overlay) and the viewer's own panel.");
            0
        }
        Some(Outcome::NotCabled) => {
            eprintln!(
                "No display reached the card. Cable this Mac's video output into the card's input, check that \
                 the card shows up as a display in System Settings, and run again."
            );
            EXIT_NOT_CABLED
        }
        Some(Outcome::Failed(e)) => {
            eprintln!("latency test failed: {e}");
            1
        }
        None => {
            eprintln!("latency test stopped before it finished");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn luma_is_read_from_the_right_byte_of_each_layout() {
        // 16x16, luma 200, everything else 7.
        let cases = [
            (PixelLayout::Nv12, 1, vec![200u8]),
            (PixelLayout::Uyvy, 2, vec![7, 200]),
            (PixelLayout::Yuyv, 2, vec![200, 7]),
            (PixelLayout::Bgra, 4, vec![7, 200, 7, 7]),
        ];
        for (layout, step, pixel) in cases {
            let data: Vec<u8> = pixel.iter().copied().cycle().take(16 * 16 * step).collect();
            let plane = Plane { data: &data, stride: 16 * step };
            assert_eq!(centre_luma(layout, 16, 16, &plane), 200.0, "{layout:?}");
        }
    }

    #[test]
    fn only_the_middle_of_the_picture_counts() {
        let mut data = vec![255u8; 64 * 64];
        for y in 28..36 {
            for x in 28..36 {
                data[y * 64 + x] = 16;
            }
        }
        assert_eq!(centre_luma(PixelLayout::Nv12, 64, 64, &Plane { data: &data, stride: 64 }), 16.0);
    }

    #[test]
    fn a_flip_is_timed_to_the_first_frame_that_shows_it() {
        let shared = Shared::default();
        let t0 = Instant::now();
        *shared.pending.lock() = Some(Flip { at: t0, white: true });
        // Still black, then a white frame from before the flip: neither counts.
        shared.saw(false, t0 + Duration::from_millis(5));
        assert!(shared.samples.lock().is_empty());
        *shared.pending.lock() = Some(Flip { at: t0 + Duration::from_millis(10), white: true });
        shared.saw(true, t0 + Duration::from_millis(8));
        assert!(shared.samples.lock().is_empty());
        shared.saw(true, t0 + Duration::from_millis(50));
        shared.saw(true, t0 + Duration::from_millis(60));
        let samples = shared.samples.lock().clone();
        assert_eq!(samples.len(), 1);
        assert!((samples[0] - 40.0).abs() < 0.001);
    }

    #[test]
    fn summary_picks_the_ranked_samples() {
        let samples: Vec<f64> = (1..=100).rev().map(f64::from).collect();
        assert_eq!(summarise(&samples), Some(Summary { min: 1.0, median: 50.0, p95: 95.0, max: 100.0 }));
        assert_eq!(summarise(&[]), None);
    }
}
