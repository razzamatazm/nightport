//! The window: stage, dock, settings, and the session logic that keeps the
//! capture and audio engines matched to what the user asked for.

use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{vec2, Align2, Color32, CornerRadius, FontId, Key, Rect, RichText, Sense, Stroke, Vec2};
use egui_phosphor::regular as icon;
use parking_lot::Mutex;

use crate::audio::{self, AudioDevice, AudioDevices, Monitor};
use crate::capture::{self, Capture, CaptureState, ColorMatrix, Permission, StartRequest, VideoDevice};
use crate::inset::InsetSpec;
use crate::record::{self, Recorder};
use crate::settings::{self, Aspect, InsetShape, LevelsMode, Settings};
use crate::video::{self, Effect, Gpu, Inset, Levels, Look, Source};

mod settings_panel;
mod test_hook;

const BG: Color32 = Color32::from_rgb(0x0a, 0x0a, 0x0a);
const PANEL: Color32 = Color32::from_rgb(0x11, 0x11, 0x14);
const PANEL_2: Color32 = Color32::from_rgb(0x1a, 0x1a, 0x20);
const FG: Color32 = Color32::from_rgb(0xf5, 0xf5, 0xf5);
const MUTED: Color32 = Color32::from_rgb(0x8c, 0x8c, 0x8f);
const BORDER: Color32 = Color32::from_rgb(0x26, 0x26, 0x2b);
const CORAL: Color32 = Color32::from_rgb(0xf8, 0x64, 0x61);
const TEAL: Color32 = Color32::from_rgb(0x27, 0xd4, 0xb3);

const CAPTURE_CARD_HINTS: [&str; 9] =
    ["shadowcast", "genki", "elgato", "avermedia", "cam link", "capture", "hdmi", "mirabox", "razer ripsaw"];
const VIRTUAL_HINTS: [&str; 8] = ["camo", "virtual", "obs", "snap camera", "ndi", "manycam", "xsplit", "desk view"];

/// How far the inset can zoom into the camera's picture.
const MAX_INSET_ZOOM: f32 = 6.0;

fn is_capture_card(name: &str) -> bool {
    let n = name.to_lowercase();
    CAPTURE_CARD_HINTS.iter().any(|h| n.contains(h))
}

fn is_virtual(name: &str) -> bool {
    let n = name.to_lowercase();
    VIRTUAL_HINTS.iter().any(|h| n.contains(h))
}

/// Levels to decode a frame with. Frames straight off the wire carry colour
/// tags and are read as delivered. Untagged frames came through the system
/// JPEG decoder, and a capture card's JPEG holds limited-range video, so
/// those need the second expansion.
pub fn levels_for(info: &capture::FrameInfo, mode: LevelsMode) -> Levels {
    if info.full_range {
        return Levels::Full;
    }
    if info.normalized {
        return Levels::Limited;
    }
    match mode {
        LevelsMode::Standard => Levels::Limited,
        LevelsMode::Expanded => Levels::LimitedTwice,
        LevelsMode::Auto if info.decoded => Levels::LimitedTwice,
        LevelsMode::Auto => Levels::Limited,
    }
}

fn short_res(w: u32, h: u32) -> String {
    match (w, h) {
        (3840, 2160) => "4K".into(),
        (2560, 1440) => "1440p".into(),
        (1920, 1080) => "1080p".into(),
        (1280, 720) => "720p".into(),
        _ => format!("{w}×{h}"),
    }
}

fn fps_label(fps: f64) -> String {
    if (fps - fps.round()).abs() < 0.01 {
        format!("{}", fps.round() as u32)
    } else {
        format!("{fps:.2}")
    }
}

#[derive(Clone, Default, PartialEq)]
struct Devices {
    video: Vec<VideoDevice>,
    audio: AudioDevices,
}

/// What the running monitor was opened with. A change in any part restarts
/// it.
#[derive(PartialEq)]
struct MonitorKey {
    input: String,
    /// The user's output, while it is connected.
    chosen_output: Option<String>,
    /// The system's default output when the monitor plays through that, so
    /// the monitor moves with it. `None` while a chosen output is in use:
    /// the default changing is then no reason to interrupt the sound.
    default_output: Option<String>,
}

enum Event {
    Saved(PathBuf),
    Failed(String),
    PermissionChanged,
}

struct Toast {
    text: String,
    path: Option<PathBuf>,
    error: bool,
    at: Instant,
}

pub struct App {
    gpu: Arc<Gpu>,
    settings: Settings,
    saved: Settings,
    saved_at: Instant,

    shared_devices: Arc<Mutex<Devices>>,
    devices: Devices,

    main: Capture,
    main_src: Source,
    main_active: Option<StartRequest>,
    pip: Capture,
    pip_src: Source,
    pip_active: Option<StartRequest>,
    want_running: bool,

    audio_shared: Arc<audio::Shared>,
    monitor: Option<Monitor>,
    monitor_key: Option<MonitorKey>,
    /// Held while live video is on screen, so the display stays on.
    awake: Option<crate::power::Awake>,
    /// Shape the picture had when the current recording began.
    rec_aspect: Option<f32>,
    monitor_error: Option<String>,
    level: f32,

    recorder: Arc<Recorder>,
    /// The microphone, open only while a recording wants it.
    mic: Option<audio::Mic>,
    mic_gain: Arc<std::sync::atomic::AtomicU32>,
    events_tx: Sender<Event>,
    events_rx: Receiver<Event>,
    toast: Option<Toast>,

    settings_open: bool,
    fullscreen: bool,
    last_activity: Instant,
    render_delay_ms: f32,
    upload_ms: f32,
    frame_info: Option<(ColorMatrix, Levels, bool)>,
    /// Where the picture landed last frame, for placing the inset.
    video_rect: Rect,
    /// Camera access, cached: asking the system costs milliseconds.
    permission: std::cell::Cell<(Permission, Instant)>,
    /// Test hook (`--ui-shot PATH`): save the window contents and quit.
    ui_shot: Option<(PathBuf, Instant, bool)>,
    /// Set for test runs: settings are not written back.
    ephemeral: bool,
    test_step: u8,
    test_extra: Duration,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let ctx = cc.egui_ctx.clone();
        install_theme(&ctx);
        let state = cc.wgpu_render_state.as_ref().expect("wgpu renderer");
        let gpu = Gpu::new(state.device.clone(), state.queue.clone(), state.target_format);
        let settings = Settings::load();

        let wake = {
            let ctx = ctx.clone();
            move || ctx.request_repaint()
        };
        let recorder = Recorder::new();
        let main = Capture::new(Some(recorder.clone()), wake.clone());
        let pip = Capture::new(Some(recorder.inset_feed()), wake.clone());

        let shared_devices = Arc::new(Mutex::new(Devices::default()));
        {
            let shared = shared_devices.clone();
            let wake = wake.clone();
            std::thread::Builder::new()
                .name("devices".into())
                .spawn(move || loop {
                    let now = Devices { video: capture::video_devices(), audio: audio::devices() };
                    let changed = {
                        let mut cur = shared.lock();
                        let changed = *cur != now;
                        if changed {
                            *cur = now;
                        }
                        changed
                    };
                    if changed {
                        wake();
                    }
                    std::thread::sleep(Duration::from_millis(1000));
                })
                .expect("spawn device watcher");
        }
        // Have the list ready for the first frame.
        let devices = Devices { video: capture::video_devices(), audio: audio::devices() };

        let (events_tx, events_rx) = channel();
        let mut app = Self {
            main_src: Source::new(gpu.clone()),
            pip_src: Source::new(gpu.clone()),
            gpu,
            saved: settings.clone(),
            saved_at: Instant::now(),
            audio_shared: audio::Shared::new(settings.volume),
            settings,
            shared_devices,
            devices,
            main,
            main_active: None,
            pip,
            pip_active: None,
            want_running: false,
            monitor: None,
            monitor_key: None,
            awake: None,
            rec_aspect: None,
            monitor_error: None,
            level: 0.0,
            recorder,
            mic: None,
            mic_gain: Arc::new(std::sync::atomic::AtomicU32::new(1.0f32.to_bits())),
            events_tx,
            events_rx,
            toast: None,
            settings_open: false,
            fullscreen: false,
            last_activity: Instant::now(),
            render_delay_ms: 0.0,
            upload_ms: 0.0,
            frame_info: None,
            video_rect: Rect::NOTHING,
            permission: std::cell::Cell::new((capture::camera_permission(), Instant::now())),
            ui_shot: None,
            ephemeral: false,
            test_step: 0,
            test_extra: Duration::ZERO,
        };
        if app.apply_test_args() {
            return app;
        }
        // Start straight away when a capture card is waiting and access was
        // granted before. A webcam is never opened without a click.
        if app.settings.auto_start && app.camera_permission() == Permission::Granted {
            let explicit = app.settings.video_device.is_some();
            if let Some(dev) = app.main_device() {
                if explicit || is_capture_card(&dev.name) {
                    app.want_running = true;
                    app.ask_for_audio();
                }
            }
        }
        app
    }

    fn camera_permission(&self) -> Permission {
        let (cached, at) = self.permission.get();
        // A grant never reverts while the app runs. Anything else is
        // rechecked now and then, in case it changed in System Settings.
        if cached == Permission::Granted || at.elapsed() < Duration::from_millis(500) {
            return cached;
        }
        let now = capture::camera_permission();
        self.permission.set((now, Instant::now()));
        now
    }

    // -- device resolution ---------------------------------------------------

    /// The capture device in use. A device the user chose is waited for when
    /// unplugged; with no choice, a capture card is preferred.
    fn main_device(&self) -> Option<&VideoDevice> {
        let list = &self.devices.video;
        if let Some(id) = &self.settings.video_device {
            return list.iter().find(|d| &d.id == id);
        }
        list.iter()
            .find(|d| {
                let n = d.name.to_lowercase();
                n.contains("shadowcast") || n.contains("genki")
            })
            .or_else(|| list.iter().find(|d| is_capture_card(&d.name)))
            .or_else(|| list.iter().find(|d| !is_virtual(&d.name)))
            .or_else(|| list.first())
    }

    /// Resolution and rate to ask this device for.
    fn resolved_mode(&self, dev: &VideoDevice) -> (u32, u32, f64) {
        let s = &self.settings;
        let resolutions = dev.resolutions();
        let (w, h) = if resolutions.contains(&(s.width, s.height)) {
            (s.width, s.height)
        } else if resolutions.contains(&(1920, 1080)) {
            (1920, 1080)
        } else {
            resolutions.first().copied().unwrap_or((1920, 1080))
        };
        let rates = dev.frame_rates(w, h);
        let fps =
            if rates.iter().any(|r| (r - s.fps).abs() < 0.01) { s.fps } else { rates.first().copied().unwrap_or(60.0) };
        (w, h, fps)
    }

    /// Audio input to monitor. Follows the capture device by name unless the
    /// user chose one. Never falls back to a microphone: that would feed the
    /// room back through the speakers.
    fn audio_input(&self) -> Option<&AudioDevice> {
        let inputs = &self.devices.audio.inputs;
        if let Some(id) = &self.settings.audio_input {
            return inputs.iter().find(|d| &d.id == id);
        }
        // Only a capture card's own sound is followed. A webcam picked as
        // the picture would otherwise bring its microphone with it.
        let name = &self.main_device().filter(|d| is_capture_card(&d.name))?.name;
        inputs.iter().find(|d| &d.name == name).or_else(|| {
            let lower = name.to_lowercase();
            inputs.iter().find(|d| {
                let n = d.name.to_lowercase();
                n.contains(&lower) || lower.contains(&n)
            })
        })
    }

    fn desired_main(&self) -> Option<StartRequest> {
        if !self.want_running || self.camera_permission() != Permission::Granted {
            return None;
        }
        let dev = self.main_device()?;
        let (w, h, fps) = self.resolved_mode(dev);
        let mode = dev.pick_mode(w, h, fps, self.settings.format.as_deref())?;
        Some(StartRequest {
            device_id: dev.id.clone(),
            fps: fps.min(mode.max_fps),
            mode: mode.clone(),
            audio_device_id: self.audio_input().map(|a| a.id.clone()),
        })
    }

    fn pip_device(&self) -> Option<&VideoDevice> {
        let main_id = self.main_device().map(|d| d.id.as_str());
        let others = || self.devices.video.iter().filter(move |d| Some(d.id.as_str()) != main_id);
        if let Some(id) = &self.settings.pip_device {
            if let Some(d) = others().find(|d| &d.id == id) {
                return Some(d);
            }
        }
        others().find(|d| !is_virtual(&d.name) && !is_capture_card(&d.name)).or_else(|| others().next())
    }

    fn desired_pip(&self) -> Option<StartRequest> {
        if !self.settings.pip_on || self.main_active.is_none() {
            return None;
        }
        let dev = self.pip_device()?;
        let mode = dev.pick_mode(1280, 720, 30.0, None)?;
        Some(StartRequest {
            device_id: dev.id.clone(),
            fps: mode.max_fps.min(30.0),
            mode: mode.clone(),
            audio_device_id: None,
        })
    }

    // -- engines -------------------------------------------------------------

    fn sync_engines(&mut self) {
        let desired = self.desired_main();
        if desired != self.main_active {
            match &desired {
                Some(req) => self.main.start(req.clone()),
                None => {
                    self.main.stop();
                    self.main_src.clear();
                    self.frame_info = None;
                }
            }
            self.main_active = desired;
        }

        let desired = self.desired_pip();
        if desired != self.pip_active {
            match &desired {
                Some(req) => self.pip.start(req.clone()),
                None => self.pip.stop(),
            }
            self.pip_src.clear();
            self.pip_active = desired;
        }

        // Audio follows the picture: on once frames are flowing.
        let running = matches!(self.main.state(), CaptureState::Running(_));
        if running != self.awake.is_some() {
            self.awake = running.then(crate::power::Awake::hold);
        }
        let key = if running {
            self.audio_input().map(|input| {
                // A chosen output that is unplugged drops out of the list,
                // which falls back to the default; it is taken up again
                // when the list shows it once more.
                let audio = &self.devices.audio;
                let chosen_output =
                    self.settings.audio_output.clone().filter(|id| audio.outputs.iter().any(|d| &d.id == id));
                // The default's id comes from the device watcher's list.
                // Asking the system here would cost a call every frame.
                let default_output = if chosen_output.is_none() { audio.default_output.clone() } else { None };
                MonitorKey { input: input.id.clone(), chosen_output, default_output }
            })
        } else {
            None
        };
        // A stream that lost its device stays silent until it is reopened.
        if self.monitor.as_ref().is_some_and(Monitor::needs_restart) {
            self.monitor_key = None;
        }
        if key != self.monitor_key {
            self.monitor = None;
            self.monitor_error = None;
            if let Some(key) = &key {
                // The default is opened as the default, not by its id, so
                // the system carries the sound across a change by itself
                // until the watcher notices and the monitor is reopened.
                match Monitor::start(Some(&key.input), key.chosen_output.as_deref(), self.audio_shared.clone()) {
                    Ok(m) => self.monitor = Some(m),
                    Err(e) => self.monitor_error = Some(e),
                }
            }
            self.monitor_key = key;
        }
        // The microphone stays open until the file has its last sound.
        if self.mic.is_some() && self.recorder.elapsed().is_none() && !self.recorder.busy() {
            self.mic = None;
        }
        self.recorder.set_levels(self.settings.levels);
        self.recorder.set_inset(self.inset_spec());
        self.mic_gain.store(self.settings.mic_gain.to_bits(), std::sync::atomic::Ordering::Relaxed);
        if let Some(reason) = self.recorder.take_failure() {
            self.mic = None;
            self.notify(format!("Recording stopped: {reason}"), None, true);
        }
        self.audio_shared.set_volume(self.settings.volume);
        self.audio_shared.set_muted(!self.settings.audio_on);
    }

    fn start_session(&mut self) {
        self.want_running = true;
        match self.camera_permission() {
            Permission::NotDetermined => {
                let tx = self.events_tx.clone();
                capture::request_camera(move |_| {
                    let _ = tx.send(Event::PermissionChanged);
                });
            }
            Permission::Granted => self.ask_for_audio(),
            Permission::Denied => {}
        }
    }

    fn ask_for_audio(&self) {
        if capture::microphone_permission() == Permission::NotDetermined {
            let tx = self.events_tx.clone();
            capture::request_microphone(move |_| {
                let _ = tx.send(Event::PermissionChanged);
            });
        }
    }

    fn end_session(&mut self) {
        self.stop_recording();
        self.want_running = false;
    }

    fn look(&self) -> Look {
        let s = &self.settings;
        Look {
            effect: s.effect,
            scaling: s.scaling,
            brightness: s.brightness,
            contrast: s.contrast,
            saturation: s.saturation,
            mirror: s.mirror,
            ..Look::default()
        }
    }

    fn pip_look(&self, aspect: f32) -> Look {
        let s = &self.settings;
        Look {
            mirror: s.pip_mirror,
            cover: Some(aspect),
            zoom: s.pip_zoom.clamp(1.0, MAX_INSET_ZOOM),
            pan: [s.pip_pan_x, s.pip_pan_y],
            round: s.pip_shape == InsetShape::Circle,
            ..Look::default()
        }
    }

    /// Inset rectangle as fractions of the picture: x, y, w, h.
    fn pip_fractions(&self) -> [f32; 4] {
        let s = &self.settings;
        let picture = self.video_rect;
        let aspect = if picture.height() > 0.0 { picture.width() / picture.height() } else { 16.0 / 9.0 };
        // The box keeps its own shape on screen whatever the picture's. A box
        // too tall for the picture shrinks as a whole, so a circle stays one.
        let per_width = aspect / s.pip_shape.aspect();
        let w = s.pip_w.clamp(0.08, 0.6).min(0.9 / per_width);
        let h = w * per_width;
        let (x, y) = if s.pip_x < 0.0 { (1.0 - w - 0.02, 1.0 - h - 0.02 * aspect) } else { (s.pip_x, s.pip_y) };
        [x.clamp(0.0, 1.0 - w), y.clamp(0.0, 1.0 - h), w, h]
    }

    /// The inset as recordings should carry it: same place, same shape as
    /// on screen.
    fn inset_spec(&self) -> Option<InsetSpec> {
        let picture = self.video_rect;
        if !self.settings.pip_on || self.pip_active.is_none() || !picture.is_positive() {
            return None;
        }
        let rect = self.pip_fractions();
        Some(InsetSpec {
            rect,
            aspect: (rect[2] * picture.width()) / (rect[3] * picture.height()),
            mirror: self.settings.pip_mirror,
            zoom: self.settings.pip_zoom.clamp(1.0, MAX_INSET_ZOOM),
            pan: [self.settings.pip_pan_x, self.settings.pip_pan_y],
            round: self.settings.pip_shape == InsetShape::Circle,
        })
    }

    /// Shape the picture is being shown at, when that is not the shape of
    /// its pixels.
    fn shown_aspect(&self) -> Option<f32> {
        let picture = self.video_rect;
        if self.settings.aspect == Aspect::Source || !picture.is_positive() {
            return None;
        }
        // The named shapes are exact; the on-screen box is rounded to pixels.
        Some(self.settings.aspect.ratio().unwrap_or(picture.width() / picture.height()))
    }

    fn take_screenshot(&mut self, ctx: &egui::Context) {
        let dir = settings::pictures_dir();
        let path = dir.join(format!("Genki Arcade {}.png", settings::stamp()));
        let tx = self.events_tx.clone();
        let ctx = ctx.clone();
        let inset = (self.settings.pip_on && self.pip_src.size().is_some()).then(|| Inset {
            source: &self.pip_src,
            rect: self.pip_fractions(),
            look: self.pip_look(self.inset_spec().map_or(self.settings.pip_shape.aspect(), |s| s.aspect)),
        });
        let aspect = self.shown_aspect();
        let ok = video::capture_still(&self.gpu, &self.main_src, &self.look(), inset, aspect, move |w, h, pixels| {
            let result = std::fs::create_dir_all(&dir)
                .map_err(|e| e.to_string())
                .and_then(|_| crate::selftest::write_png(&path.to_string_lossy(), w, h, &pixels));
            let _ = tx.send(match result {
                Ok(()) => Event::Saved(path),
                Err(e) => Event::Failed(format!("Screenshot failed: {e}")),
            });
            ctx.request_repaint();
        });
        if !ok {
            self.notify("No picture to capture yet", None, true);
        }
    }

    fn toggle_recording(&mut self, ctx: &egui::Context) {
        if self.recorder.elapsed().is_some() {
            self.stop_recording_with(Some(ctx.clone()));
        } else if self.recorder.busy() {
            self.notify("Still saving the last recording", None, false);
        } else if self.main_src.size().is_some() {
            let dir = settings::movies_dir();
            let _ = std::fs::create_dir_all(&dir);
            let req = self.main_active.as_ref();
            let with_audio = req.is_some_and(|r| r.audio_device_id.is_some())
                && capture::microphone_permission() == Permission::Granted;
            let fps = req.map(|r| r.fps).unwrap_or(60.0);
            let mut source = None;
            let mut problem = None;
            if let Some(id) = self.settings.mic_device.clone() {
                if !with_audio {
                    problem = Some("the capture device has no sound to mix it into".to_string());
                } else {
                    match audio::open_mic(&id, self.mic_gain.clone()) {
                        Ok((mic, s)) => {
                            self.mic = Some(mic);
                            source = Some(s);
                        }
                        Err(e) => problem = Some(e),
                    }
                }
            }
            if let Some(e) = problem {
                self.notify(format!("Recording without the microphone: {e}"), None, true);
            }
            let shown = self.shown_aspect();
            self.rec_aspect = shown.or_else(|| self.main_src.size().map(|(w, h)| w as f32 / h as f32));
            let options = record::Options { with_audio, fps, mic: source, display_aspect: shown.map(f64::from) };
            self.recorder.start(dir.join(format!("Genki Arcade {}.mp4", settings::stamp())), options);
        }
    }

    fn stop_recording(&mut self) {
        self.stop_recording_with(None);
    }

    fn stop_recording_with(&mut self, ctx: Option<egui::Context>) {
        if self.recorder.elapsed().is_none() {
            return;
        }
        let tx = self.events_tx.clone();
        self.recorder.stop(move |result| {
            let _ = tx.send(match result {
                Ok(path) => Event::Saved(path),
                Err(e) => Event::Failed(format!("Recording failed: {e}")),
            });
            if let Some(ctx) = ctx {
                ctx.request_repaint();
            }
        });
    }

    fn notify(&mut self, text: impl Into<String>, path: Option<PathBuf>, error: bool) {
        self.toast = Some(Toast { text: text.into(), path, error, at: Instant::now() });
    }

    fn set_effect(&mut self, effect: Effect) {
        self.settings.effect = if self.settings.effect == effect { Effect::None } else { effect };
    }

    fn toggle_fullscreen(&mut self, ctx: &egui::Context) {
        self.fullscreen = !self.fullscreen;
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen));
    }

    // -- per-frame -----------------------------------------------------------

    fn pump(&mut self, ctx: &egui::Context) {
        {
            let shared = self.shared_devices.lock();
            if *shared != self.devices && !(shared.video.is_empty() && shared.audio.inputs.is_empty()) {
                self.devices = shared.clone();
            }
        }
        while let Ok(event) = self.events_rx.try_recv() {
            match event {
                Event::Saved(path) => {
                    if self.ephemeral {
                        // Test runs report where their output went.
                        println!("saved {}", path.display());
                    }
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    self.notify(format!("Saved {name}"), Some(path), false);
                }
                Event::Failed(e) => self.notify(e, None, true),
                Event::PermissionChanged => {
                    self.permission.set((capture::camera_permission(), Instant::now()));
                    if self.camera_permission() == Permission::Granted {
                        self.ask_for_audio();
                    }
                    // Anything opened before the answer came in has no
                    // sound. Reopen it now that access is settled.
                    if self.main_active.is_some() && capture::microphone_permission() == Permission::Granted {
                        self.main.stop();
                        self.main_active = None;
                        self.monitor = None;
                        self.monitor_key = None;
                    }
                }
            }
        }

        self.sync_engines();

        if let Some(frame) = self.main.slot.take() {
            if self.main_active.is_some() {
                let waited = frame.info.arrived.elapsed().as_secs_f32() * 1000.0;
                self.render_delay_ms += (waited - self.render_delay_ms) * 0.1;
                let levels = levels_for(&frame.info, self.settings.levels);
                self.frame_info = Some((frame.info.matrix, levels, frame.info.decoded));
                let t = Instant::now();
                self.main_src.upload(&frame, frame.info.matrix, levels);
                self.upload_ms += (t.elapsed().as_secs_f32() * 1000.0 - self.upload_ms) * 0.1;
            }
        }
        if let Some(frame) = self.pip.slot.take() {
            if self.pip_active.is_some() {
                // A webcam's JPEG is ordinary full-range JPEG, so its decoded
                // frames are read as delivered.
                let levels = if frame.info.full_range { Levels::Full } else { Levels::Limited };
                self.pip_src.upload(&frame, frame.info.matrix, levels);
            }
        }

        let peak = self.audio_shared.take_peak();
        self.level = peak.max(self.level * 0.85);

        if !self.ephemeral && self.settings != self.saved && self.saved_at.elapsed() > Duration::from_secs(1) {
            self.settings.save();
            self.saved = self.settings.clone();
            self.saved_at = Instant::now();
        }
        if self.recorder.elapsed().is_some() || self.toast.is_some() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    fn hotkeys(&mut self, ctx: &egui::Context) {
        if ctx.egui_wants_keyboard_input() {
            return;
        }
        let pressed =
            |k: Key| ctx.input(|i| i.key_pressed(k) && !i.modifiers.command && !i.modifiers.ctrl && !i.modifiers.alt);
        if pressed(Key::Comma) {
            self.settings_open = !self.settings_open;
        }
        if pressed(Key::Escape) {
            if self.settings_open {
                self.settings_open = false;
            } else if self.fullscreen {
                self.toggle_fullscreen(ctx);
            }
        }
        if pressed(Key::F) {
            self.toggle_fullscreen(ctx);
        }
        if pressed(Key::I) {
            self.settings.show_stats = !self.settings.show_stats;
        }
        if pressed(Key::Enter) {
            if self.want_running {
                self.end_session();
            } else {
                self.start_session();
            }
        }
        if self.main_active.is_none() {
            return;
        }
        if pressed(Key::S) {
            self.take_screenshot(ctx);
        }
        if pressed(Key::R) || pressed(Key::Space) {
            self.toggle_recording(ctx);
        }
        if pressed(Key::M) {
            self.settings.mirror = !self.settings.mirror;
        }
        if pressed(Key::A) {
            self.settings.audio_on = !self.settings.audio_on;
        }
        if pressed(Key::U) {
            self.set_effect(Effect::Sharpen);
        }
        if pressed(Key::C) {
            self.set_effect(Effect::Crt);
        }
        if pressed(Key::P) {
            self.settings.pip_on = !self.settings.pip_on;
        }
        if pressed(Key::ArrowUp) {
            self.settings.volume = (self.settings.volume + 0.05).min(1.0);
        }
        if pressed(Key::ArrowDown) {
            self.settings.volume = (self.settings.volume - 0.05).max(0.0);
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.pump(&ctx);
        self.hotkeys(&ctx);

        let full = ui.max_rect();
        let ppp = ctx.pixels_per_point();
        ui.painter().rect_filled(full, 0.0, Color32::BLACK);

        // Double-click the stage for fullscreen. Declared first so every
        // control drawn later sits above it.
        let stage = ui.interact(full, ui.scope_id().with("stage"), Sense::click());
        if stage.double_clicked() && self.main_active.is_some() {
            self.toggle_fullscreen(&ctx);
        }

        let state = self.main.state();
        let live = self.main_src.size().is_some() && self.main_active.is_some();

        if live {
            let (w, h) = self.main_src.size().unwrap();
            // A recording carries one shape from start to finish, so the
            // picture holds that shape until it stops.
            let held = self.rec_aspect.filter(|_| self.recorder.elapsed().is_some());
            let aspect = held.unwrap_or_else(|| match self.settings.aspect {
                Aspect::Source => w as f32 / h as f32,
                Aspect::Window => full.width() / full.height().max(1.0),
                other => other.ratio().unwrap_or(w as f32 / h as f32),
            });
            let rect = snap(fit(full, aspect), ppp);
            self.video_rect = rect;
            if let Some(cb) = self.main_src.paint(rect, ppp, &self.look()) {
                ui.painter().add(cb);
            }
            if self.settings.pip_on && self.pip_active.is_some() {
                self.draw_pip(ui, rect, ppp);
            }
        } else {
            self.video_rect = Rect::NOTHING;
            self.idle_screen(ui, full, &state);
        }

        // Chrome hides itself while the picture is live and the pointer rests.
        let moved = ctx.input(|i| i.pointer.is_moving() || i.pointer.any_down() || !i.events.is_empty());
        if moved {
            self.last_activity = Instant::now();
        }
        let idle_for = self.last_activity.elapsed();
        let show = !live || self.settings_open || idle_for < Duration::from_millis(2500);
        let alpha = ctx.animate_bool_with_time(egui::Id::unique("chrome"), show, 0.18);
        if live && show {
            ctx.request_repaint_after(Duration::from_millis(2600).saturating_sub(idle_for));
        }
        if alpha > 0.01 {
            ui.set_opacity(alpha);
            self.top_bar(&ctx, &state, alpha);
            self.dock(&ctx, live, alpha);
        } else if live {
            ctx.set_cursor_icon(egui::CursorIcon::None);
        }
        if self.settings.show_stats && live {
            self.stats(&ctx, &state);
        }
        if self.settings_open {
            self.settings_window(&ctx);
        }
        self.toast_ui(&ctx);
        self.ui_shot_hook(&ctx);
    }

    fn on_exit(&mut self) {
        // Wait for the file to finish writing: quitting mid-finish leaves
        // one that will not play.
        self.stop_recording();
        self.recorder.wait_until_finished(Duration::from_secs(10));
        if !self.ephemeral {
            self.settings.save();
        }
    }
}

fn fit(area: Rect, aspect: f32) -> Rect {
    let size = if area.width() / area.height() > aspect {
        vec2(area.height() * aspect, area.height())
    } else {
        vec2(area.width(), area.width() / aspect)
    };
    Rect::from_center_size(area.center(), size)
}

/// Align a rectangle to physical pixels so the picture is not resampled by
/// a fractional offset.
fn snap(rect: Rect, ppp: f32) -> Rect {
    let r = |v: f32| (v * ppp).round() / ppp;
    Rect::from_min_max(egui::pos2(r(rect.min.x), r(rect.min.y)), egui::pos2(r(rect.max.x), r(rect.max.y)))
}

fn panel_frame(alpha: f32) -> egui::Frame {
    egui::Frame::new()
        .fill(PANEL.gamma_multiply(0.94 * alpha))
        .stroke(Stroke::new(1.0, BORDER.gamma_multiply(alpha)))
        .corner_radius(CornerRadius::same(14))
        .inner_margin(egui::Margin::symmetric(10, 8))
}

fn tool(ui: &mut egui::Ui, glyph: &str, tip: &str, active: bool, tint: Color32) -> egui::Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(38.0), Sense::click());
    let bg = if active {
        tint.gamma_multiply(0.18)
    } else if resp.hovered() {
        PANEL_2
    } else {
        Color32::TRANSPARENT
    };
    ui.painter().rect_filled(rect, 10.0, bg);
    let color = if active {
        tint
    } else if resp.hovered() {
        FG
    } else {
        MUTED
    };
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, glyph, FontId::proportional(20.0), color);
    resp.on_hover_text(tip)
}

impl App {
    fn idle_screen(&mut self, ui: &mut egui::Ui, full: Rect, state: &CaptureState) {
        ui.painter().rect_filled(full, 0.0, BG);
        let device = self.main_device().cloned();
        let permission = self.camera_permission();
        let mut start = false;
        let mut area =
            ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_center_size(full.center(), vec2(520.0, 300.0))));
        area.vertical_centered(|ui| {
            ui.label(RichText::new("GENKI ARCADE").size(13.0).color(MUTED).extra_letter_spacing(3.0));
            ui.add_space(10.0);
            let (headline, detail) = match (&device, state, permission) {
                (_, _, Permission::Denied) => (
                    "Camera access is off".to_string(),
                    "Allow Genki Arcade under System Settings › Privacy & Security › Camera, then relaunch."
                        .to_string(),
                ),
                (_, CaptureState::Failed(e), _) => ("Could not start capture".to_string(), e.clone()),
                (Some(_), CaptureState::Starting, _) => ("Starting…".to_string(), String::new()),
                (None, _, _) if self.settings.video_device.is_some() => (
                    "Waiting for your capture card".to_string(),
                    "Plug it back in, or pick another device in Settings.".to_string(),
                ),
                (None, _, _) => ("No capture device found".to_string(), "Plug in a capture card to begin.".to_string()),
                (Some(d), _, _) if self.want_running => (format!("Connecting to {}…", d.name), String::new()),
                (Some(d), _, _) => {
                    let (w, h, fps) = self.resolved_mode(d);
                    (d.name.clone(), format!("Ready at {} · {} fps", short_res(w, h), fps_label(fps)))
                }
            };
            ui.label(RichText::new(headline).size(30.0).strong().color(FG));
            if !detail.is_empty() {
                ui.add_space(6.0);
                ui.label(RichText::new(detail).size(14.0).color(MUTED));
            }
            ui.add_space(22.0);
            if device.is_some() && !self.want_running && permission != Permission::Denied {
                let button = egui::Button::new(
                    RichText::new(format!("{}  Start", icon::PLAY)).size(16.0).color(Color32::BLACK).strong(),
                )
                .fill(TEAL)
                .corner_radius(CornerRadius::same(12))
                .min_size(vec2(150.0, 44.0));
                start = ui.add(button).clicked();
                ui.add_space(14.0);
                ui.label(RichText::new("Return to start · , for settings · F for fullscreen").size(12.0).color(MUTED));
            }
        });
        if start {
            self.start_session();
        }
    }

    fn draw_pip(&mut self, ui: &mut egui::Ui, picture: Rect, ppp: f32) {
        let [fx, fy, fw, fh] = self.pip_fractions();
        let rect = snap(
            Rect::from_min_size(
                picture.min + vec2(fx * picture.width(), fy * picture.height()),
                vec2(fw * picture.width(), fh * picture.height()),
            ),
            ppp,
        );
        let look = self.pip_look(rect.width() / rect.height());
        let outline = Stroke::new(1.0, Color32::from_white_alpha(60));
        let painted = self.pip_src.paint(rect, ppp, &look);
        if look.round {
            let radius = rect.width().min(rect.height()) * 0.5;
            match painted {
                Some(cb) => drop(ui.painter().add(cb)),
                None => drop(ui.painter().circle_filled(rect.center(), radius, PANEL)),
            }
            ui.painter().circle_stroke(rect.center(), radius + 0.5, outline);
        } else {
            match painted {
                Some(cb) => drop(ui.painter().add(cb)),
                None => drop(ui.painter().rect_filled(rect, 0.0, PANEL)),
            }
            ui.painter().rect_stroke(rect, 0.0, outline, egui::StrokeKind::Outside);
        }

        let body = ui.interact(rect, ui.scope_id().with("pip"), Sense::click_and_drag());
        // Scroll or pinch over the inset to zoom into the camera's picture.
        if body.hovered() {
            let (scroll, pinch) = ui.input(|i| (i.smooth_scroll_delta.y, i.zoom_delta()));
            if scroll != 0.0 || pinch != 1.0 {
                let zoom = self.settings.pip_zoom * (scroll * 0.004).exp() * pinch;
                self.settings.pip_zoom = zoom.clamp(1.0, MAX_INSET_ZOOM);
            }
        }
        if body.double_clicked() {
            (self.settings.pip_zoom, self.settings.pip_pan_x, self.settings.pip_pan_y) = (1.0, 0.0, 0.0);
        }
        let reframing = ui.input(|i| i.modifiers.shift);
        if body.dragged() && reframing {
            // Shift-drag slides the camera's picture under the frame.
            if let Some((sw, sh)) = self.pip_src.size() {
                let [sx, sy, _, _] = video::crop_window(sw as f32 / sh as f32, look.cover, look.zoom, look.pan);
                let d = body.drag_delta();
                let flip = if look.mirror { 1.0 } else { -1.0 };
                if 1.0 - sx > 1e-3 {
                    let step = flip * d.x / rect.width() * sx * 2.0 / (1.0 - sx);
                    self.settings.pip_pan_x = (self.settings.pip_pan_x + step).clamp(-1.0, 1.0);
                }
                if 1.0 - sy > 1e-3 {
                    let step = -d.y / rect.height() * sy * 2.0 / (1.0 - sy);
                    self.settings.pip_pan_y = (self.settings.pip_pan_y + step).clamp(-1.0, 1.0);
                }
            }
        } else if body.dragged() {
            let d = body.drag_delta();
            self.settings.pip_x = (fx + d.x / picture.width()).clamp(0.0, 1.0 - fw);
            self.settings.pip_y = (fy + d.y / picture.height()).clamp(0.0, 1.0 - fh);
        }
        let grip = Rect::from_min_max(rect.max - Vec2::splat(18.0), rect.max);
        let handle = ui.interact(grip, ui.scope_id().with("pip-size"), Sense::drag());
        if handle.dragged() {
            if self.settings.pip_x < 0.0 {
                self.settings.pip_x = fx;
                self.settings.pip_y = fy;
            }
            let w = fw + handle.drag_delta().x / picture.width();
            self.settings.pip_w = w.min((1.0 - fx).min(0.6)).max(0.08);
        }
        if body.hovered() || handle.hovered() || handle.dragged() {
            ui.painter().text(
                grip.center(),
                Align2::CENTER_CENTER,
                icon::ARROWS_OUT_SIMPLE,
                FontId::proportional(14.0),
                Color32::from_white_alpha(200),
            );
        }
        if handle.hovered() || handle.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeNwSe);
        } else if body.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
        }
    }

    fn top_bar(&mut self, ctx: &egui::Context, state: &CaptureState, alpha: f32) {
        egui::Area::new(egui::Id::unique("status"))
            .anchor(Align2::LEFT_TOP, vec2(14.0, 14.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                ui.set_opacity(alpha);
                panel_frame(alpha).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let recording = self.recorder.elapsed();
                        let (dot, label) = match (state, recording) {
                            (_, Some(t)) => (CORAL, format!("REC {:02}:{:02}", t.as_secs() / 60, t.as_secs() % 60)),
                            (CaptureState::Running(_), _) => (TEAL, "LIVE".into()),
                            (CaptureState::Starting, _) => (MUTED, "STARTING".into()),
                            _ => (MUTED, "IDLE".into()),
                        };
                        let (r, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                        ui.painter().circle_filled(r.center(), 4.0, dot);
                        ui.label(RichText::new(label).size(12.0).strong().color(FG));
                        if let CaptureState::Running(n) = state {
                            let name = self.main_device().map(|d| d.name.clone()).unwrap_or_default();
                            let measured = self.main.slot.measured_fps();
                            let fps = if measured > 1.0 { measured } else { n.fps };
                            ui.label(
                                RichText::new(format!("{name} · {} · {:.0} fps", short_res(n.width, n.height), fps))
                                    .size(12.0)
                                    .color(MUTED),
                            );
                        }
                    });
                });
            });

        egui::Area::new(egui::Id::unique("session"))
            .anchor(Align2::RIGHT_TOP, vec2(-14.0, 14.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                ui.set_opacity(alpha);
                if self.want_running {
                    let end = egui::Button::new(RichText::new(format!("{}  End", icon::X)).size(13.0).color(CORAL))
                        .fill(PANEL.gamma_multiply(0.94))
                        .stroke(Stroke::new(1.0, CORAL.gamma_multiply(0.6)))
                        .corner_radius(CornerRadius::same(12))
                        .min_size(vec2(74.0, 34.0));
                    if ui.add(end).clicked() {
                        self.end_session();
                    }
                }
            });
    }

    fn dock(&mut self, ctx: &egui::Context, live: bool, alpha: f32) {
        egui::Area::new(egui::Id::unique("dock"))
            .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -16.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                ui.set_opacity(alpha);
                panel_frame(alpha).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        if tool(ui, icon::GEAR_SIX, "Settings  ,", self.settings_open, TEAL).clicked() {
                            self.settings_open = !self.settings_open;
                        }
                        ui.add_enabled_ui(live, |ui| {
                            let on = self.settings.audio_on;
                            let glyph = if on { icon::SPEAKER_HIGH } else { icon::SPEAKER_SLASH };
                            let resp = tool(ui, glyph, "Audio  A   (↑ ↓ volume)", on, TEAL);
                            if on && live {
                                // Thin level meter under the icon: proof that sound is arriving.
                                let r = resp.rect;
                                let bar = Rect::from_min_size(
                                    egui::pos2(r.left() + 8.0, r.bottom() - 5.0),
                                    vec2((r.width() - 16.0) * self.level.clamp(0.0, 1.0), 2.0),
                                );
                                ui.painter().rect_filled(bar, 1.0, TEAL);
                            }
                            if resp.clicked() {
                                self.settings.audio_on = !on;
                            }
                            if tool(ui, icon::FLIP_HORIZONTAL, "Mirror  M", self.settings.mirror, TEAL).clicked() {
                                self.settings.mirror = !self.settings.mirror;
                            }
                            if tool(ui, icon::SPARKLE, "Sharpen  U", self.settings.effect == Effect::Sharpen, TEAL)
                                .clicked()
                            {
                                self.set_effect(Effect::Sharpen);
                            }
                            if tool(ui, icon::TELEVISION_SIMPLE, "CRT  C", self.settings.effect == Effect::Crt, TEAL)
                                .clicked()
                            {
                                self.set_effect(Effect::Crt);
                            }
                            ui.add_space(6.0);
                            if tool(ui, icon::CAMERA, "Screenshot  S", false, TEAL).clicked() {
                                self.take_screenshot(ctx);
                            }
                            let recording = self.recorder.elapsed().is_some();
                            let glyph = if recording { icon::STOP_CIRCLE } else { icon::RECORD };
                            if tool(ui, glyph, "Record  R / Space", recording, CORAL).clicked() {
                                self.toggle_recording(ctx);
                            }
                            ui.add_space(6.0);
                            if tool(ui, icon::PICTURE_IN_PICTURE, "Webcam inset  P", self.settings.pip_on, TEAL)
                                .clicked()
                            {
                                self.settings.pip_on = !self.settings.pip_on;
                            }
                            if tool(ui, icon::CHART_LINE, "Signal info  I", self.settings.show_stats, TEAL).clicked() {
                                self.settings.show_stats = !self.settings.show_stats;
                            }
                            let glyph = if self.fullscreen { icon::CORNERS_IN } else { icon::CORNERS_OUT };
                            if tool(ui, glyph, "Fullscreen  F", self.fullscreen, TEAL).clicked() {
                                self.toggle_fullscreen(ctx);
                            }
                        });
                    });
                });
            });
    }

    fn stats(&self, ctx: &egui::Context, state: &CaptureState) {
        let CaptureState::Running(n) = state else {
            return;
        };
        let slot = &self.main.slot;
        let mut lines =
            vec![format!("{}×{}  {:.2} fps  (asked {})", n.width, n.height, slot.measured_fps(), fps_label(n.fps))];
        if let Some(signal) = n.signal {
            lines.push(signal.label());
        }
        if let Some((matrix, levels, decoded)) = self.frame_info {
            let matrix = match matrix {
                ColorMatrix::Bt601 => "BT.601",
                ColorMatrix::Bt709 => "BT.709",
                ColorMatrix::Bt2020 => "BT.2020",
            };
            let levels = match levels {
                Levels::Full => "full range",
                Levels::Limited => "limited range",
                Levels::LimitedTwice => "limited range, decoder squeeze undone",
            };
            lines.push(format!("{matrix}  {levels}{}", if decoded { "  (system-decoded)" } else { "" }));
        }
        lines.push(format!(
            "frames {}  dropped {}  wait {:.1} ms  upload {:.1} ms",
            slot.stats.frames.load(std::sync::atomic::Ordering::Relaxed),
            slot.stats.dropped.load(std::sync::atomic::Ordering::Relaxed),
            self.render_delay_ms,
            self.upload_ms
        ));
        match (&self.monitor, &self.monitor_error) {
            (Some(m), _) => lines.push(format!(
                "audio buffer {:.1} ms  path ≈ {:.0} ms  underruns {}",
                self.audio_shared.buffered_ms(),
                m.nominal_latency_ms,
                self.audio_shared.underruns.load(std::sync::atomic::Ordering::Relaxed)
            )),
            (None, Some(e)) => lines.push(format!("audio: {e}")),
            (None, None) => lines.push("audio: no input for this device".into()),
        }
        egui::Area::new(egui::Id::unique("stats"))
            .anchor(Align2::LEFT_TOP, vec2(14.0, 62.0))
            .order(egui::Order::Foreground)
            .interactable(false)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(Color32::from_black_alpha(170))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(egui::Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                        for line in lines {
                            ui.label(RichText::new(line).font(FontId::monospace(11.5)).color(FG));
                        }
                    });
            });
    }

    fn toast_ui(&mut self, ctx: &egui::Context) {
        let Some(toast) = &self.toast else {
            return;
        };
        if toast.at.elapsed() > Duration::from_secs(5) {
            self.toast = None;
            return;
        }
        let mut reveal = None;
        egui::Area::new(egui::Id::unique("toast"))
            .anchor(Align2::RIGHT_TOP, vec2(-14.0, 60.0))
            .order(egui::Order::Tooltip)
            .show(ctx, |ui| {
                panel_frame(1.0).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let color = if toast.error { CORAL } else { FG };
                        ui.label(RichText::new(&toast.text).size(12.5).color(color));
                        if let Some(path) = &toast.path {
                            if ui.link(RichText::new("Show").size(12.5)).clicked() {
                                reveal = Some(path.clone());
                            }
                        }
                    });
                });
            });
        if let Some(path) = reveal {
            let _ = std::process::Command::new("open").arg("-R").arg(path).spawn();
        }
    }
}

fn install_theme(ctx: &egui::Context) {
    let mut fonts = egui::FontDefinitions::default();
    egui_phosphor::add_to_fonts(&mut fonts, egui_phosphor::Variant::Regular);
    ctx.set_fonts(fonts);

    let mut visuals = egui::Visuals::dark();
    visuals.panel_fill = BG;
    visuals.window_fill = PANEL;
    visuals.extreme_bg_color = Color32::from_rgb(0x0d, 0x0d, 0x12);
    visuals.override_text_color = Some(FG);
    visuals.selection.bg_fill = TEAL.gamma_multiply(0.35);
    visuals.selection.stroke = Stroke::new(1.0, TEAL);
    visuals.hyperlink_color = TEAL;
    visuals.widgets.inactive.bg_fill = PANEL_2;
    visuals.widgets.inactive.weak_bg_fill = PANEL_2;
    visuals.widgets.hovered.weak_bg_fill = Color32::from_rgb(0x24, 0x24, 0x2c);
    visuals.widgets.active.weak_bg_fill = Color32::from_rgb(0x2c, 0x2c, 0x36);
    for w in [
        &mut visuals.widgets.noninteractive,
        &mut visuals.widgets.inactive,
        &mut visuals.widgets.hovered,
        &mut visuals.widgets.active,
        &mut visuals.widgets.open,
    ] {
        w.corner_radius = CornerRadius::same(8);
    }
    visuals.window_corner_radius = CornerRadius::same(14);
    visuals.window_stroke = Stroke::new(1.0, BORDER);
    ctx.set_visuals_of(egui::Theme::Dark, visuals.clone());
    ctx.set_visuals_of(egui::Theme::Light, visuals);
    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|style| {
        style.spacing.button_padding = vec2(10.0, 5.0);
        style.spacing.slider_width = 190.0;
        style.interaction.tooltip_delay = 0.4;
    });
}
