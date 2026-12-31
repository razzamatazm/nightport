//! Test hooks. `--ui-shot PATH` runs the real window for a few seconds,
//! optionally drives a recording and a still through the same code the
//! buttons use, saves the window contents to PATH and quits. Flags are
//! listed in docs/verifying.md.

use std::time::{Duration, Instant};

use super::shortcuts_panel::Listening;
use super::App;
use crate::settings::{Aspect, InsetShape};
use crate::shortcuts::{Chord, Panel, ALL};
use crate::video::Effect;

/// `--replay-save AT[:LAST][,AT[:LAST]...]`: when to save a replay, in
/// seconds from the start of the run, and how much of the buffer: a number
/// of seconds, or all of it when left out.
fn replay_saves() -> Vec<(f32, Option<u32>)> {
    let parse = |part: &str| {
        let (at, last) = part.split_once(':').map_or((part, None), |(at, last)| (at, last.parse().ok()));
        Some((at.parse().ok()?, last))
    };
    crate::selftest::arg("--replay-save").map(|list| list.split(',').filter_map(parse).collect()).unwrap_or_default()
}

/// The panel the flags open: that of the last one, as there is one at most.
fn panel_asked(args: &[String]) -> Option<Panel> {
    args.iter().rev().find_map(|arg| match arg.as_str() {
        "--settings" => Some(Panel::Settings),
        "--mixer" => Some(Panel::Mixer),
        "--shortcuts" | "--rebind" => Some(Panel::Shortcuts),
        _ => None,
    })
}

/// Extra running time that the `--menu-click` flags need.
fn click_time(args: &[String]) -> Duration {
    let clicks = args.iter().filter(|a| *a == "--menu-click").count() as u64;
    Duration::from_millis((1500 * clicks).saturating_sub(2500))
}

/// Prints a line of a test run's report. Unlike `println!`, which panics, it
/// carries on when nobody is reading any more (`... | head`), so the run still
/// saves its picture and closes its window.
macro_rules! say {
    ($($arg:tt)*) => {{
        use std::io::Write;
        let _ = writeln!(std::io::stdout(), $($arg)*);
    }};
}
pub(super) use say;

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
            // A replay save gets three seconds after it to reach its file.
            let saves = replay_saves().iter().map(|(at, _)| (at - 1.0).max(0.0)).fold(0.0, f32::max);
            // Menu clicks run 1.5 s apart, and the run lasts long enough for
            // the last of them to settle.
            self.test_length =
                Duration::from_secs(4) + self.test_extra.max(Duration::from_secs_f32(saves)) + click_time(&args);
            self.ui_shot = Some((path.into(), Instant::now() + self.test_length, false));
        }
        let has = |flag: &str| args.iter().any(|a| a == flag);
        // Every test run starts from the same settings, unless it is a test
        // of what a relaunch remembers.
        let keep = has("--keep-settings");
        if !keep {
            self.settings = crate::settings::Settings::default();
        }
        if let Some(panel) = panel_asked(&args) {
            self.panel.open(panel);
        }
        if let (Some(changing), Some(label)) = (self.panel.changing(), crate::selftest::arg("--rebind")) {
            match ALL.iter().find(|s| s.label == label) {
                Some(spec) => {
                    let old = self.settings.shortcuts.chords(spec.action).first().copied();
                    changing.listen(Listening { action: spec.action, old, lost: None });
                }
                None => say!("no shortcut is called {label}"),
            }
        }
        self.test_scroll = crate::selftest::arg("--settings-scroll").and_then(|n| n.parse().ok());
        self.test_update = crate::selftest::arg("--update-found");
        self.test_ask = has("--update-ask");
        self.test_hover = crate::selftest::arg("--hover").and_then(|at| {
            let (x, y) = at.split_once(',')?;
            Some(egui::pos2(x.parse().ok()?, y.parse().ok()?))
        });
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
        self.settings.replay_on = has("--replay-on");
        if let Some(length) = crate::selftest::arg("--replay-length").and_then(|n| n.parse().ok()) {
            self.settings.replay_seconds = length;
        }
        // The folder settings. They only take effect with `--use-folders`:
        // without it a test run's own directory wins, as `NIGHTPORT_DATA_DIR` does.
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
        self.ephemeral = !keep;
        true
    }
}
impl App {
    /// `--hover X,Y` rests the pointer there two seconds before the picture.
    pub(super) fn test_pointer(&mut self, input: &mut egui::RawInput) {
        let due = self
            .ui_shot
            .as_ref()
            .is_some_and(|(_, at, _)| at.saturating_duration_since(Instant::now()) < Duration::from_secs(2));
        if let Some(pos) = self.test_hover.take_if(|_| due) {
            input.events.push(egui::Event::PointerMoved(pos));
        }
        self.test_click(input);
    }

    /// `--click X,Y[/X,Y...]` clicks at those points, one every half second
    /// from the first second on.
    fn test_click(&mut self, input: &mut egui::RawInput) {
        let Some((_, at, _)) = &self.ui_shot else {
            return;
        };
        let elapsed = self.test_length.saturating_sub(at.saturating_duration_since(Instant::now()));
        let due = Duration::from_millis(1000 + 500 * self.test_clicked as u64);
        if elapsed < due {
            return;
        }
        let Some(list) = crate::selftest::arg("--click") else {
            return;
        };
        let Some(point) = list.split('/').nth(self.test_clicked) else {
            return;
        };
        self.test_clicked += 1;
        let Some((Ok(x), Ok(y))) = point.split_once(',').map(|(x, y)| (x.parse(), y.parse())) else {
            say!("no such point: {point}");
            return;
        };
        say!("clicked {point}");
        let pos = egui::pos2(x, y);
        input.events.push(egui::Event::PointerMoved(pos));
        for pressed in [true, false] {
            let (button, modifiers) = (egui::PointerButton::Primary, egui::Modifiers::NONE);
            input.events.push(egui::Event::PointerButton { pos, button, pressed, modifiers });
        }
    }

    /// Test hook. `--press CHORD[,CHORD...]` hands the app key presses as the
    /// window would, one every half second from the first second on.
    pub(super) fn press_hook(&mut self, ctx: &egui::Context) {
        let Some((_, at, _)) = &self.ui_shot else {
            return;
        };
        let Some(list) = crate::selftest::arg("--press") else {
            return;
        };
        let elapsed = self.test_length.saturating_sub(at.saturating_duration_since(Instant::now()));
        let due = Duration::from_millis(1000 + 500 * self.test_presses as u64);
        let Some(name) = list.split(',').nth(self.test_presses).filter(|_| elapsed >= due) else {
            return;
        };
        self.test_presses += 1;
        let Some(chord) = Chord::parse(name) else {
            say!("no such keys: {name}");
            return;
        };
        say!("pressed {name}");
        let mac = cfg!(target_os = "macos");
        let modifiers = egui::Modifiers {
            alt: chord.alt,
            ctrl: chord.ctrl,
            shift: chord.shift,
            mac_cmd: chord.cmd,
            command: if mac { chord.cmd } else { chord.ctrl },
        };
        let event = egui::Event::Key { key: chord.key, physical_key: None, pressed: true, repeat: false, modifiers };
        ctx.input_mut(|i| i.events.push(event));
    }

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
            self.panel.close();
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
                    say!("timer reads {:.2} s{state}", t.as_secs_f32());
                }
                say!(
                    "recorded {} frames, skipped {}; capture dropped {} of {} since start",
                    count(&self.recorder.written),
                    count(&self.recorder.skipped),
                    stats.dropped.load(std::sync::atomic::Ordering::Relaxed),
                    stats.frames.load(std::sync::atomic::Ordering::Relaxed),
                );
                self.toggle_recording(ctx);
            }
        }

        // `--replay-save AT:LAST,...` saves replays through the same call as
        // the keys, the toolbar button and the menu.
        let elapsed = self.test_length.saturating_sub(left).as_secs_f32();
        if let Some((_, last)) = replay_saves().get(self.test_replays).filter(|(at, _)| elapsed >= *at) {
            self.test_replays += 1;
            say!("replay save asked for at {elapsed:.2} s: {}", last.map_or("all".into(), |n| format!("last {n} s")));
            self.save_replay(*last, ctx);
        }

        // `--menu-click "View>Stats"` chooses menu items as a click
        // would, one every 1.5 s from the first second on. `--window-info`
        // prints where the window is before each, and before the picture.
        let info = std::env::args().any(|a| a == "--window-info");
        let report = |app: &App| {
            if let Some(place) = app.place.as_ref().filter(|_| info) {
                say!("{}", place.describe());
            }
        };
        let clicks: Vec<String> = std::env::args()
            .zip(std::env::args().skip(1))
            .filter_map(|(flag, path)| (flag == "--menu-click").then_some(path))
            .collect();
        if let Some(path) = clicks.get(self.test_clicks) {
            let elapsed = self.test_length.saturating_sub(left);
            if elapsed >= Duration::from_millis(1000 + 1500 * self.test_clicks as u64) {
                report(self);
                self.test_clicks += 1;
                match self.menu.click(path) {
                    Ok(()) => say!("chose {path}"),
                    Err(e) => say!("could not choose {path}: {e}"),
                }
            }
        }

        if !asked && left.is_zero() {
            report(self);
            if std::env::args().any(|a| a == "--menu-dump") {
                say!("{}", self.menu.dump().trim_end());
            }
            self.ui_shot = Some((path.clone(), at, true));
            if self.settings.replay_on {
                let count = |c: &std::sync::atomic::AtomicU32| c.load(std::sync::atomic::Ordering::Relaxed);
                let held = self.recorder.replay_held().unwrap_or_default();
                say!(
                    "replay buffered {} frames, skipped {}; holds {:.1} s, {:.1} MB; microphone {}",
                    count(&self.recorder.replay_frames),
                    count(&self.recorder.replay_skipped),
                    held.seconds,
                    held.bytes as f64 / 1e6,
                    if self.mic.in_replay() { "mixed in" } else { "not mixed in" }
                );
                // Windows runs the buffer on an encoder of its own, which stands back for a recording.
                #[cfg(windows)]
                say!("replay left {} frames to a recording", count(&self.recorder.replay_yielded));
            }
            if has("--mic-meter") {
                say!(
                    "microphone {} at the end; loudest peak {:.4} ({:.0}% of the meter)",
                    if self.mic.stream().is_some() { "open" } else { "closed" },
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
                    Ok(()) => say!("saved {}", path.display()),
                    Err(e) => log::error!("window grab failed: {e}"),
                }
                ctx2.send_viewport_cmd(egui::ViewportCommand::Close);
            })));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_panel_flag_wins() {
        let asked = |args: &str| panel_asked(&args.split(' ').map(String::from).collect::<Vec<_>>());
        assert_eq!(asked("--ui-shot x.png --idle"), None);
        assert_eq!(asked("--settings --mixer"), Some(Panel::Mixer));
        assert_eq!(asked("--mixer --settings --idle"), Some(Panel::Settings));
        assert_eq!(asked("--settings --rebind Mixer"), Some(Panel::Shortcuts));
        assert_eq!(asked("--rebind Mixer --shortcuts"), Some(Panel::Shortcuts));
    }
}
