//! Screenshots and recordings.

use std::fs::{self, File};
use std::io::{self, ErrorKind};
use std::path::Path;

use super::*;

/// Try the plain timestamp first, then (2), (3), ... . The operation
/// that claims a name also decides whether it was already taken.
fn reserve<T>(
    dir: &Path,
    stem: &str,
    extension: &str,
    claim: impl Fn(&Path) -> io::Result<T>,
) -> io::Result<(PathBuf, T)> {
    fs::create_dir_all(dir)?;
    for n in 1u64.. {
        let name = if n == 1 { format!("{stem}.{extension}") } else { format!("{stem} ({n}).{extension}") };
        let path = dir.join(name);
        match claim(&path) {
            Ok(held) => return Ok((path, held)),
            Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
    unreachable!()
}

/// AVAssetWriter needs a path that does not yet exist. Claim a neighbouring
/// name until the writer is done, even if it takes a while to see a frame.
/// Only the marker belongs to this guard, never the movie.
pub(super) struct MovieClaim(PathBuf);

impl Drop for MovieClaim {
    fn drop(&mut self) {
        let _ = fs::remove_dir(&self.0);
    }
}

pub(super) fn movie(dir: &Path, stem: &str) -> io::Result<(PathBuf, MovieClaim)> {
    reserve(dir, stem, "mp4", |path| {
        let marker = path.with_file_name(format!(".{}.lock", path.file_name().unwrap().to_string_lossy()));
        fs::create_dir(&marker)?;
        let claim = MovieClaim(marker);
        match path.symlink_metadata() {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(claim),
            Err(e) => Err(e),
            Ok(_) => Err(ErrorKind::AlreadyExists.into()),
        }
    })
}

fn reserve_png(dir: &Path, stem: &str) -> io::Result<(PathBuf, File)> {
    reserve(dir, stem, "png", |path| File::create_new(path))
}

fn screenshot((path, file): (PathBuf, File), w: u32, h: u32, pixels: &[u8]) -> Result<PathBuf, String> {
    video::encode_png(file, w, h, pixels).inspect_err(|_| {
        let _ = fs::remove_file(&path);
    })?;
    Ok(path)
}

/// Open the recordings folder in the system's file manager.
pub(super) fn show_recordings(chosen: Option<&std::path::Path>) {
    let dir = settings::movies_dir(chosen).path;
    let _ = std::fs::create_dir_all(&dir);
    crate::folder::open(&dir);
}

/// What a saved replay's notification says about its length. A clip
/// starts on a keyframe, so it can be up to a second short of what was
/// asked for; shorter than that means the buffer had no more to give.
pub(super) fn replay_length_note(seconds: f64, asked: u32) -> String {
    let whole = seconds.round() as u32;
    let unit = if whole == 1 { "second" } else { "seconds" };
    if seconds + 1.5 < f64::from(asked) {
        format!("The last {whole} {unit}: all the replay buffer held.")
    } else {
        format!("The last {whole} {unit}.")
    }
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
        let stem = format!("Nightport {}", settings::stamp());
        let tx = self.events_tx.clone();
        let ctx = ctx.clone();
        let inset = (self.settings.pip_on && self.pip_src.size().is_some()).then(|| Inset {
            source: &self.pip_src,
            rect: self.pip_fractions(),
            look: self.pip_look(self.inset_spec().map_or(self.settings.pip_shape.aspect(), |s| s.aspect)),
        });
        let aspect = self.shown_aspect();
        let ok = video::capture_still(&self.gpu, &self.main_src, &self.look(), inset, aspect, move |w, h, pixels| {
            let result = reserve_png(&dir, &stem)
                .map_err(|e| e.to_string())
                .and_then(|output| screenshot(output, w, h, &pixels));
            let _ = tx.send(match result {
                Ok(path) => Event::Saved { path, instead_of },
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
            let (path, claim) = match movie(&dir, &format!("Nightport {}", settings::stamp())) {
                Ok(output) => output,
                Err(e) => {
                    self.notify(format!("Recording failed: {e}"), None, true);
                    return;
                }
            };
            let mut notices = Vec::new();
            if let Some(lost) = &unavailable {
                notices.push(format!(
                    "{} is not available. Recording to {}.",
                    settings::display_path(lost),
                    settings::display_path(&dir)
                ));
            }
            self.rec_destination = Some((claim, unavailable));
            let req = self.main_active.as_ref();
            let with_audio = req.is_some_and(|r| r.audio_device_id.is_some())
                && capture::microphone_permission() == Permission::Granted;
            let fps = req.map(|r| r.fps).unwrap_or(60.0);
            let mut problem = None;
            // The last recording may have finished since this frame began. Its
            // microphone is let go first, or this one would carry it.
            self.sync_mic();
            let mic = self.choice().mic;
            if mic.is_none() && self.settings.mic_device.is_some() {
                problem = Some("the webcam has none".to_string());
            }
            if let Some(id) = mic {
                if !with_audio {
                    problem = Some("the capture device has no sound to mix it into".to_string());
                } else {
                    problem = self.mic.record(&id).err();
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
                // Whatever `self.mic` mixes in reaches this recording as it is.
                mic: None,
                display_aspect: shown.map(f64::from),
                codec: self.settings.codec,
                quality: self.settings.quality,
            };
            self.recorder.start(path, options);
        }
    }

    /// Save the last `last` seconds of the replay buffer, or all it may
    /// hold with `None`, to the recordings folder. The B key, the keys 1
    /// to 4, the toolbar button and the File menu all come here.
    pub(super) fn save_replay(&mut self, last: Option<u32>, ctx: &egui::Context) {
        if !self.settings.replay_on {
            self.notify("Instant replay is off. Turn it on in Settings, Recording.", None, false);
            return;
        }
        // A tail longer than the buffer gives the whole buffer, and the notification says so.
        let asked = last.unwrap_or(self.settings.replay_length());
        let settings::SaveDir { path: dir, unavailable: instead_of } =
            settings::movies_dir(self.settings.recordings_dir.as_deref());
        let (path, claim) = match movie(&dir, &format!("Nightport Replay {}", settings::stamp())) {
            Ok(output) => output,
            Err(e) => {
                self.notify(format!("Replay failed: {e}"), None, true);
                return;
            }
        };
        let (tx, ctx) = (self.events_tx.clone(), ctx.clone());
        let started = self.recorder.save_replay(last, path, move |result| {
            drop(claim);
            let _ = tx.send(match result {
                Ok((path, seconds)) => Event::ReplaySaved { path, instead_of, seconds, asked },
                Err(e) => Event::Failed(format!("Replay failed: {e}")),
            });
            ctx.request_repaint();
        });
        if let Err(notice) = started {
            self.notify(notice, None, false);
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
        let destination = self.rec_destination.take();
        self.recorder.stop(move |result| {
            let instead_of = destination.and_then(|(_, unavailable)| unavailable);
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

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nightport-{name}-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn overlapping_screenshots_keep_both_pictures() {
        let dir = scratch("stills");
        let stem = "Nightport 2026-01-01 at 12.00.00";
        let first = reserve_png(&dir, stem).unwrap();
        let second = reserve_png(&dir, stem).unwrap();
        let red = [255, 0, 0, 255];
        let blue = [0, 0, 255, 255];
        let second = screenshot(second, 1, 1, &blue).unwrap();
        let first = screenshot(first, 1, 1, &red).unwrap();
        assert_eq!(first, dir.join(format!("{stem}.png")));
        assert_eq!(second, dir.join(format!("{stem} (2).png")));
        for (path, expected) in [(first, red), (second, blue)] {
            let file = std::io::BufReader::new(File::open(path).unwrap());
            let mut reader = png::Decoder::new(file).read_info().unwrap();
            let mut pixel = [0; 4];
            reader.next_frame(&mut pixel).unwrap();
            assert_eq!(pixel, expected);
        }
        let invalid = reserve_png(&dir, stem).unwrap();
        let retry = invalid.0.clone();
        assert!(screenshot(invalid, 1, 1, &[]).is_err());
        assert_eq!(reserve_png(&dir, stem).unwrap().0, retry);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn movies_hold_their_names_before_open_and_release_them_on_failure() {
        let dir = scratch("movies");
        for stem in ["Nightport 2026-01-01 at 12.00.00", "Nightport Replay 2026-01-01 at 12.00.00"] {
            let existing = dir.join(format!("{stem}.mp4"));
            fs::write(&existing, b"original").unwrap();
            let (first, claim) = movie(&dir, stem).unwrap();
            assert!(!first.exists());
            assert_eq!(first, dir.join(format!("{stem} (2).mp4")));
            let (second, _pending) = movie(&dir, stem).unwrap();
            assert_eq!(second, dir.join(format!("{stem} (3).mp4")));
            drop(claim);
            let (retry, claim) = movie(&dir, stem).unwrap();
            assert_eq!(retry, first);
            fs::write(&retry, b"saved").unwrap();
            drop(claim);
            assert_eq!(fs::read(retry).unwrap(), b"saved");
            assert_eq!(fs::read(existing).unwrap(), b"original");
        }
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 4);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_replay_notification_states_the_real_length() {
        // A clip starts on a keyframe, so up to a second short is still what was asked for.
        assert_eq!(replay_length_note(14.6, 15), "The last 15 seconds.");
        assert_eq!(replay_length_note(59.58, 60), "The last 60 seconds.");
        // The 4 key against a 60 second buffer, and any key early in a session.
        assert_eq!(replay_length_note(59.58, 120), "The last 60 seconds: all the replay buffer held.");
        assert_eq!(replay_length_note(8.2, 15), "The last 8 seconds: all the replay buffer held.");
        assert_eq!(replay_length_note(1.2, 30), "The last 1 second: all the replay buffer held.");
    }
}
