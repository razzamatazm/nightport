//! Screenshots and recordings.

use super::*;

/// Open the recordings folder in Finder.
pub(super) fn show_recordings(chosen: Option<&std::path::Path>) {
    let dir = settings::movies_dir(chosen).path;
    let _ = std::fs::create_dir_all(&dir);
    let _ = std::process::Command::new("open").arg(dir).spawn();
}

impl App {
    /// Open the system chooser for one of the save folders. The answer
    /// comes back as an event, so nothing waits on the panel.
    pub(super) fn choose_folder(&self, which: Folder, ctx: &egui::Context) {
        let (message, shown) = match which {
            Folder::Recordings => {
                ("Choose where recordings are saved", settings::movies_dir(self.settings.recordings_dir.as_deref()))
            }
            Folder::Screenshots => {
                ("Choose where screenshots are saved", settings::pictures_dir(self.settings.screenshots_dir.as_deref()))
            }
        };
        let (tx, ctx) = (self.events_tx.clone(), ctx.clone());
        crate::folder::choose(message, &shown.path, move |path| {
            let _ = tx.send(Event::FolderChosen(which, path));
            ctx.request_repaint();
        });
    }

    /// Shape the picture is being shown at, when that is not the shape of
    /// its pixels.
    pub(super) fn shown_aspect(&self) -> Option<f32> {
        let picture = self.video_rect;
        if self.settings.aspect == Aspect::Source || !picture.is_positive() {
            return None;
        }
        // The named shapes are exact; the on-screen box is rounded to pixels.
        Some(self.settings.aspect.ratio().unwrap_or(picture.width() / picture.height()))
    }

    pub(super) fn take_screenshot(&mut self, ctx: &egui::Context) {
        let settings::SaveDir { path: dir, unavailable: instead_of } =
            settings::pictures_dir(self.settings.screenshots_dir.as_deref());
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
                .and_then(|_| video::write_png(&path.to_string_lossy(), w, h, &pixels));
            let _ = tx.send(match result {
                Ok(()) => Event::Saved { path, instead_of },
                Err(e) => Event::Failed(format!("Screenshot failed: {e}")),
            });
            ctx.request_repaint();
        });
        if !ok {
            self.notify("No picture to capture yet", None, true);
        }
    }

    pub(super) fn toggle_recording(&mut self, ctx: &egui::Context) {
        if self.recorder.elapsed().is_some() {
            self.stop_recording_with(Some(ctx.clone()));
        } else if self.recorder.busy() {
            self.notify("Still saving the last recording", None, false);
        } else if self.main_src.size().is_some() {
            let settings::SaveDir { path: dir, unavailable } =
                settings::movies_dir(self.settings.recordings_dir.as_deref());
            let _ = std::fs::create_dir_all(&dir);
            let mut notices = Vec::new();
            if let Some(lost) = &unavailable {
                notices.push(format!(
                    "{} is not available. Recording to {}.",
                    settings::display_path(lost),
                    settings::display_path(&dir)
                ));
            }
            self.rec_instead_of = unavailable;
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
                            // Replaces the one the settings panel's meter may have open.
                            self.mic = Some(mic);
                            self.mic_for = Some(id);
                            self.mic_error = None;
                            self.rec_has_mic = true;
                            source = Some(s);
                        }
                        Err(e) => problem = Some(e),
                    }
                }
            }
            if let Some(e) = problem {
                notices.push(format!("Recording without the microphone: {e}"));
            }
            if !notices.is_empty() {
                self.notify(notices.join("\n"), None, true);
            }
            let shown = self.shown_aspect();
            self.rec_aspect = shown.or_else(|| self.main_src.size().map(|(w, h)| w as f32 / h as f32));
            let options = record::Options {
                with_audio,
                fps,
                mic: source,
                display_aspect: shown.map(f64::from),
                codec: self.settings.codec,
                quality: self.settings.quality,
            };
            self.recorder.start(dir.join(format!("Genki Arcade {}.mp4", settings::stamp())), options);
        }
    }

    /// Pause the recording, or carry on with it. Only the file waits: the
    /// picture and the sound stay live.
    pub(super) fn toggle_pause(&mut self) {
        if self.recorder.elapsed().is_none() {
            return;
        }
        if self.recorder.paused() {
            self.recorder.resume();
        } else {
            self.recorder.pause();
        }
    }

    pub(super) fn stop_recording(&mut self) {
        self.stop_recording_with(None);
    }

    pub(super) fn stop_recording_with(&mut self, ctx: Option<egui::Context>) {
        if self.recorder.elapsed().is_none() {
            return;
        }
        let tx = self.events_tx.clone();
        let instead_of = self.rec_instead_of.take();
        self.recorder.stop(move |result| {
            let _ = tx.send(match result {
                Ok(path) => Event::Saved { path, instead_of },
                Err(e) => Event::Failed(format!("Recording failed: {e}")),
            });
            if let Some(ctx) = ctx {
                ctx.request_repaint();
            }
        });
    }
}
