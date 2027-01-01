//! Screenshots and recordings.

use std::fs::{self, File};
use std::io::{self, ErrorKind, Read, Write};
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
pub(super) struct MovieClaim {
    marker: PathBuf,
    owner: Option<File>,
}

const OWNER: &str = "nightport.owner";
const SIGNATURE: &[u8] = b"Nightport movie reservation\n";

impl MovieClaim {
    fn new(marker: PathBuf) -> io::Result<Self> {
        fs::create_dir(&marker)?;
        let mut claim = Self { marker, owner: None };
        #[cfg(windows)]
        hide_marker(&claim.marker)?;
        let owner = claim.owner.insert(File::create_new(claim.marker.join(OWNER))?);
        // Publish the signature only under lock. A sweep that opens the
        // file before us sees an incomplete reservation and passes it by.
        owner.lock()?;
        owner.write_all(SIGNATURE)?;
        Ok(claim)
    }
}

impl Drop for MovieClaim {
    fn drop(&mut self) {
        if let Some(owner) = self.owner.take() {
            // Unlink while still locked. Windows can defer deletion until close.
            if fs::remove_file(self.marker.join(OWNER)).is_err() {
                return;
            }
            drop(owner);
        }
        let _ = fs::remove_dir(&self.marker);
    }
}

#[cfg(windows)]
fn hide_marker(marker: &Path) -> io::Result<()> {
    use windows::core::HSTRING;
    use windows::Win32::Storage::FileSystem::{SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN};

    // SAFETY: the path is a live, nul-terminated UTF-16 string for the duration of the call.
    unsafe { SetFileAttributesW(&HSTRING::from(marker.as_os_str()), FILE_ATTRIBUTE_HIDDEN) }.map_err(io::Error::from)
}

/// Take over the marker of a save that died, if that is what this is.
/// Dropping the claim removes it, as it would for a save that finished.
fn claim_abandoned(marker: PathBuf) -> Option<MovieClaim> {
    let path = marker.join(OWNER);
    // An empty marker could belong to an older Nightport or a save just starting.
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() != SIGNATURE.len() as u64 {
        return None;
    }
    let mut options = File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::FILE_SHARE_DELETE;
        // Allow unlink, but never hold a second handle across another
        // owner's removal and reuse of the same name.
        options.share_mode(FILE_SHARE_DELETE.0);
    }
    lock_abandoned(marker, options.open(path).ok()?)
}

fn lock_abandoned(marker: PathBuf, mut owner: File) -> Option<MovieClaim> {
    owner.try_lock().ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // We may have opened the previous owner's file just before it
        // was unlinked and only acquired its lock after the name was reused.
        let held = owner.metadata().ok()?;
        let current = marker.join(OWNER).symlink_metadata().ok()?;
        if (held.dev(), held.ino()) != (current.dev(), current.ino()) {
            return None;
        }
    }
    let mut bytes = [0; SIGNATURE.len()];
    owner.read_exact(&mut bytes).ok()?;
    if bytes != SIGNATURE {
        return None;
    }
    Some(MovieClaim { marker, owner: Some(owner) })
}

fn remove_abandoned_markers(dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.to_str().is_some_and(|s| s.starts_with(".Nightport ") && s.ends_with(".mp4.lock"))
            && entry.file_type().is_ok_and(|t| t.is_dir())
        {
            let released = claim_abandoned(entry.path());
            drop(released);
        }
    }
}

fn sweep_once(dir: &Path) {
    static SWEPT: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
    let mut swept = SWEPT.lock();
    if swept.iter().any(|path| path == dir) {
        return;
    }
    // A large recordings folder must never hold up the recorder.
    let folder = dir.to_owned();
    if std::thread::Builder::new().spawn(move || remove_abandoned_markers(&folder)).is_ok() {
        swept.push(dir.to_owned());
    }
}

pub(super) fn movie(dir: &Path, stem: &str) -> io::Result<(PathBuf, MovieClaim)> {
    let output = reserve(dir, stem, "mp4", |path| {
        let marker = path.with_file_name(format!(".{}.lock", path.file_name().unwrap().to_string_lossy()));
        let claim = MovieClaim::new(marker)?;
        match path.symlink_metadata() {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(claim),
            Err(e) => Err(e),
            Ok(_) => Err(ErrorKind::AlreadyExists.into()),
        }
    })?;
    sweep_once(dir);
    Ok(output)
}

/// A movie's name, held for one save.
pub(super) struct Reserved {
    pub path: PathBuf,
    pub claim: MovieClaim,
    /// The folder the user chose, when it could not be used and the movie
    /// goes to the default one.
    pub instead_of: Option<PathBuf>,
}

pub(super) enum MovieKind {
    Recording,
    Replay,
    Clip,
}

impl MovieKind {
    fn reserve(self, dir: &Path) -> Result<(PathBuf, MovieClaim), String> {
        let (prefix, name) = match self {
            Self::Recording => ("Nightport", "Recording"),
            Self::Replay => ("Nightport Replay", "Replay"),
            Self::Clip => ("Nightport Clip", "Clip"),
        };
        movie(dir, &format!("{prefix} {}", settings::stamp())).map_err(|e| format!("{name} failed: {e}"))
    }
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

    pub(super) fn reserve_movie(&mut self, kind: MovieKind) -> Option<Reserved> {
        let dir = settings::movies_dir(self.settings.recordings_dir.as_deref());
        match kind.reserve(&dir.path) {
            Ok((path, claim)) => Some(Reserved { path, claim, instead_of: dir.unavailable }),
            Err(notice) => {
                self.notify(notice, None, true);
                None
            }
        }
    }

    pub(super) fn toggle_recording(&mut self, ctx: &egui::Context) {
        if self.recorder.elapsed().is_some() {
            self.stop_recording_with(Some(ctx.clone()));
        } else if self.recorder.busy() {
            self.notify("Still saving the last recording", None, false);
        } else if self.main_src.size().is_some() {
            let Some(Reserved { path, claim, instead_of }) = self.reserve_movie(MovieKind::Recording) else { return };
            let mut notices = Vec::new();
            if let (Some(lost), Some(dir)) = (&instead_of, path.parent()) {
                notices.push(format!(
                    "{} is not available. Recording to {}.",
                    settings::display_path(lost),
                    settings::display_path(dir)
                ));
            }
            self.rec_destination = Some((claim, instead_of));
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
        let Some(Reserved { path, claim, instead_of }) = self.reserve_movie(MovieKind::Replay) else { return };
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
    fn failed_movie_reservations_name_the_save_and_report_the_error() {
        let file = tempfile::NamedTempFile::new().unwrap();
        let dir = file.path().join("Movies");
        let error = fs::create_dir_all(&dir).unwrap_err();
        for (kind, name) in
            [(MovieKind::Recording, "Recording"), (MovieKind::Replay, "Replay"), (MovieKind::Clip, "Clip")]
        {
            let notice = kind.reserve(&dir).err().expect("a file cannot contain a folder");
            assert_eq!(notice, format!("{name} failed: {error}"));
        }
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
    fn first_save_clears_a_crashed_save_marker_but_keeps_the_movie_and_live_claims() {
        const STEM: &str = "Nightport Clip 2026-01-01 at 12.00.00";
        if settings::in_test_child() {
            let dir = settings::data_dir().unwrap();
            remove_abandoned_markers(&dir);
            let (path, claim) = movie(&dir, STEM).unwrap();
            assert_eq!(path, dir.join(format!("{STEM} (2).mp4")));
            fs::write(path, b"partial movie").unwrap();
            // Exit without running Drop. Only the OS releases this lock.
            std::mem::forget(claim);
            return;
        }

        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let live = MovieClaim::new(dir.join(format!(".{STEM}.mp4.lock"))).unwrap();
        settings::rerun_test_in_child(dir, None);
        let stale = dir.join(format!(".{STEM} (2).mp4.lock"));
        assert!(stale.is_dir());
        let (_, _claim) = movie(dir, "Nightport Replay 2026-01-01 at 12.00.00").unwrap();
        let start = Instant::now();
        while stale.exists() {
            assert!(start.elapsed() < Duration::from_secs(5), "stale claim survived first use");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(live.marker.join(OWNER).is_file());
        assert_eq!(fs::read(dir.join(format!("{STEM} (2).mp4"))).unwrap(), b"partial movie");
    }

    #[test]
    fn cleanup_leaves_unpublished_and_unrecognised_markers_alone() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        let marker = dir.join(".Nightport 2026-01-01 at 12.00.00.mp4.lock");
        fs::create_dir(&marker).unwrap();
        remove_abandoned_markers(dir);
        assert!(marker.is_dir());
        let path = marker.join(OWNER);
        let mut file = File::create_new(&path).unwrap();
        remove_abandoned_markers(dir);
        assert!(path.is_file());
        file.lock().unwrap();
        file.write_all(SIGNATURE).unwrap();
        remove_abandoned_markers(dir);
        assert!(path.is_file());
        drop(file);
        let other = dir.join(".other.mp4.lock");
        fs::create_dir(&other).unwrap();
        fs::write(other.join(OWNER), SIGNATURE).unwrap();
        fs::write(&path, [0; SIGNATURE.len()]).unwrap();
        remove_abandoned_markers(dir);
        assert!(other.join(OWNER).is_file());
        assert!(path.is_file());
    }

    #[cfg(unix)]
    #[test]
    fn delayed_cleanup_cannot_remove_a_reused_marker() {
        let root = tempfile::tempdir().unwrap();
        let marker = root.path().join(".Nightport 2026-01-01 at 12.00.00.mp4.lock");
        let first = MovieClaim::new(marker.clone()).unwrap();
        let delayed = File::open(marker.join(OWNER)).unwrap();
        drop(first);
        let _second = MovieClaim::new(marker.clone()).unwrap();
        assert!(lock_abandoned(marker.clone(), delayed).is_none());
        assert!(marker.join(OWNER).is_file());
    }

    #[cfg(windows)]
    #[test]
    fn a_save_marker_is_hidden_in_explorer() {
        use std::os::windows::fs::MetadataExt;
        use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_HIDDEN;
        let root = tempfile::tempdir().unwrap();
        let (_, claim) = movie(root.path(), "Nightport 2026-01-01 at 12.00.00").unwrap();
        assert_ne!(claim.marker.metadata().unwrap().file_attributes() & FILE_ATTRIBUTE_HIDDEN.0, 0);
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
