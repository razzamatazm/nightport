//! Test hooks. `--ui-shot PATH` runs the real window for a few seconds,
//! optionally drives a recording and a still through the same code the
//! buttons use, saves the window contents to PATH and quits. `test_script`
//! reads its flags and says when each step is due.

use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use super::shortcuts_panel::Listening;
use super::test_script::{Lane, Script, Step, Steps};
use super::App;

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

/// A test run under way.
pub(super) struct TestRun {
    pub script: Script,
    steps: Steps,
    began: Instant,
    /// When the test recording began, for `--pause`.
    rec_began: Option<Instant>,
    /// The highest level the microphone meter reached.
    mic_peak: f32,
}

fn count(c: &AtomicU32) -> u32 {
    c.load(Ordering::Relaxed)
}

impl App {
    /// Set the app up as `script` has it, and start its clock.
    pub(super) fn start_test(&mut self, script: Script) {
        self.settings = script.settings.clone();
        if let Some(panel) = script.panel {
            self.panel.open(panel);
        }
        if let (Some(changing), Some(action)) = (self.panel.changing(), script.rebind) {
            let old = self.settings.shortcuts.chords(action).first().copied();
            changing.listen(Listening { action, old, lost: None });
        }
        self.want_running = !script.idle;
        if let Some(name) = script.mic.as_ref().map(|name| name.to_lowercase()) {
            self.settings.mic_device =
                self.devices.audio.inputs.iter().find(|d| d.name.to_lowercase().contains(&name)).map(|d| d.id.clone());
            if self.settings.mic_device.is_none() {
                say!("no microphone has {name} in its name");
            }
        }
        self.saved = self.settings.clone();
        let steps = Steps::new(&script);
        self.test = Some(Box::new(TestRun { script, steps, began: Instant::now(), rec_began: None, mic_peak: 0.0 }));
    }

    /// A test run that must not write settings back.
    pub(super) fn ephemeral(&self) -> bool {
        self.test.as_ref().is_some_and(|test| !test.script.keep_settings)
    }

    /// The next step in `lane`, if this is a test run and it is due.
    fn test_step(&mut self, lane: Lane) -> Option<Step> {
        let (picture, recording) = (self.main_src.size().is_some(), self.recorder.elapsed().is_some());
        let test = self.test.as_mut()?;
        test.steps.due(lane, test.began.elapsed(), |step| match step {
            Step::Record => picture,
            Step::StopRecording => recording,
            _ => true,
        })
    }

    /// Hand the window the pointer's moves and clicks (`--hover`, `--click`).
    pub(super) fn test_pointer(&mut self, input: &mut egui::RawInput) {
        if let Some(Step::Hover(pos)) = self.test_step(Lane::Hover) {
            input.events.push(egui::Event::PointerMoved(pos));
        }
        if let Some(Step::Click(pos)) = self.test_step(Lane::Click) {
            say!("clicked {},{}", pos.x, pos.y);
            input.events.push(egui::Event::PointerMoved(pos));
            for pressed in [true, false] {
                let (button, modifiers) = (egui::PointerButton::Primary, egui::Modifiers::NONE);
                input.events.push(egui::Event::PointerButton { pos, button, pressed, modifiers });
            }
        }
    }

    /// Hand the app key presses as the window would (`--press`).
    pub(super) fn press_hook(&mut self, ctx: &egui::Context) {
        let Some(Step::Press(name, chord)) = self.test_step(Lane::Keys) else {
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

    /// Keeps the chrome up and takes the steps that are due, each through the
    /// same call as the keys, the toolbar and the menu. The last saves the window.
    pub(super) fn ui_shot_hook(&mut self, ctx: &egui::Context) {
        let Some(test) = &mut self.test else {
            return;
        };
        self.last_activity = Instant::now();
        ctx.request_repaint_after(Duration::from_millis(100));
        test.mic_peak = test.mic_peak.max(self.mic_level);

        // `--pause` pauses and resumes the recording.
        if let (true, Some(began)) = (self.recorder.elapsed().is_some(), test.rec_began) {
            let wanted = crate::selftest::paused_at(&test.script.pauses, began.elapsed().as_secs_f32());
            if wanted != self.recorder.paused() {
                self.toggle_pause();
            }
        }

        match self.test_step(Lane::Recording) {
            Some(Step::Record) => {
                if let Some(test) = &mut self.test {
                    test.rec_began = Some(Instant::now());
                }
                self.toggle_recording(ctx);
            }
            Some(Step::Screenshot) => self.take_screenshot(ctx),
            Some(Step::StopRecording) => {
                self.report_recording();
                self.toggle_recording(ctx);
            }
            _ => {}
        }
        if let Some(Step::SaveReplay(last)) = self.test_step(Lane::Replay) {
            let elapsed = self.test.as_ref().map_or(0.0, |test| test.began.elapsed().as_secs_f32());
            say!("replay save asked for at {elapsed:.2} s: {}", last.map_or("all".into(), |n| format!("last {n} s")));
            self.save_replay(last, ctx);
        }
        if let Some(Step::MenuClick(path)) = self.test_step(Lane::Menu) {
            self.report_window();
            match self.menu.click(&path) {
                Ok(()) => say!("chose {path}"),
                Err(e) => say!("could not choose {path}: {e}"),
            }
        }
        if self.test_step(Lane::Panel).is_some() {
            // Closing it should close the meter's microphone with it.
            self.panel.close();
        }
        if self.test_step(Lane::Window).is_some() {
            self.report_window();
            self.report_end();
            self.save_window(ctx);
        }
    }

    /// `--window-info` prints where the window is.
    fn report_window(&self) {
        let info = self.test.as_ref().is_some_and(|test| test.script.window_info);
        if let Some(place) = self.place.as_ref().filter(|_| info) {
            say!("{}", place.describe());
        }
    }

    fn report_recording(&self) {
        let stats = &self.main.slot.stats;
        if let Some(t) = self.recorder.elapsed() {
            let state = if self.recorder.paused() { ", paused" } else { "" };
            say!("timer reads {:.2} s{state}", t.as_secs_f32());
        }
        say!(
            "recorded {} frames, skipped {}; capture dropped {} of {} since start",
            count(&self.recorder.written),
            count(&self.recorder.skipped),
            stats.dropped.load(Ordering::Relaxed),
            stats.frames.load(Ordering::Relaxed),
        );
    }

    fn report_end(&self) {
        let Some(test) = &self.test else {
            return;
        };
        if test.script.menu_dump {
            say!("{}", self.menu.dump().trim_end());
        }
        if test.script.record && test.rec_began.is_none() {
            say!("nothing was recorded: no picture came");
        }
        if self.settings.replay_on {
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
        if test.script.mic_meter {
            say!(
                "microphone {} at the end; loudest peak {:.4} ({:.0}% of the meter)",
                if self.mic.stream().is_some() { "open" } else { "closed" },
                test.mic_peak,
                crate::audio::meter_position(test.mic_peak) * 100.0
            );
        }
    }

    /// Save the window's contents, then close it.
    fn save_window(&self, ctx: &egui::Context) {
        let Some(path) = self.test.as_ref().map(|test| test.script.path.clone()) else {
            return;
        };
        let ctx2 = ctx.clone();
        ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::ScreenshotCallback::new(move |image| {
            let bytes: Vec<u8> = image.pixels().iter().flat_map(|c| c.to_array()).collect();
            match crate::video::write_png(&path.to_string_lossy(), image.width() as u32, image.height() as u32, &bytes)
            {
                Ok(()) => say!("saved {}", path.display()),
                Err(e) => log::error!("window grab failed: {e}"),
            }
            ctx2.send_viewport_cmd(egui::ViewportCommand::Close);
        })));
    }
}
