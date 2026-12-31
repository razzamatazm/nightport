//! The window: stage, dock, settings, and the session logic that keeps the
//! capture and audio engines matched to what the user asked for.

use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{vec2, Align2, Color32, CornerRadius, FontId, Key, Rect, RichText, Sense, Stroke, Vec2};
use egui_phosphor::regular as icon;
use parking_lot::Mutex;

use crate::audio::{self, AudioDevices, Monitor};
use crate::capture::{self, Capture, CaptureState, ColorMatrix, Permission, StartRequest, VideoDevice};
use crate::inset::InsetSpec;
use crate::record::{self, Recorder};
use crate::settings::{self, Aspect, InsetShape, LevelsMode, Settings};
use crate::shortcuts::{self, Action, AppState, Available, Chord};
use crate::updates::{self, Updater};
use crate::video::{self, Effect, Gpu, Inset, Levels, Look, Source};
use microphone::Microphone;
use tip::Tip;

mod choice;
mod displays;
mod menu;
mod microphone;
mod mixer;
mod overlay;
mod saving;
mod session;
mod settings_panel;
mod shortcuts_panel;
mod test_hook;
mod tip;

#[cfg(windows)]
pub use displays::monitors;

const BG: Color32 = Color32::from_rgb(0x0a, 0x0a, 0x0a);
const PANEL: Color32 = Color32::from_rgb(0x11, 0x11, 0x14);
const PANEL_2: Color32 = Color32::from_rgb(0x1a, 0x1a, 0x20);
const FG: Color32 = Color32::from_rgb(0xf5, 0xf5, 0xf5);
const MUTED: Color32 = Color32::from_rgb(0x8c, 0x8c, 0x8f);
const BORDER: Color32 = Color32::from_rgb(0x26, 0x26, 0x2b);
const CORAL: Color32 = Color32::from_rgb(0xf8, 0x64, 0x61);
const TEAL: Color32 = Color32::from_rgb(0x27, 0xd4, 0xb3);

/// How far the inset can zoom into the camera's picture.
const MAX_INSET_ZOOM: f32 = 6.0;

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

/// The two save folders that Settings can move.
#[derive(Clone, Copy, PartialEq)]
enum Folder {
    Recordings,
    Screenshots,
}

enum Event {
    Saved {
        path: PathBuf,
        /// The folder chosen in Settings, when the save could not go there.
        instead_of: Option<PathBuf>,
    },
    /// A replay reached its file.
    ReplaySaved {
        path: PathBuf,
        instead_of: Option<PathBuf>,
        /// How long the clip is, and how long a clip was asked for.
        seconds: f64,
        asked: u32,
    },
    Failed(String),
    PermissionChanged,
    FolderChosen(Folder, PathBuf),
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
    /// When to try again after a session stopped by itself.
    main_retry: Option<Instant>,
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
    /// The chosen folder the current recording could not be written to.
    rec_instead_of: Option<PathBuf>,
    monitor_error: Option<String>,
    level: f32,

    recorder: Arc<Recorder>,
    mic: Microphone,
    /// What the recorder was last told about the replay buffer.
    replay_set: Option<record::ReplayOptions>,
    /// Options the buffer is about to be given, and since when they have
    /// been wanted. See `sync_replay`.
    replay_next: Option<(record::ReplayOptions, Instant)>,
    mic_level: f32,
    mic_gain: Arc<std::sync::atomic::AtomicU32>,
    /// Microphone access, cached like `permission`.
    mic_access: std::cell::Cell<(Permission, Instant)>,
    /// Access was asked for from the mixer or the settings panel; once is enough.
    mic_asked: bool,
    events_tx: Sender<Event>,
    events_rx: Receiver<Event>,
    toast: Option<Toast>,

    menu: menu::MenuBar,
    /// `None` in builds that something else keeps up to date, and in test runs.
    updater: Option<Updater>,
    /// Test hook (`--update-found VERSION`): shows the notice without a check.
    test_update: Option<String>,
    /// Test hook (`--update-ask`): shows the question about the daily check.
    test_ask: bool,
    /// The window as the system sees it, for moving it between displays.
    place: Option<displays::WindowPlace>,
    settings_open: bool,
    mixer_open: bool,
    /// Middle of the toolbar's speaker, which the mixer opens over.
    mixer_x: f32,
    /// Never open along with Settings or the mixer: they take the same place.
    shortcuts_open: bool,
    /// The shortcut its panel is waiting for. Keys do nothing else meanwhile.
    listening: Option<shortcuts_panel::Listening>,
    /// The keys last pressed there, when they cannot be used.
    shortcut_refused: Option<Chord>,
    lost_shortcuts: Vec<shortcuts_panel::Lost>,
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
    test_clicks: usize,
    /// Test hook (`--press`): how many of its keys have been pressed.
    test_presses: usize,
    test_extra: Duration,
    /// When the test recording began, for `--pause`.
    test_rec_began: Option<Instant>,
    /// How long a test run lasts.
    test_length: Duration,
    /// Test hook (`--replay-save`): how many of its saves have been asked for.
    test_replays: usize,
    /// Test hook (`--settings-scroll N`): how far down the settings panel is scrolled.
    test_scroll: Option<f32>,
    /// Test hook (`--mic-meter`): the highest level the microphone meter reached.
    test_mic_peak: f32,
    /// `--hover X,Y`, until the pointer has been put there.
    test_hover: Option<egui::Pos2>,
    /// `--click`s made so far.
    test_clicked: usize,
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

        let mic_gain = Arc::new(std::sync::atomic::AtomicU32::new(1.0f32.to_bits()));
        let mic = Microphone::new(microphone::Engines { recorder: recorder.clone(), gain: mic_gain.clone() });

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
            main_retry: None,
            pip,
            pip_active: None,
            want_running: false,
            monitor: None,
            monitor_key: None,
            awake: None,
            rec_aspect: None,
            rec_instead_of: None,
            monitor_error: None,
            level: 0.0,
            recorder,
            mic,
            replay_set: None,
            replay_next: None,
            mic_level: 0.0,
            mic_access: std::cell::Cell::new((capture::microphone_permission(), Instant::now())),
            mic_asked: false,
            mic_gain,
            events_tx,
            events_rx,
            toast: None,
            menu: menu::MenuBar::install(wake.clone()),
            updater: None,
            test_update: None,
            test_ask: false,
            place: displays::WindowPlace::new(cc),
            settings_open: false,
            mixer_open: false,
            mixer_x: 0.0,
            shortcuts_open: false,
            listening: None,
            shortcut_refused: None,
            lost_shortcuts: Vec::new(),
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
            test_clicks: 0,
            test_presses: 0,
            test_extra: Duration::ZERO,
            test_rec_began: None,
            test_length: Duration::ZERO,
            test_replays: 0,
            test_scroll: None,
            test_mic_peak: 0.0,
            test_hover: None,
            test_clicked: 0,
        };
        if app.apply_test_args() {
            return app;
        }
        app.updater = Updater::start(&app.settings, wake);
        // Start straight away when a capture card, or the device the user
        // chose, is waiting and access was granted before.
        if app.settings.auto_start && app.camera_permission() == Permission::Granted && app.choice().picture.is_some() {
            app.want_running = true;
            app.ask_for_audio();
        }
        app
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

    fn notify(&mut self, text: impl Into<String>, path: Option<PathBuf>, error: bool) {
        let text = text.into();
        if self.ephemeral {
            // Test runs cannot see the window, so they print what it said.
            test_hook::say!("notice: {}", text.replace('\n', " "));
        }
        self.toast = Some(Toast { text, path, error, at: Instant::now() });
    }

    fn set_effect(&mut self, effect: Effect) {
        self.settings.effect = if self.settings.effect == effect { Effect::None } else { effect };
    }

    /// Enter or leave fullscreen. Entering goes to the display chosen in
    /// View, Full Screen On when it is connected, and otherwise stays on the
    /// display the window is on.
    fn toggle_fullscreen(&mut self, ctx: &egui::Context) {
        self.fullscreen = !self.fullscreen;
        if self.fullscreen {
            if let (Some(place), Some(display)) = (&self.place, &self.settings.fullscreen_display) {
                place.move_to(display);
            }
        }
        ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(self.fullscreen));
    }

    fn toggle_settings(&mut self) {
        self.close_shortcuts();
        self.settings_open = !self.settings_open;
        self.mixer_open = false;
    }

    fn toggle_stats(&mut self) {
        self.settings.show_stats = !self.settings.show_stats;
    }

    /// Run what the menu asked for.
    fn menu_commands(&mut self, ctx: &egui::Context) {
        use menu::Command;
        while let Some(command) = self.menu.poll() {
            match command {
                Command::Do(action) => self.run(action, ctx),
                #[cfg(target_os = "macos")]
                Command::CheckForUpdates => {
                    if let Some(updater) = &self.updater {
                        updater.check();
                    }
                }
                Command::Quit => quit(ctx),
                Command::FullscreenOn(display) => self.settings.fullscreen_display = display,
            }
        }
    }

    /// Do what a shortcut, a menu item or a toolbar button stands for.
    fn run(&mut self, action: Action, ctx: &egui::Context) {
        if action.now(&self.action_state()).available == Available::No {
            return;
        }
        match action {
            Action::Capture if self.want_running => self.end_session(),
            Action::Capture => self.start_session(),
            Action::Settings => self.toggle_settings(),
            Action::Shortcuts => self.toggle_shortcuts(),
            Action::Mixer => self.toggle_mixer(),
            Action::Record => self.toggle_recording(ctx),
            Action::Pause => self.toggle_pause(),
            Action::Screenshot => self.take_screenshot(ctx),
            Action::SaveReplay(last) => self.save_replay(last, ctx),
            Action::ShowRecordings => saving::show_recordings(self.settings.recordings_dir.as_deref()),
            Action::Fullscreen => self.toggle_fullscreen(ctx),
            Action::Inset => self.settings.pip_on = !self.settings.pip_on,
            Action::Mirror => self.settings.mirror = !self.settings.mirror,
            Action::Sharpen => self.set_effect(Effect::Sharpen),
            Action::Crt => self.set_effect(Effect::Crt),
            Action::Stats => self.toggle_stats(),
            Action::AlwaysOnTop => self.settings.always_on_top = !self.settings.always_on_top,
            Action::Mute => self.settings.audio_on = !self.settings.audio_on,
            Action::VolumeUp => self.settings.volume = (self.settings.volume + 0.05).min(1.0),
            Action::VolumeDown => self.settings.volume = (self.settings.volume - 0.05).max(0.0),
        }
    }

    /// What the actions go by.
    fn action_state(&self) -> AppState {
        let s = &self.settings;
        AppState {
            capturing: self.want_running,
            session: self.main_active.is_some(),
            picture: self.main_src.size().is_some(),
            recording: self.recorder.elapsed().is_some(),
            paused: self.recorder.paused(),
            finishing: self.recorder.busy(),
            replay_on: s.replay_on,
            replay_saving: self.recorder.replay_saving(),
            settings_open: self.settings_open,
            shortcuts_open: self.shortcuts_open,
            mixer_open: self.mixer_open,
            fullscreen: self.fullscreen,
            inset: s.pip_on,
            mirror: s.mirror,
            sharpen: s.effect == Effect::Sharpen,
            crt: s.effect == Effect::Crt,
            stats: s.show_stats,
            always_on_top: s.always_on_top,
            muted: !s.audio_on,
        }
    }

    fn menu_state(&self) -> menu::State {
        menu::State {
            app: self.action_state(),
            fullscreen_display: self.settings.fullscreen_display.clone(),
            shortcuts: self.settings.shortcuts.clone(),
            listening: self.listening.is_some(),
            #[cfg(target_os = "macos")]
            can_update: self.updater.is_some(),
        }
    }

    /// What is known about newer versions. `None` when this build does not ask.
    fn update_status(&self) -> Option<updates::Status> {
        match &self.test_update {
            Some(version) => Some(updates::Status::Available(version.clone())),
            None => self.updater.as_ref().map(Updater::status),
        }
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
                Event::Saved { path, instead_of } => {
                    if self.ephemeral {
                        // Test runs report where their output went.
                        test_hook::say!("saved {}", path.display());
                    }
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    match instead_of {
                        Some(lost) => {
                            let lost = settings::display_path(&lost);
                            let text = format!("Saved {name} in the default folder.\n{lost} is not available.");
                            self.notify(text, Some(path), true);
                        }
                        None => self.notify(format!("Saved {name}"), Some(path), false),
                    }
                }
                Event::ReplaySaved { path, instead_of, seconds, asked } => {
                    if self.ephemeral {
                        test_hook::say!("saved {}", path.display());
                    }
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    let mut text = format!("Saved {name}\n{}", saving::replay_length_note(seconds, asked));
                    if let Some(lost) = &instead_of {
                        let lost = settings::display_path(lost);
                        text += &format!("\nIn the default folder: {lost} is not available.");
                    }
                    self.notify(text, Some(path), instead_of.is_some());
                }
                Event::FolderChosen(Folder::Recordings, path) => self.settings.recordings_dir = Some(path),
                Event::FolderChosen(Folder::Screenshots, path) => self.settings.screenshots_dir = Some(path),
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

        // On macOS the window's green button enters and leaves fullscreen without
        // going through `toggle_fullscreen`.
        if let Some(fullscreen) = ctx.input(|i| i.viewport().fullscreen) {
            self.fullscreen = fullscreen;
        }
        if let Some(place) = &self.place {
            place.settle();
            place.keep_on_top(self.settings.always_on_top);
        }

        let peak = self.audio_shared.take_peak();
        self.level = peak.max(self.level * 0.85);
        match self.mic.stream() {
            Some(mic) => self.mic_level = mic.take_peak().max(self.mic_level * 0.85),
            None => self.mic_level = 0.0,
        }
        if (self.settings_open || self.mixer_open) && self.mic.stream().is_some() {
            // Keeps the meter moving on the idle screen, where nothing else repaints.
            ctx.request_repaint_after(Duration::from_millis(33));
        }

        if let Some(updater) = &mut self.updater {
            let busy = self.recorder.elapsed().is_some() || self.recorder.busy() || self.recorder.replay_saving();
            updater.sync(&mut self.settings, busy);
            #[cfg(target_os = "macos")]
            if updater.take_held() {
                self.notify("The update goes ahead once the recording is saved.", None, false);
            }
        }

        if !self.ephemeral && self.settings != self.saved && self.saved_at.elapsed() > Duration::from_secs(1) {
            self.settings.save();
            self.saved = self.settings.clone();
            self.saved_at = Instant::now();
        }
        if self.recorder.elapsed().is_some() || self.toast.is_some() || self.recorder.replay_saving() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    fn hotkeys(&mut self, ctx: &egui::Context) {
        if let Some(listening) = self.listening {
            self.hear_shortcut(ctx, listening);
            return;
        }
        let focused = ctx.egui_wants_keyboard_input();
        let covered = covered(ctx);
        for (chord, repeat) in ctx.input(|i| shortcuts::pressed(&i.events)) {
            if focused && !chord.is_command() {
                continue;
            }
            if chord == Chord::new(Key::Escape, egui::Modifiers::NONE) && !covered && !repeat {
                if self.shortcuts_open {
                    self.close_shortcuts();
                } else if self.settings_open || self.mixer_open {
                    (self.settings_open, self.mixer_open) = (false, false);
                } else if self.fullscreen {
                    self.toggle_fullscreen(ctx);
                }
                continue;
            }
            #[cfg(windows)]
            if chord.ctrl && !chord.alt && !chord.shift && matches!(chord.key, Key::Q | Key::W) {
                quit(ctx);
                continue;
            }
            let Some(action) = self.settings.shortcuts.action(chord) else {
                continue;
            };
            // Holding a key down is one press, except for the volume.
            if (!repeat || action.repeats()) && !menu::handles(&self.settings.shortcuts, action, chord) {
                self.run(action, ctx);
            }
        }
    }

    /// The keys a tooltip shows for `action`, the first two at most.
    fn keys(&self, action: Action) -> Vec<String> {
        self.settings.shortcuts.chords(action).iter().take(2).map(|c| c.label()).collect()
    }

    /// A tooltip: what choosing `action` does now, and its keys.
    fn tip(&self, action: Action, app: &AppState) -> Tip<'static> {
        Tip::new(action.now(app).name, self.keys(action))
    }

    /// Further keys for a tooltip's second line, of the actions that have any.
    fn tip_keys<'a>(&self, actions: &[(Action, &'a str)]) -> Vec<(String, &'a str)> {
        let key = |(action, what): &(Action, &'a str)| {
            Some((self.settings.shortcuts.chords(*action).first()?.label(), *what))
        };
        actions.iter().filter_map(key).collect()
    }
}

/// The same route as closing the window, so `on_exit` finishes a recording
/// first.
fn quit(ctx: &egui::Context) {
    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
}

impl eframe::App for App {
    fn raw_input_hook(&mut self, _ctx: &egui::Context, input: &mut egui::RawInput) {
        self.test_pointer(input);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        // The panels a click elsewhere closes. Taken before anything handles
        // this frame's click: one that opens a panel, or closes a dropdown or
        // menu over it, does no more.
        let clear = !covered(&ctx);
        let close_settings = clear && self.settings_open;
        let close_mixer = clear && self.mixer_open;
        let close_shortcuts = clear && self.shortcuts_open;
        self.pump(&ctx);
        self.press_hook(&ctx);
        self.hotkeys(&ctx);
        self.menu_commands(&ctx);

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
        let show = !live
            || self.settings_open
            || self.mixer_open
            || self.shortcuts_open
            || egui::Popup::is_any_open(&ctx)
            || idle_for < Duration::from_millis(2500);
        let alpha = ctx.animate_bool_with_time(egui::Id::unique("chrome"), show, 0.18);
        if live && show {
            ctx.request_repaint_after(Duration::from_millis(2600).saturating_sub(idle_for));
        }
        if alpha > 0.01 {
            ui.set_opacity(alpha);
            self.top_bar(&ctx, &state, alpha);
            self.dock(&ctx, live, alpha);
            self.update_question(&ctx, alpha);
        } else if live {
            ctx.set_cursor_icon(egui::CursorIcon::None);
        }
        if self.settings.show_stats && live {
            self.stats(&ctx, &state);
        }
        if self.settings_open {
            self.settings_window(&ctx, close_settings);
        }
        if self.mixer_open {
            self.mixer(&ctx, close_mixer);
        }
        if self.shortcuts_open {
            self.shortcuts_window(&ctx, close_shortcuts);
        }
        self.toast_ui(&ctx);
        #[cfg(windows)]
        self.menu.about(&ctx);
        self.ui_shot_hook(&ctx);
        let state = self.menu_state();
        self.menu.sync(&state);
    }

    fn on_exit(&mut self) {
        // Wait for the file to finish writing: quitting mid-finish leaves
        // one that will not play. A replay being saved is waited for too.
        self.stop_recording();
        self.recorder.wait_until_finished(Duration::from_secs(10));
        if !self.ephemeral {
            self.settings.save();
        }
    }
}

/// A dropdown, menu or dialog is open, and takes Esc and clicks first.
fn covered(ctx: &egui::Context) -> bool {
    egui::Popup::is_any_open(ctx) || ctx.memory(|m| m.top_modal_layer().is_some())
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

/// A level meter's bar: the left `level` (0..1) of `rect`.
fn level_bar(painter: &egui::Painter, rect: Rect, level: f32) {
    let bar = Rect::from_min_size(rect.min, vec2(rect.width() * level.clamp(0.0, 1.0), rect.height()));
    painter.rect_filled(bar, 1.0, TEAL);
}

fn tool(ui: &mut egui::Ui, glyph: &str, tip: Tip, active: bool, tint: Color32) -> egui::Response {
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
    tip.show(&resp, ui.opacity());
    resp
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
