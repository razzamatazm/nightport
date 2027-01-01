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
    tempfile::Builder::new().prefix(prefix).tempdir_in(settings::scratch_root()?)
}

/// The portable Windows executable carries FFmpeg inside it.
#[cfg(all(windows, feature = "embed-ffmpeg"))]
static EMBEDDED: Option<&[u8]> = Some(include_bytes!(env!("NIGHTPORT_FFMPEG")));
#[cfg(not(all(windows, feature = "embed-ffmpeg")))]
static EMBEDDED: Option<&[u8]> = None;

// Shared by all reviews in the window. The replay-save worker prepares the
// portable helper, and the directory goes away with the app, not on Esc.
pub(super) struct Helper {
    embedded: Option<&'static [u8]>,
    extracted: Mutex<Option<TempDir>>,
}

impl Default for Helper {
    fn default() -> Self {
        Self { embedded: EMBEDDED, extracted: Mutex::default() }
    }
}

impl Helper {
    #[cfg(test)]
    fn embedding(bytes: &'static [u8]) -> Self {
        Self { embedded: Some(bytes), extracted: Mutex::default() }
    }

    pub fn executable(&self) -> Result<PathBuf, String> {
        if let Some(bytes) = self.embedded {
            return self.extract(bytes).map_err(|e| format!("Could not prepare the bundled FFmpeg: {e}"));
        }
        let app = std::env::current_exe().map_err(|e| format!("Could not locate Nightport: {e}"))?;
        find_helper(&app, cfg!(feature = "bundle"), || {
            let path = std::env::var_os("PATH").unwrap_or_default();
            let dirs = std::env::split_paths(&path).collect::<Vec<_>>();
            #[cfg(target_os = "macos")]
            let dirs = dirs.into_iter().chain(["/opt/homebrew/bin".into(), "/usr/local/bin".into()]).collect();
            dirs
        })
    }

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
}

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

/// A lock with no MP4 yet may be an export about to take it. Past this
/// age it is what a crash left between the two.
const UNCLAIMED: Duration = Duration::from_secs(60);

// FFmpeg must be able to write the MP4, so lock a separate file. A crash
// releases its OS lock even if it leaves both names in the recordings folder.
fn remove_abandoned_scratch(dir: &Path) -> io::Result<()> {
    for entry in fs::read_dir(dir)?.flatten() {
        let name = entry.file_name();
        let Some(token) = name.to_str().and_then(|s| s.strip_prefix(EXPORT_PREFIX)?.strip_suffix(".lock")) else {
            continue;
        };
        if token.len() != TOKEN_LEN || !token.bytes().all(|b| b.is_ascii_alphanumeric()) {
            continue;
        }
        let marker = entry.path();
        let scratch = marker.with_extension("mp4");
        // Only a plain file is a marker of ours. A folder or a link by
        // that name says nothing about the MP4, and opening a pipe would
        // hold the export here past its quit deadline.
        let Ok(found) = marker.symlink_metadata() else { continue };
        if !found.is_file() {
            continue;
        }
        let unclaimed =
            |meta: fs::Metadata| meta.modified().is_ok_and(|at| at.elapsed().is_ok_and(|age| age > UNCLAIMED));
        // An export locks its marker before it makes the MP4. Until the
        // MP4 is there, taking the lock here could make that export fail.
        if !scratch.exists() && !unclaimed(found) {
            continue;
        }
        let Ok(lock) = File::open(&marker) else { continue };
        if lock.try_lock().is_err() {
            continue;
        }
        let orphaned = match fs::remove_file(scratch) {
            Ok(()) => true,
            // The name may have gone to a new export since the look above.
            Err(e) if e.kind() == io::ErrorKind::NotFound => lock.metadata().is_ok_and(unclaimed),
            Err(_) => false,
        };
        if orphaned {
            let _ = fs::remove_file(marker);
        }
    }
    Ok(())
}

fn export_scratch(dir: &Path) -> io::Result<(TempPath, NamedTempFile)> {
    let _ = remove_abandoned_scratch(dir);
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

    /// The whole sound track, or nothing if FFmpeg fails or `process` is
    /// stopped meanwhile.
    pub fn sound(&self, process: &Mutex<Process>) -> audio::Pcm {
        // Raw PCM has no timestamps. Pad a late first packet back to the
        // first keyframe so sample zero is the start of the picture.
        let filter = format!("aresample={}:async=1:first_pts=0", audio::PLAYBACK_RATE);
        let mut cmd = self.input(0.);
        cmd.args(["-vn", "-af", &filter, "-ac", "2", "-f", "s16le", "pipe:1"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let Ok(mut child) = cmd.spawn() else { return Vec::new() };
        let mut pipe = child.stdout.take().unwrap();
        process.lock().adopt(child);
        // A kill closes the pipe, so this read ends either way.
        let mut bytes = Vec::new();
        let read = pipe.read_to_end(&mut bytes);
        drop(pipe);
        let finished = Process::reap(process);
        if read.is_ok() && finished.is_some_and(|status| status.success()) {
            decode_stereo(&bytes)
        } else {
            Vec::new()
        }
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
        process.lock().adopt(child);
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

/// The FFmpeg a worker is reading from, where another thread can end it.
#[derive(Default)]
pub(super) struct Process {
    child: Option<Child>,
    stopped: bool,
    #[cfg(test)]
    starts: usize,
}
impl Process {
    fn adopt(&mut self, child: Child) {
        #[cfg(test)]
        {
            self.starts += 1;
        }
        self.child = Some(child);
        // A stop can race the spawn, before there was a child to kill.
        if self.stopped {
            self.kill();
        }
    }
    fn kill(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = child.kill();
        }
    }
    /// End the child, and any the worker starts after this.
    pub fn stop(&mut self) {
        self.stopped = true;
        self.kill();
    }
    /// Wait for the child to exit. It stays where `stop` can reach it,
    /// and the lock is let go between looks: a child can close its
    /// output and still never exit.
    fn reap(process: &Mutex<Self>) -> Option<std::process::ExitStatus> {
        loop {
            {
                let mut active = process.lock();
                match active.child.as_mut()?.try_wait() {
                    Ok(None) => {}
                    exited => {
                        active.child = None;
                        return exited.ok().flatten();
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(10));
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

/// A frame the screen wants next.
#[derive(Clone, Copy)]
struct Request {
    frame: u64,
    /// The user moved the playhead here. Playback reaching it is not a
    /// jump, however far a slow repaint let it run.
    jump: bool,
}

/// The newest of the queued requests, and how far ahead of the decoder it
/// may be before seeking beats reading on. Playback keeps the window a
/// slow seek widened. A jump puts it back, so a seek serves the jump.
fn newest(first: Request, queued: impl Iterator<Item = Request>, mut window: u64) -> (u64, u64) {
    let mut frame = first.frame;
    for request in std::iter::once(first).chain(queued) {
        if request.jump {
            window = SHORT_SEEK;
        }
        frame = request.frame;
    }
    (frame, window)
}

pub(super) struct Pictures {
    request: Option<Sender<Request>>,
    last_requested_frame: Option<u64>,
    ready: Arc<Mutex<Option<Result<egui::ColorImage, String>>>>,
    process: Arc<Mutex<Process>>,
    worker: Option<std::thread::JoinHandle<()>>,
}
impl Pictures {
    pub fn new(movie: Arc<Movie>, ctx: egui::Context) -> Self {
        let (request, rx) = channel::<Request>();
        let ready = Arc::new(Mutex::new(None));
        let output = ready.clone();
        let process = Arc::new(Mutex::new(Process::default()));
        let active = process.clone();
        let worker = std::thread::spawn(move || {
            let mut decoder: Option<Decoder> = None;
            let mut bytes = vec![0; movie.size[0] * movie.size[1] * 3];
            let mut pending = None;
            let mut window = SHORT_SEEK;
            while let Some(first) = pending.take().or_else(|| rx.recv().ok()) {
                if active.lock().stopped {
                    break;
                }
                let (frame, limit) = newest(first, rx.try_iter(), window);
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
    /// The newest decoded picture, once. `jump` says the user moved the
    /// playhead to `frame`, where playback only arrived at it.
    pub fn picture(&mut self, frame: u64, jump: bool) -> Option<Result<egui::ColorImage, String>> {
        if self.last_requested_frame != Some(frame) {
            let _ = self.request.as_ref()?.send(Request { frame, jump });
            self.last_requested_frame = Some(frame);
        }
        self.ready.lock().take()
    }
}
impl Drop for Pictures {
    fn drop(&mut self) {
        self.request.take();
        self.process.lock().stop();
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

    #[test]
    fn preparing_a_review_writes_only_under_the_data_dir_and_extracts_one_helper() {
        if !settings::in_test_child() {
            let root = temporary("nightport-test-").unwrap();
            let (data, elsewhere) = (root.path().join("data"), root.path().join("tmp"));
            fs::create_dir(&elsewhere).unwrap();
            settings::rerun_test_in_child(&data, Some(&elsewhere));
            assert_eq!(fs::read_dir(data).unwrap().count(), 0, "the review left files behind");
            return;
        }
        // Opening Live rewind as the app does, with a stand-in for the
        // buffer: the replay writer fills the copy and readies the helper.
        let root = settings::data_dir().unwrap();
        let recorder = Recorder::new();
        let mut rewind = Rewind { helper: Arc::new(Helper::embedding(b"first")), ..Default::default() };
        rewind
            .prepare(30., [160, 90], egui::Context::default(), |path, done| {
                recorder.write_replay(
                    path,
                    |path| fs::write(path, b"replay").map(|()| 1.).map_err(|e| e.to_string()),
                    done,
                )
            })
            .unwrap();
        let pending = rewind.pending.as_ref().expect("no review is being prepared");
        let prepared = pending.recv_timeout(Duration::from_secs(5)).expect("the review was not ready in time");
        let movie = prepared.expect("the review could not be prepared");
        assert_eq!(fs::read(movie.source()).unwrap(), b"replay");
        assert_eq!(fs::read(&movie.executable).unwrap(), b"first");
        assert_eq!(rewind.helper.executable().unwrap(), movie.executable);
        // Looked at while the review holds its files, so one written and removed again would show.
        let mut held: Vec<_> = fs::read_dir(&root).unwrap().map(|entry| entry.unwrap().path()).collect();
        held.sort();
        assert_eq!(held, [movie.executable.parent().unwrap(), movie.dir.path()]);
        assert_eq!(fs::read_dir(std::env::temp_dir()).unwrap().count(), 0, "the review wrote to the temporary folder");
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

    /// A shell script standing in for FFmpeg, once it is running. It
    /// writes its process id beside itself and then never finishes.
    #[cfg(unix)]
    struct StandIn {
        pid: String,
    }

    #[cfg(unix)]
    impl StandIn {
        /// A movie whose helper runs `first`, says it started and then
        /// stops for good, and where it will say so.
        fn movie(helper: &Helper, first: &str) -> (Movie, PathBuf) {
            use std::os::unix::fs::PermissionsExt;
            let script = format!("#!/bin/sh\n{first}echo $$ > \"$0.pid\"\nkill -STOP $$\n");
            let executable = helper.extract(script.as_bytes()).unwrap();
            fs::set_permissions(&executable, fs::Permissions::from_mode(0o700)).unwrap();
            let started = executable.with_extension("exe.pid");
            let dir = temporary("nightport-rewind-").unwrap();
            let movie = Movie { dir, executable, duration_secs: 1., fps: 30., size: [16, 16] };
            File::create_new(movie.source()).unwrap();
            (movie, started)
        }

        fn started(pid_file: &Path) -> Self {
            let start = Instant::now();
            loop {
                if let Ok(pid) = fs::read_to_string(pid_file) {
                    if !pid.trim().is_empty() {
                        return Self { pid: pid.trim().to_owned() };
                    }
                }
                assert!(start.elapsed() < Duration::from_secs(5));
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        fn signal(&self, signal: &str) -> bool {
            Command::new("kill").args([signal, &self.pid]).output().unwrap().status.success()
        }

        /// Quit, and how long the wait after stopping the recording took.
        /// Quit has to return by itself and leave no child behind.
        fn quit(&self, rewind: Rewind, limit: Duration) -> Duration {
            let (finished, exit) = channel();
            let worker = std::thread::spawn(move || {
                let mut stopped = None;
                rewind.finish(|| stopped = Some(Instant::now()), &audio::Shared::new(1.), limit);
                finished.send(stopped.unwrap().elapsed()).unwrap();
            });
            let Ok(wait) = exit.recv_timeout(Duration::from_secs(2)) else {
                self.signal("-KILL");
                panic!("quit blocked on the helper");
            };
            worker.join().unwrap();
            assert!(!self.signal("-0"), "child was not reaped");
            wait
        }
    }

    #[cfg(unix)]
    #[test]
    fn quit_ends_a_stuck_sound_decode_without_waiting_for_it() {
        // Stuck holding the pipe open, and stuck after closing it: the
        // read has ended by then, and the wait for the exit must not
        // keep quit from the child.
        for first in ["", "exec >&-\n"] {
            let helper = Arc::new(Helper::default());
            let (movie, started) = StandIn::movie(&helper, first);
            let replay = movie.dir.path().to_owned();
            let (job, sound) = SoundJob::start(Arc::new(movie));
            let rewind = Rewind { sound_jobs: vec![job], helper, ..Default::default() };
            // The export's limit is not the sound's: nothing is left to play it.
            let wait = StandIn::started(&started).quit(rewind, Duration::from_secs(60));
            assert!(wait < Duration::from_millis(500), "quit took {wait:?}");
            assert!(sound.recv().unwrap().is_empty());
            assert!(!replay.exists());
        }
    }

    #[cfg(unix)]
    #[test]
    fn quit_stops_recording_before_timing_out_a_stuck_export() {
        let root = temporary("nightport-test-").unwrap();
        let helper = Arc::new(Helper::default());
        // Write to FFmpeg's last argument, then stop indefinitely, without a grandchild.
        let (movie, started) = StandIn::movie(&helper, "for output do :; done\nprintf partial > \"$output\"\n");
        let replay = movie.dir.path().to_owned();
        let helper_dir = movie.executable.parent().unwrap().to_owned();
        let (clip, claim) = saving::movie(root.path(), "clip").unwrap();
        let (result, exported) = channel();
        let export = Export::start(move |quit| {
            result.send(movie.export(0., 1., &clip, &quit)).unwrap();
            drop(claim);
        });
        let rewind = Rewind { export: Some(export), helper, ..Default::default() };
        let child = StandIn::started(&started);
        let scratch: Vec<_> =
            fs::read_dir(root.path()).unwrap().flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
        let limit = Duration::from_millis(100);
        let wait = child.quit(rewind, limit);
        assert!(wait >= limit, "recording ran into the export wait");
        assert!(wait < limit + Duration::from_millis(500), "quit took {wait:?}");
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
        if settings::in_test_child() {
            // Exit with an unfinished MP4 and a locked marker, without running their destructors.
            std::mem::forget(export_scratch(&settings::data_dir().unwrap()).unwrap());
            return;
        }
        let dir = temporary("nightport-test-").unwrap();
        let other = dir.path().join(".nightport-export-123456789abc.mp4");
        File::create_new(&other).unwrap();
        // A crash between the lock and its MP4, and an export at that same point now.
        let [unclaimed, starting] = ["aaaaaaaaaaaa", "bbbbbbbbbbbb"].map(|token| {
            let path = dir.path().join(format!("{EXPORT_PREFIX}{token}.lock"));
            (File::create_new(&path).unwrap(), path)
        });
        unclaimed.0.set_modified(std::time::SystemTime::now() - 2 * UNCLAIMED).unwrap();
        let (live, _guard) = export_scratch(dir.path()).unwrap();
        assert!(!unclaimed.1.exists());
        settings::rerun_test_in_child(dir.path(), None);
        assert!(live.is_file());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 6);
        drop(export_scratch(dir.path()).unwrap());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 4);
        assert!(live.is_file());
        assert!(other.is_file());
        assert!(starting.1.is_file());
        assert!(!unclaimed.1.exists());
    }

    /// An MP4 with an export's name in `dir`, and where its marker would be.
    fn scratch_without_a_marker(dir: &Path, token: &str) -> (PathBuf, PathBuf) {
        let mp4 = dir.join(format!("{EXPORT_PREFIX}{token}.mp4"));
        fs::write(&mp4, b"somebody's movie").unwrap();
        (mp4.clone(), mp4.with_extension("lock"))
    }

    #[test]
    fn a_marker_that_is_not_a_plain_file_claims_no_mp4() {
        let dir = temporary("nightport-test-").unwrap();
        let (beside_folder, folder) = scratch_without_a_marker(dir.path(), "cccccccccccc");
        fs::create_dir(folder).unwrap();
        let mut kept = vec![beside_folder];
        #[cfg(unix)]
        {
            // The link's target is an old plain file nobody holds a lock
            // on: all that a real marker left by a crash would be.
            let target = dir.path().join("target");
            File::create_new(&target).unwrap().set_modified(std::time::SystemTime::now() - 2 * UNCLAIMED).unwrap();
            let (beside_link, link) = scratch_without_a_marker(dir.path(), "dddddddddddd");
            std::os::unix::fs::symlink(&target, link).unwrap();
            kept.push(beside_link);
        }
        remove_abandoned_scratch(dir.path()).unwrap();
        // Both are looked at before failing, so the message names each one lost.
        kept.retain(|mp4| !mp4.is_file());
        assert!(kept.is_empty(), "swept {kept:?}");
    }

    #[cfg(unix)]
    #[test]
    fn a_pipe_named_like_a_marker_does_not_hold_the_sweep() {
        let dir = temporary("nightport-test-").unwrap();
        let (mp4, pipe) = scratch_without_a_marker(dir.path(), "eeeeeeeeeeee");
        assert!(Command::new("mkfifo").arg(&pipe).status().unwrap().success());
        let (finished, swept) = channel();
        let swept_dir = dir.path().to_owned();
        let sweep = std::thread::spawn(move || finished.send(remove_abandoned_scratch(&swept_dir)));
        let result = swept.recv_timeout(Duration::from_secs(2));
        // A stuck reader needs a writer, but a slow sweep may never open the pipe.
        // Open both ends so we don't wait for a reader, and keep them open through join.
        let _pipe = matches!(result, Err(std::sync::mpsc::RecvTimeoutError::Timeout))
            .then(|| fs::OpenOptions::new().read(true).write(true).open(&pipe).unwrap());
        sweep.join().unwrap().unwrap();
        result.expect("the sweep waited on the pipe").unwrap();
        assert_eq!(fs::read(mp4).unwrap(), b"somebody's movie");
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
        let played = |frame| Request { frame, jump: false };
        let jumped = |frame| Request { frame, jump: true };
        assert_eq!(newest(played(2), (4..=60).step_by(2).map(played), 72), (60, 72));
        // A repaint that came late lets playback run on. That is not the user moving.
        assert_eq!(newest(played(2), [played(40), played(42)].into_iter(), 72), (42, 72));
        assert_eq!(newest(played(2), [jumped(58), played(60)].into_iter(), 72), (60, SHORT_SEEK));
        assert_eq!(newest(jumped(30), std::iter::empty(), 72), (30, SHORT_SEEK));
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
        let pcm = movie.sound(&Mutex::default());
        let tone = pcm.iter().position(|pair| pair[0].unsigned_abs() > 1000).unwrap();
        assert!(tone.abs_diff(audio::PLAYBACK_RATE / 2 + 1024) < audio::PLAYBACK_RATE / 1000, "tone at {tone}");
    }

    fn picture(frames: &mut Pictures, frame: u64) -> egui::ColorImage {
        let start = Instant::now();
        loop {
            if let Some(result) = frames.picture(frame, false) {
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
        frames.picture(12, false);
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
        assert!(movie.sound(&Mutex::default()).len() >= 24 * audio::PLAYBACK_RATE);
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
