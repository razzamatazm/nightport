//! A pinned replay is an ordinary Nightport movie. Decode away from both
//! capture and UI, keeping just the latest requested picture in memory.
use super::*;
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;
use std::process::{Child, ChildStdout, Command, Stdio};
use tempfile::{NamedTempFile, TempDir, TempPath};

pub(super) const SOURCE: &str = "buffer.mp4";

pub(super) struct Movie {
    pub dir: TempDir,
    pub duration_secs: f64,
    pub fps: f64,
    pub size: [usize; 2],
    pub executable: PathBuf,
}

pub(super) fn temporary(prefix: &str) -> io::Result<TempDir> {
    let root = settings::data_dir().unwrap_or_else(std::env::temp_dir);
    fs::create_dir_all(&root)?;
    tempfile::Builder::new().prefix(prefix).tempdir_in(root)
}

// Shared by all reviews in the window. The replay-save worker prepares the
// portable helper, and the directory goes away with the app, not on Esc.
#[derive(Default)]
pub(super) struct Helper {
    #[cfg(any(test, all(windows, feature = "embed-ffmpeg")))]
    extracted: Mutex<Option<TempDir>>,
}

impl Helper {
    #[cfg(all(windows, feature = "embed-ffmpeg"))]
    pub fn executable(&self) -> Result<PathBuf, String> {
        self.extract(include_bytes!(env!("NIGHTPORT_FFMPEG")))
            .map_err(|e| format!("Could not prepare the bundled FFmpeg: {e}"))
    }

    #[cfg(any(test, all(windows, feature = "embed-ffmpeg")))]
    fn extract(&self, bytes: &[u8]) -> io::Result<PathBuf> {
        let mut extracted = self.extracted.lock();
        if let Some(dir) = extracted.as_ref() {
            return Ok(dir.path().join("ffmpeg.exe"));
        }
        let dir = temporary("nightport-ffmpeg-")?;
        let path = dir.path().join("ffmpeg.exe");
        fs::write(&path, bytes)?;
        *extracted = Some(dir);
        Ok(path)
    }

    #[cfg(not(all(windows, feature = "embed-ffmpeg")))]
    pub fn executable(&self) -> Result<PathBuf, String> {
        let app = std::env::current_exe().map_err(|e| format!("Could not locate Nightport: {e}"))?;
        find_helper(&app, cfg!(feature = "bundle"), || {
            let path = std::env::var_os("PATH").unwrap_or_default();
            let dirs = std::env::split_paths(&path).collect::<Vec<_>>();
            #[cfg(target_os = "macos")]
            let dirs = dirs.into_iter().chain(["/opt/homebrew/bin".into(), "/usr/local/bin".into()]).collect();
            dirs
        })
    }
}

#[cfg(any(test, not(all(windows, feature = "embed-ffmpeg"))))]
fn find_helper(app: &Path, bundled: bool, search: impl FnOnce() -> Vec<PathBuf>) -> Result<PathBuf, String> {
    let name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
    let sibling = app.with_file_name(name);
    if sibling.is_file() {
        return Ok(sibling);
    }
    if bundled {
        return Err("The bundled FFmpeg helper is missing. Reinstall Nightport to use Live rewind.".into());
    }
    search()
        .into_iter()
        .filter(|p| p.is_absolute())
        .map(|p| p.join(name))
        .find(|p| p.is_file())
        .ok_or_else(|| "Live rewind needs FFmpeg. Build the bundle or install FFmpeg on PATH.".into())
}

const EXPORT_PREFIX: &str = ".nightport-export-";
const TOKEN_LEN: usize = 12;

// FFmpeg must be able to write the MP4, so lock a separate file. A crash
// releases its OS lock even if it leaves both names in the recordings folder.
fn remove_abandoned(dir: &Path) -> io::Result<()> {
    for entry in fs::read_dir(dir)?.flatten() {
        let name = entry.file_name();
        let Some(token) = name.to_str().and_then(|s| s.strip_prefix(EXPORT_PREFIX)?.strip_suffix(".mp4")) else {
            continue;
        };
        if token.len() != TOKEN_LEN || !token.bytes().all(|b| b.is_ascii_alphanumeric()) {
            continue;
        }
        let path = entry.path();
        let marker = path.with_extension("lock");
        if !marker.symlink_metadata().is_ok_and(|m| m.is_file()) {
            continue;
        }
        let Ok(lock) = File::open(&marker) else { continue };
        if lock.try_lock().is_ok() && fs::remove_file(path).is_ok() {
            let _ = fs::remove_file(marker);
        }
    }
    Ok(())
}

fn export_scratch(dir: &Path) -> io::Result<(TempPath, NamedTempFile)> {
    let _ = remove_abandoned(dir);
    let lock = tempfile::Builder::new().prefix(EXPORT_PREFIX).rand_bytes(TOKEN_LEN).suffix(".lock").tempfile_in(dir)?;
    lock.as_file().try_lock()?;
    let path = lock.path().with_extension("mp4");
    // Publish the scratch name only after taking the lock. Ordinary file
    // creation gives the clip the recording's mode, including the user's umask.
    File::create_new(&path)?;
    Ok((TempPath::try_from_path(path)?, lock))
}

impl Movie {
    pub fn source(&self) -> PathBuf {
        self.dir.path().join(SOURCE)
    }

    fn input(&self, time: f64) -> Command {
        self.input_with_options(time, &[])
    }

    fn input_with_options(&self, time: f64, options: &[&str]) -> Command {
        let mut cmd = Command::new(&self.executable);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            use windows::Win32::System::Threading::CREATE_NO_WINDOW;
            cmd.creation_flags(CREATE_NO_WINDOW.0);
        }
        cmd.args(options).args(["-nostdin", "-v", "error", "-ss", &time.to_string(), "-i"]).arg(self.source());
        cmd
    }

    pub fn export(&self, from: f64, to: f64, path: &Path, quit: &Receiver<Instant>) -> Result<(), String> {
        // Decode across the initial GOP so In need not fall on a keyframe.
        // Keep failed or interrupted encodes out of the finished clips.
        let (scratch, _lock) =
            export_scratch(path.parent().ok_or("Missing output folder")?).map_err(|e| e.to_string())?;
        let mut cmd = self.input(from);
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .args([
                "-y",
                "-t",
                &(to - from).to_string(),
                "-map",
                "0:v:0",
                "-map",
                "0:a:0?",
                "-c:v",
                "libx264",
                "-preset",
                "veryfast",
                "-crf",
                "18",
                "-c:a",
                "aac",
                "-b:a",
                "192k",
                "-movflags",
                "+faststart",
            ])
            .arg(&scratch);
        let result = run_export(&mut cmd, quit).map_err(|e| e.to_string())?;
        if result.status.success() {
            scratch.persist_noclobber(path).map_err(|e| e.to_string())
        } else {
            Err(String::from_utf8_lossy(&result.stderr).lines().next().unwrap_or("Clip export failed").to_owned())
        }
    }

    pub fn sound(&self) -> audio::Pcm {
        // Raw PCM has no timestamps. Pad a late first packet back to the
        // first keyframe so sample zero is the start of the picture.
        let filter = format!("aresample={}:async=1:first_pts=0", audio::PLAYBACK_RATE);
        self.input(0.)
            .args(["-vn", "-af", &filter, "-ac", "2", "-f", "s16le", "pipe:1"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| decode_stereo(&o.stdout))
            .unwrap_or_default()
    }

    fn decoder(&self, frame: u64, process: &Arc<Mutex<Process>>) -> std::io::Result<Decoder> {
        let [w, h] = self.size;
        // Keep the preceding keyframe even for a seek beyond the picture track.
        // Let fps trim the preroll *after* tpad has cloned the last picture.
        // Match convert.wgsl's left-sited chroma and interpolate it for every RGB pixel.
        let filter = format!(
            "tpad=stop_mode=clone:stop=-1,fps={}:start_time=0,scale={w}:{h}:flags=bilinear+full_chroma_int:in_h_chr_pos=0",
            self.fps
        );
        let mut child = self
            .input_with_options(frame as f64 / self.fps, &["-noaccurate_seek"])
            .args(["-an", "-vf", &filter, "-pix_fmt", "rgb24", "-f", "rawvideo", "pipe:1"])
            .stdout(Stdio::piped())
            .spawn()?;
        let pipe = child.stdout.take().unwrap();
        let mut active = process.lock();
        #[cfg(test)]
        {
            active.starts += 1;
        }
        active.child = Some(child);
        // Closing review can race the spawn, before drop has a child to kill.
        if active.stopped {
            active.kill();
        }
        Ok(Decoder { process: process.clone(), pipe, next: frame })
    }
}

fn decode_stereo(bytes: &[u8]) -> audio::Pcm {
    bytes.chunks_exact(4).map(|s| [i16::from_le_bytes([s[0], s[1]]), i16::from_le_bytes([s[2], s[3]])]).collect()
}

// There is no time limit during normal use. On quit the UI sends an
// absolute deadline, even if the worker has not yet spawned the child.
fn run_export(cmd: &mut Command, quit: &Receiver<Instant>) -> std::io::Result<std::process::Output> {
    use std::sync::mpsc::RecvTimeoutError;

    let mut child = cmd.spawn()?;
    let mut pipe = child.stderr.take().unwrap();
    // Drain errors while waiting so a full pipe cannot stall FFmpeg.
    let errors = std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = pipe.by_ref().take(4096).read_to_end(&mut bytes);
        let _ = std::io::copy(&mut pipe, &mut std::io::sink());
        bytes
    });
    let mut deadline: Option<Instant> = None;
    let poll = Duration::from_millis(20);
    let result = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) => {}
            Err(e) => break Err(e),
        }
        if let Some(end) = deadline {
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "Clip export timed out"));
            }
            std::thread::sleep(left.min(poll));
        } else {
            match quit.recv_timeout(poll) {
                Ok(end) => deadline = Some(end),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => deadline = Some(Instant::now()),
            }
        }
    };
    let status = result.inspect_err(|_| {
        let _ = child.kill();
        let _ = child.wait();
    })?;
    let stderr = errors.join().unwrap_or_default();
    Ok(std::process::Output { status, stdout: Vec::new(), stderr })
}

#[derive(Default)]
struct Process {
    child: Option<Child>,
    stopped: bool,
    #[cfg(test)]
    starts: usize,
}
impl Process {
    fn kill(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
        }
    }
}

struct Decoder {
    process: Arc<Mutex<Process>>,
    pipe: ChildStdout,
    next: u64,
}
impl Drop for Decoder {
    fn drop(&mut self) {
        let mut child = self.process.lock().child.take().unwrap();
        let _ = child.kill();
        let _ = child.wait();
    }
}

const SHORT_SEEK: u64 = 12;

// A batch of small playback steps can span more than a short seek. Look for
// actual jumps before coalescing, so a slow read alone cannot trigger a seek.
fn target(mut frame: u64, requests: impl Iterator<Item = u64>, mut window: u64) -> (u64, u64) {
    for request in requests {
        if request.abs_diff(frame) > SHORT_SEEK {
            window = SHORT_SEEK;
        }
        frame = request;
    }
    (frame, window)
}

pub(super) struct Pictures {
    request: Option<Sender<u64>>,
    last_requested_frame: Option<u64>,
    ready: Arc<Mutex<Option<Result<egui::ColorImage, String>>>>,
    process: Arc<Mutex<Process>>,
    worker: Option<std::thread::JoinHandle<()>>,
}
impl Pictures {
    pub fn new(movie: Arc<Movie>, ctx: egui::Context) -> Self {
        let (request, rx) = channel::<u64>();
        let ready = Arc::new(Mutex::new(None));
        let output = ready.clone();
        let process = Arc::new(Mutex::new(Process::default()));
        let active = process.clone();
        let worker = std::thread::spawn(move || {
            let mut decoder: Option<Decoder> = None;
            let mut bytes = vec![0; movie.size[0] * movie.size[1] * 3];
            let mut pending = None;
            let mut previous = 0;
            let mut window = SHORT_SEEK;
            while let Some(first) = pending.take().or_else(|| rx.recv().ok()) {
                if active.lock().stopped {
                    break;
                }
                let (frame, limit) = target(previous, std::iter::once(first).chain(rx.try_iter()), window);
                previous = frame;
                let mut read = || -> std::io::Result<_> {
                    let seek = decoder.as_ref().is_none_or(|d| frame < d.next || frame > d.next + limit);
                    let start = Instant::now();
                    if seek {
                        decoder = None;
                        decoder = Some(movie.decoder(frame, &active)?);
                    }
                    let d = decoder.as_mut().unwrap();
                    while d.next <= frame {
                        d.pipe.read_exact(&mut bytes)?;
                        d.next += 1;
                        // Show progress and reconsider a moving target while catching up.
                        if d.next <= frame && d.next.is_multiple_of(4) {
                            pending = rx.try_recv().ok();
                            if pending.is_some() {
                                break;
                            }
                        }
                    }
                    if seek {
                        // At 2× the playhead moved during the seek. Give the new
                        // decoder a GOP of headroom beyond that initial lag.
                        let lag = 2. * start.elapsed().as_secs_f64();
                        window = ((movie.fps * (1. + lag)).ceil() as u64).max(SHORT_SEEK);
                    }
                    Ok(egui::ColorImage::from_rgb(movie.size, &bytes))
                };
                let image = read().map_err(|e| format!("Replay decode failed: {e}"));
                if image.is_err() {
                    decoder = None;
                }
                *output.lock() = Some(image);
                ctx.request_repaint();
            }
        });
        Self { request: Some(request), last_requested_frame: None, ready, process, worker: Some(worker) }
    }
    pub fn picture(&mut self, frame: u64) -> Option<Result<egui::ColorImage, String>> {
        if self.last_requested_frame != Some(frame) {
            let _ = self.request.as_ref()?.send(frame);
            self.last_requested_frame = Some(frame);
        }
        self.ready.lock().take()
    }
}
impl Drop for Pictures {
    fn drop(&mut self) {
        self.request.take();
        {
            let mut process = self.process.lock();
            process.stopped = true;
            process.kill();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_helper_is_required_even_when_path_has_ffmpeg() {
        let dir = temporary("nightport-layout-").unwrap();
        let app = dir.path().join("Nightport");
        let bin = dir.path().join("bin");
        fs::create_dir(&bin).unwrap();
        let name = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };
        let other = bin.join(name);
        File::create_new(&other).unwrap();
        let missing = find_helper(&app, true, || panic!("searched PATH")).unwrap_err();
        assert!(missing.contains("bundled FFmpeg helper is missing"));
        assert_eq!(find_helper(&app, false, || vec![bin]).unwrap(), other);
        let bundled = dir.path().join(name);
        File::create_new(&bundled).unwrap();
        assert_eq!(find_helper(&app, true, || panic!("searched PATH")).unwrap(), bundled);
    }

    // Give the test its own data directory without changing the other tests'
    // environment. Process exit also lets us exercise release of a crashed export's lock.
    fn run_in_child(data: &Path) {
        let status = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", std::thread::current().name().unwrap(), "--test-threads=4"])
            .env("NIGHTPORT_TEST_REWIND_CHILD", "1")
            .env("NIGHTPORT_DATA_DIR", data)
            .status()
            .unwrap();
        assert!(status.success());
    }

    #[test]
    fn opening_rewind_keeps_the_copy_and_one_helper_in_the_data_dir() {
        if std::env::var_os("NIGHTPORT_TEST_REWIND_CHILD").is_none() {
            let root = temporary("nightport-test-").unwrap();
            let data = root.path().join("data");
            run_in_child(&data);
            assert_eq!(fs::read_dir(data).unwrap().count(), 0);
            return;
        }
        let root = settings::data_dir().unwrap();
        let helper = Helper::default();
        let dir = temporary("nightport-rewind-").unwrap();
        let executable = helper.extract(b"first").unwrap();
        let movie = Movie { dir, duration_secs: 1., fps: 30., size: [160, 90], executable };
        File::create_new(movie.source()).unwrap();
        assert!(movie.source().starts_with(&root));
        assert!(movie.executable.starts_with(&root));
        assert_eq!(helper.extract(b"second").unwrap(), movie.executable);
        assert_eq!(fs::read(&movie.executable).unwrap(), b"first");
    }

    #[test]
    fn quitting_during_replay_preparation_waits_for_the_temporary_copy() {
        let recorder = Recorder::new();
        let dir = temporary("nightport-rewind-").unwrap();
        let replay = dir.path().to_owned();
        let (movie, pending) = channel();
        let rewind = Rewind { pending: Some(pending), ..Default::default() };
        let helper = rewind.helper.clone();
        let (entered, callback) = channel();
        let (release, resume) = channel();
        recorder
            .write_replay(
                replay.join(SOURCE),
                |path| {
                    fs::write(path, b"replay").unwrap();
                    Ok(1.)
                },
                move |result| {
                    let executable = helper.extract(b"test helper").unwrap();
                    entered.send(executable.parent().unwrap().to_owned()).unwrap();
                    resume.recv_timeout(Duration::from_secs(5)).unwrap();
                    let _ = movie.send(result.map(|(_, seconds)| {
                        Arc::new(Movie { dir, duration_secs: seconds, fps: 30., size: [16, 16], executable })
                    }));
                },
            )
            .unwrap();

        // Quit disconnects the receiver while the callback still owns both directories.
        let helper_dir = callback.recv_timeout(Duration::from_secs(5)).unwrap();
        rewind.finish(|| {}, &audio::Shared::new(1.), Duration::from_secs(2));
        let busy = recorder.replay_saving();
        release.send(()).unwrap();
        recorder.wait_until_finished(Duration::from_secs(2));
        assert!(busy, "quit can return with the callback still holding the replay");
        assert!(!recorder.replay_saving());
        assert!(!replay.exists());
        assert!(!helper_dir.exists());
    }

    #[cfg(unix)]
    #[test]
    fn quit_stops_recording_before_timing_out_a_stuck_export() {
        use std::os::unix::fs::PermissionsExt;

        let root = temporary("nightport-test-").unwrap();
        let dir = temporary("nightport-rewind-").unwrap();
        let replay = dir.path().to_owned();
        let helper = Arc::new(Helper::default());
        // Write to FFmpeg's last argument, then stop indefinitely, without a grandchild.
        let executable = helper
            .extract(
                br#"#!/bin/sh
for output do :; done
printf partial > "$output"
echo $$ > "$0.pid"
kill -STOP $$
"#,
            )
            .unwrap();
        let helper_dir = executable.parent().unwrap().to_owned();
        let pid_file = executable.with_extension("exe.pid");
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
        let movie = Movie { dir, executable, duration_secs: 1., fps: 30., size: [16, 16] };
        File::create_new(movie.source()).unwrap();
        let (clip, claim) = saving::movie(root.path(), "clip").unwrap();
        let (result, exported) = channel();
        let export = Export::start(move |quit| {
            result.send(movie.export(0., 1., &clip, &quit)).unwrap();
            drop(claim);
        });
        let rewind = Rewind { export: Some(export), helper, ..Default::default() };
        let start = Instant::now();
        let pid = loop {
            if let Ok(pid) = fs::read_to_string(&pid_file) {
                if !pid.trim().is_empty() {
                    break pid.trim().to_owned();
                }
            }
            assert!(start.elapsed() < Duration::from_secs(5));
            std::thread::sleep(Duration::from_millis(5));
        };
        let signal = |sig: &str| Command::new("kill").args([sig, &pid]).output().unwrap().status.success();
        let scratch: Vec<_> =
            fs::read_dir(root.path()).unwrap().flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
        let limit = Duration::from_millis(100);
        let (finished, exit) = channel();
        let worker = std::thread::spawn(move || {
            let mut stopped = None;
            rewind.finish(|| stopped = Some(Instant::now()), &audio::Shared::new(1.), limit);
            finished.send(stopped.unwrap().elapsed()).unwrap();
        });
        let Ok(wait) = exit.recv_timeout(Duration::from_secs(2)) else {
            signal("-KILL");
            panic!("quit blocked on the export");
        };
        worker.join().unwrap();
        assert!(wait >= limit, "recording ran into the export wait");
        assert!(wait < limit + Duration::from_millis(500), "quit took {wait:?}");
        assert!(!signal("-0"), "child was not reaped");
        assert_eq!(exported.recv().unwrap().unwrap_err(), "Clip export timed out");
        assert_eq!(scratch.len(), 2);
        assert!(scratch.contains(&scratch[0].with_extension("lock")));
        assert!(scratch.contains(&scratch[0].with_extension("mp4")));
        assert!(root.path().read_dir().unwrap().next().is_none(), "clip, scratch or lock survived");
        assert!(!replay.exists());
        assert!(!helper_dir.exists());
    }

    #[test]
    fn a_new_export_removes_only_abandoned_scratch_files() {
        if std::env::var_os("NIGHTPORT_TEST_REWIND_CHILD").is_some() {
            // Exit with an unfinished MP4 and a locked marker, without running their destructors.
            std::mem::forget(export_scratch(&settings::data_dir().unwrap()).unwrap());
            return;
        }
        let dir = temporary("nightport-test-").unwrap();
        let other = dir.path().join(".nightport-export-123456789abc.mp4");
        File::create_new(&other).unwrap();
        let (live, _guard) = export_scratch(dir.path()).unwrap();
        run_in_child(dir.path());
        assert!(live.is_file());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 5);
        drop(export_scratch(dir.path()).unwrap());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 3);
        assert!(live.is_file());
        assert!(other.is_file());
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "needs local FFmpeg with libx264"]
    fn clip_mode_matches_an_avassetwriter_recording() {
        use std::os::unix::fs::PermissionsExt;
        let movie = generated_movie(1, 1);
        let recording = movie.dir.path().join("recording.mp4");
        crate::replay::write_test_recording(&movie.source(), &recording);
        let clip = movie.dir.path().join("clip.mp4");
        let (_quit, rx) = channel();
        movie.export(0., 0.8, &clip, &rx).unwrap();
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        eprintln!("recording {:04o}, clip {:04o}", mode(&recording), mode(&clip));
        assert_eq!(mode(&clip), mode(&recording));
    }

    #[test]
    fn coalesced_playback_keeps_the_longer_window_but_a_jump_does_not() {
        assert_eq!(target(0, (2..=60).step_by(2), 72), (60, 72));
        assert_eq!(target(0, [2, 58, 60].into_iter(), 72), (60, SHORT_SEEK));
    }

    fn generated_movie(video: u32, seconds: u32) -> Arc<Movie> {
        with_sound(video, seconds, "0", "anullsrc=r=48000:cl=stereo")
    }

    fn with_sound(video: u32, seconds: u32, delay: &str, audio: &str) -> Arc<Movie> {
        let dir = temporary("nightport-rewind-").unwrap();
        let movie = Arc::new(Movie {
            executable: std::env::var_os("NIGHTPORT_TEST_FFMPEG").map_or_else(|| "ffmpeg".into(), PathBuf::from),
            dir,
            duration_secs: f64::from(seconds),
            fps: 30.,
            size: [160, 90],
        });
        let source = movie.source();
        assert!(Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                &format!("testsrc2=size=160x90:rate=30:duration={video}"),
                "-itsoffset",
                delay,
                "-f",
                "lavfi",
                "-i",
                audio,
                "-t",
                &seconds.to_string(),
                "-threads",
                "2",
                "-c:v",
                "libx264",
                "-c:a",
                "aac"
            ])
            .arg(&source)
            .status()
            .unwrap()
            .success());
        movie
    }

    #[test]
    fn one_second_of_stereo_pcm_has_one_frame_per_sample_pair() {
        let pcm = decode_stereo(&[0, 128, 255, 127].repeat(48_000));
        assert_eq!(pcm.len(), audio::PLAYBACK_RATE);
        assert!(pcm.iter().all(|&pair| pair == [i16::MIN, i16::MAX]));
    }

    #[test]
    #[ignore = "needs local FFmpeg with libx264 and AAC"]
    fn preview_keeps_the_gap_before_the_first_audio_packet() {
        // Leave 500 ms before the first AAC packet, plus 1024 frames of
        // encoder delay before the tone. Allow for MP4 timestamp rounding.
        let movie = with_sound(2, 2, "0.521333333", "sine=frequency=1000:sample_rate=48000:duration=1.024");
        let pcm = movie.sound();
        let tone = pcm.iter().position(|pair| pair[0].unsigned_abs() > 1000).unwrap();
        assert!(tone.abs_diff(audio::PLAYBACK_RATE / 2 + 1024) < audio::PLAYBACK_RATE / 1000, "tone at {tone}");
    }

    fn picture(frames: &mut Pictures, frame: u64) -> egui::ColorImage {
        let start = Instant::now();
        loop {
            if let Some(result) = frames.picture(frame) {
                return result.unwrap();
            }
            assert!(start.elapsed() < Duration::from_secs(10));
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    #[test]
    #[ignore = "needs local FFmpeg with libx264"]
    fn holds_the_last_picture_through_the_audio_tail_and_on_seek() {
        let movie = generated_movie(1, 3);
        let mut frames = Pictures::new(movie, egui::Context::default());
        let first = picture(&mut frames, 0);
        for i in 1..29 {
            picture(&mut frames, i);
        }
        let last = picture(&mut frames, 29);
        assert!(first.pixels() != last.pixels());
        for i in 30..90 {
            assert!(picture(&mut frames, i).pixels() == last.pixels(), "frame {i}");
        }
        picture(&mut frames, 0);
        assert!(picture(&mut frames, 89).pixels() == last.pixels());
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "needs local FFmpeg with libx264"]
    fn leaving_review_interrupts_a_blocked_read_and_reaps_ffmpeg() {
        let mut frames = Pictures::new(generated_movie(2, 2), egui::Context::default());
        picture(&mut frames, 0);
        let pid = frames.process.lock().child.as_ref().unwrap().id().to_string();
        let signal = |sig: &str| Command::new("kill").args([sig, &pid]).output().unwrap().status.success();
        // Stop FFmpeg so the pipe cannot finish a read by itself.
        assert!(signal("-STOP"));
        frames.picture(12);
        std::thread::sleep(Duration::from_millis(30));
        assert!(frames.ready.lock().is_none());
        let (tx, rx) = channel();
        std::thread::spawn(move || {
            drop(frames);
            let _ = tx.send(());
        });
        if rx.recv_timeout(Duration::from_millis(250)).is_err() {
            signal("-KILL");
            panic!("leaving review blocked on FFmpeg");
        }
        assert!(!signal("-0"));
    }

    #[test]
    #[ignore = "needs local FFmpeg with libx264 and ffprobe"]
    fn seek_decode_and_export_with_sound() {
        let movie = generated_movie(24, 24);
        assert!(movie.sound().len() >= 24 * audio::PLAYBACK_RATE);
        let mut frames = Pictures::new(movie.clone(), egui::Context::default());
        for frame in [0, 1, 530, 27, 719] {
            let before = frames.process.lock().starts;
            assert_eq!(picture(&mut frames, frame).resolution(), movie.size);
            assert!(frames.process.lock().starts <= before + 1);
        }
        let clip = movie.dir.path().join("clip.mp4");
        let (_quit, rx) = channel();
        movie.export(2.4, 21.7, &clip, &rx).unwrap();
        let report = Command::new("ffprobe")
            .args(["-v", "error", "-show_entries", "stream=codec_type,duration", "-of", "json"])
            .arg(clip)
            .output()
            .unwrap();
        let json: serde_json::Value = serde_json::from_slice(&report.stdout).unwrap();
        let streams = json["streams"].as_array().unwrap();
        assert_eq!(streams.len(), 2);
        assert_eq!(streams[0]["codec_type"], "video");
        assert_eq!(streams[1]["codec_type"], "audio");
        for s in streams {
            assert!((s["duration"].as_str().unwrap().parse::<f64>().unwrap() - 19.3).abs() < 1. / 30.);
        }
    }
}
