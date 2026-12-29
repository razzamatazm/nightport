//! Test hooks. `--ui-shot PATH` runs the real window for a few seconds,
//! optionally drives a recording and a still through the same code the
//! buttons use, saves the window contents to PATH and quits. Flags are
//! listed in docs/verifying.md.

use std::time::{Duration, Instant};

use super::App;
use crate::settings::{Aspect, InsetShape};
use crate::video::Effect;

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
            self.ui_shot = Some((path.into(), Instant::now() + Duration::from_secs(4) + self.test_extra, false));
        }
        // Every test run starts from the same settings.
        self.settings = crate::settings::Settings::default();
        let has = |flag: &str| args.iter().any(|a| a == flag);
        self.settings_open = has("--settings");
        self.test_scroll = crate::selftest::arg("--settings-scroll").and_then(|n| n.parse().ok());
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
        self.settings.quality = crate::selftest::quality_arg();
        // The folder settings. They only take effect with `--use-folders`:
        // without it a test run's own directory wins, as `ARCADE_DATA_DIR` does.
        self.settings.recordings_dir = crate::selftest::arg("--rec-dir").map(Into::into);
        self.settings.screenshots_dir = crate::selftest::arg("--shot-dir").map(Into::into);
        if has("--ultrawide") {
            self.settings.aspect = Aspect::Ultrawide;
        }
        if let Some(name) = args.iter().position(|a| a == "--mic").and_then(|i| args.get(i + 1)) {
            let name = name.to_lowercase();
            self.settings.mic_device =
                self.devices.audio.inputs.iter().find(|d| d.name.to_lowercase().contains(&name)).map(|d| d.id.clone());
        }
        if let Some(gain) = crate::selftest::arg("--mic-gain").and_then(|g| g.parse().ok()) {
            self.settings.mic_gain = gain;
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
        self.ephemeral = true;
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
        let has = |flag: &str| std::env::args().any(|a| a == flag);
        // `--mic-meter` reports what the settings panel's meter saw, and
        // `--settings-close` shuts the panel a second before the end, which
        // should close the microphone with it.
        self.test_mic_peak = self.test_mic_peak.max(self.mic_level);
        if has("--settings-close") && left < Duration::from_millis(1000) {
            self.settings_open = false;
        }

        if std::env::args().any(|a| a == "--rec") {
            let recording = self.recorder.elapsed().is_some();
            // `--pause AT:FOR,...` pauses and resumes through the same call as the key and the button.
            if let (true, Some(began)) = (recording, self.test_rec_began) {
                let pauses = crate::selftest::pauses_arg();
                if crate::selftest::paused_at(&pauses, began.elapsed().as_secs_f32()) != self.recorder.paused() {
                    self.toggle_pause();
                }
            }
            if self.test_step == 0
                && left < Duration::from_millis(2500) + self.test_extra
                && self.main_src.size().is_some()
            {
                self.test_step = 1;
                self.test_rec_began = Some(Instant::now());
                self.toggle_recording(ctx);
            } else if self.test_step == 1 && left < Duration::from_millis(1200) {
                self.test_step = 2;
                self.take_screenshot(ctx);
            } else if self.test_step == 2 && left < Duration::from_millis(700) && recording && !has("--rec-leave") {
                self.test_step = 3;
                let count = |c: &std::sync::atomic::AtomicU32| c.load(std::sync::atomic::Ordering::Relaxed);
                let stats = &self.main.slot.stats;
                if let Some(t) = self.recorder.elapsed() {
                    let state = if self.recorder.paused() { ", paused" } else { "" };
                    println!("timer reads {:.2} s{state}", t.as_secs_f32());
                }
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

        if !asked && left.is_zero() {
            self.ui_shot = Some((path.clone(), at, true));
            if has("--mic-meter") {
                println!(
                    "microphone {} at the end; loudest peak {:.4} ({:.0}% of the meter)",
                    if self.mic.is_some() { "open" } else { "closed" },
                    self.test_mic_peak,
                    crate::audio::meter_position(self.test_mic_peak) * 100.0
                );
            }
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
