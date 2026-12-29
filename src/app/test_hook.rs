//! Test hooks. `--ui-shot PATH` runs the real window for a few seconds,
//! optionally drives a recording and a still through the same code the
//! buttons use, saves the window contents to PATH and quits. Flags are
//! listed in docs/verifying.md.

use std::time::{Duration, Instant};

use super::App;
use crate::settings::{Aspect, InsetShape};
use crate::video::Effect;

/// Extra running time that the `--menu-click` flags need.
fn click_time(args: &[String]) -> Duration {
    let clicks = args.iter().filter(|a| *a == "--menu-click").count() as u64;
    Duration::from_millis((1500 * clicks).saturating_sub(2500))
}

impl App {
    /// Apply `--ui-shot` and its companion flags. Returns true for a test
    /// run, which never writes settings back.
    pub(super) fn apply_test_args(&mut self) -> bool {
        let args: Vec<String> = std::env::args().collect();
        let Some(i) = args.iter().position(|a| a == "--ui-shot") else {
            return false;
        };
        if let Some(path) = args.get(i + 1) {
            // `--rec-seconds N` lengthens the test recording.
            let extra = args
                .iter()
                .position(|a| a == "--rec-seconds")
                .and_then(|i| args.get(i + 1)?.parse::<f32>().ok())
                .map_or(0.0, |n| (n - 1.8).max(0.0));
            self.test_extra = Duration::from_secs_f32(extra);
            // Menu clicks run 1.5 s apart, and the run lasts long enough for
            // the last of them to settle.
            let length = Duration::from_secs(4) + self.test_extra + click_time(&args);
            self.ui_shot = Some((path.into(), Instant::now() + length, false));
        }
        let has = |flag: &str| args.iter().any(|a| a == flag);
        // Every test run starts from the same settings, unless it is a test
        // of what a relaunch remembers.
        let keep = has("--keep-settings");
        if !keep {
            self.settings = crate::settings::Settings::default();
        }
        self.settings_open = has("--settings");
        self.want_running = !has("--idle");
        self.settings.pip_on = has("--pip");
        self.settings.show_stats = has("--stats");
        self.settings.effect = if has("--crt") {
            Effect::Crt
        } else if has("--sharpen") {
            Effect::Sharpen
        } else {
            Effect::None
        };
        if has("--circle") {
            self.settings.pip_shape = InsetShape::Circle;
            (self.settings.pip_zoom, self.settings.pip_pan_x, self.settings.pip_pan_y) = (2.2, 0.35, -0.2);
        }
        if has("--square") {
            self.settings.pip_shape = InsetShape::Square;
        }
        if has("--h264") {
            self.settings.codec = crate::settings::Codec::H264;
        }
        if has("--hevc") {
            self.settings.codec = crate::settings::Codec::Hevc;
        }
        if has("--ultrawide") {
            self.settings.aspect = Aspect::Ultrawide;
        }
        if let Some(name) = args.iter().position(|a| a == "--mic").and_then(|i| args.get(i + 1)) {
            let name = name.to_lowercase();
            self.settings.mic_device =
                self.devices.audio.inputs.iter().find(|d| d.name.to_lowercase().contains(&name)).map(|d| d.id.clone());
        }
        if has("--1440") {
            (self.settings.width, self.settings.height, self.settings.fps) = (2560, 1440, 120.0);
        }
        if has("--4k") {
            (self.settings.width, self.settings.height, self.settings.fps) = (3840, 2160, 60.0);
        }
        if has("--1080") {
            (self.settings.width, self.settings.height, self.settings.fps) = (1920, 1080, 0.0);
        }
        // A test run must not overwrite the user's settings.
        self.saved = self.settings.clone();
        self.ephemeral = !keep;
        true
    }
}
impl App {
    /// Test hook. Keeps the chrome up, optionally drives a recording and a
    /// still through the real code paths (`--rec`), then saves the window.
    pub(super) fn ui_shot_hook(&mut self, ctx: &egui::Context) {
        let Some((path, at, asked)) = self.ui_shot.clone() else {
            return;
        };
        self.last_activity = Instant::now();
        ctx.request_repaint_after(Duration::from_millis(100));
        let left = at.saturating_duration_since(Instant::now());

        if std::env::args().any(|a| a == "--rec") {
            let recording = self.recorder.elapsed().is_some();
            if self.test_step == 0
                && left < Duration::from_millis(2500) + self.test_extra
                && self.main_src.size().is_some()
            {
                self.test_step = 1;
                self.toggle_recording(ctx);
            } else if self.test_step == 1 && left < Duration::from_millis(1200) {
                self.test_step = 2;
                self.take_screenshot(ctx);
            } else if self.test_step == 2 && left < Duration::from_millis(700) && recording {
                self.test_step = 3;
                let count = |c: &std::sync::atomic::AtomicU32| c.load(std::sync::atomic::Ordering::Relaxed);
                let stats = &self.main.slot.stats;
                println!(
                    "recorded {} frames, skipped {}; capture dropped {} of {} since start",
                    count(&self.recorder.written),
                    count(&self.recorder.skipped),
                    stats.dropped.load(std::sync::atomic::Ordering::Relaxed),
                    stats.frames.load(std::sync::atomic::Ordering::Relaxed),
                );
                self.toggle_recording(ctx);
            }
        }

        // `--menu-click "View>Stats Overlay"` chooses menu items as a click
        // would, one every 1.5 s from the first second on. `--window-info`
        // prints where the window is before each, and before the picture.
        let info = std::env::args().any(|a| a == "--window-info");
        let report = |app: &App| {
            if let Some(place) = app.place.as_ref().filter(|_| info) {
                println!("{}", place.describe());
            }
        };
        let clicks: Vec<String> = std::env::args()
            .zip(std::env::args().skip(1))
            .filter_map(|(flag, path)| (flag == "--menu-click").then_some(path))
            .collect();
        if let Some(path) = clicks.get(self.test_clicks) {
            let args: Vec<String> = std::env::args().collect();
            let length = Duration::from_secs(4) + self.test_extra + click_time(&args);
            let elapsed = length.saturating_sub(left);
            if elapsed >= Duration::from_millis(1000 + 1500 * self.test_clicks as u64) {
                report(self);
                self.test_clicks += 1;
                match self.menu.click(path) {
                    Ok(()) => println!("chose {path}"),
                    Err(e) => println!("could not choose {path}: {e}"),
                }
            }
        }

        if !asked && left.is_zero() {
            report(self);
            if std::env::args().any(|a| a == "--menu-dump") {
                print!("{}", self.menu.dump());
            }
            self.ui_shot = Some((path.clone(), at, true));
            let ctx2 = ctx.clone();
            ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |image| {
                let bytes: Vec<u8> = image.pixels().iter().flat_map(|c| c.to_array()).collect();
                match crate::video::write_png(
                    &path.to_string_lossy(),
                    image.width() as u32,
                    image.height() as u32,
                    &bytes,
                ) {
                    Ok(()) => println!("saved {}", path.display()),
                    Err(e) => eprintln!("window grab failed: {e}"),
                }
                ctx2.send_viewport_cmd(egui::ViewportCommand::Close);
            })));
        }
    }
}
