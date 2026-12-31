//! A pinned replay is an ordinary Nightport movie. Decode away from both
//! capture and UI, keeping just the latest requested picture in memory.
use super::*;
use std::io::Read;
use std::process::{Child, ChildStdout, Command, Stdio};

pub(super) struct Movie {
    pub dir: tempfile::TempDir,
    pub seconds: f64,
    pub fps: f64,
    pub size: [usize; 2],
    pub executable: PathBuf,
}

// The portable Windows download stays one file. Its private
// replay directory outlives every decoder and any pending clip export.
#[cfg(all(windows, feature = "bundle", feature = "updates"))]
pub(super) fn executable(dir: &tempfile::TempDir) -> Result<PathBuf, String> {
    let path = dir.path().join("ffmpeg.exe");
    std::fs::write(&path, include_bytes!(env!("NIGHTPORT_FFMPEG")))
        .map_err(|e| format!("Could not prepare the bundled FFmpeg: {e}"))?;
    Ok(path)
}

#[cfg(not(all(windows, feature = "bundle", feature = "updates")))]
pub(super) fn executable(_: &tempfile::TempDir) -> Result<PathBuf, String> {
    let mut dirs: Vec<_> = std::env::var_os("PATH").map(|v| std::env::split_paths(&v).collect()).unwrap_or_default();
    if let Ok(app) = std::env::current_exe() {
        if let Some(parent) = app.parent() {
            dirs.insert(0, parent.to_owned());
        }
    }
    #[cfg(target_os = "macos")]
    dirs.extend([PathBuf::from("/opt/homebrew/bin"), PathBuf::from("/usr/local/bin")]);
    dirs.into_iter()
        .filter(|p| p.is_absolute())
        .map(|p| p.join(if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" }))
        .find(|p| p.is_file())
        .ok_or_else(|| "Live rewind needs FFmpeg. Build the bundle or install FFmpeg on PATH.".into())
}

impl Movie {
    fn input(&self, time: f64) -> Command {
        self.input_with_options(time, &[])
    }

    fn input_with_options(&self, time: f64, options: &[&str]) -> Command {
        let mut cmd = Command::new(&self.executable);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        cmd.args(options)
            .args(["-nostdin", "-v", "error", "-ss", &time.to_string(), "-i"])
            .arg(self.dir.path().join("buffer.mp4"));
        cmd
    }

    pub fn export(&self, from: f64, to: f64, path: &std::path::Path) -> Result<(), String> {
        // Decode across the initial GOP so In need not fall on a keyframe.
        // Keep failed or interrupted encodes out of the finished clips.
        let scratch = tempfile::Builder::new()
            .prefix(".nightport-")
            .suffix(".mp4")
            .tempfile_in(path.parent().ok_or("Missing output folder")?)
            .map_err(|e| e.to_string())?
            .into_temp_path();
        let result = self
            .input(from)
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
            .arg(&scratch)
            .output()
            .map_err(|e| e.to_string())?;
        if result.status.success() {
            scratch.persist_noclobber(path).map_err(|e| e.to_string())
        } else {
            Err(String::from_utf8_lossy(&result.stderr).lines().next().unwrap_or("Clip export failed").to_owned())
        }
    }

    pub fn sound(&self) -> Vec<u8> {
        self.input(0.)
            .args(["-vn", "-ac", "2", "-ar", "48000", "-f", "s16le", "pipe:1"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| o.stdout)
            .unwrap_or_default()
    }

    fn decoder(&self, frame: u64, process: &Arc<Mutex<Process>>) -> std::io::Result<Decoder> {
        let [w, h] = self.size;
        // Keep the preceding keyframe even for a seek beyond the picture track.
        // Let fps trim the preroll *after* tpad has cloned the last picture.
        let filter = format!("tpad=stop_mode=clone:stop=-1,fps={}:start_time=0,scale={w}:{h}:flags=bilinear", self.fps);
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
    last: Option<u64>,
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
        Self { request: Some(request), last: None, ready, process, worker: Some(worker) }
    }
    pub fn picture(&mut self, frame: u64) -> Option<Result<egui::ColorImage, String>> {
        if self.last != Some(frame) {
            let _ = self.request.as_ref()?.send(frame);
            self.last = Some(frame);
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
    fn coalesced_playback_keeps_the_longer_window_but_a_jump_does_not() {
        assert_eq!(target(0, (2..=60).step_by(2), 72), (60, 72));
        assert_eq!(target(0, [2, 58, 60].into_iter(), 72), (60, SHORT_SEEK));
    }

    fn generated_movie(video: u32, seconds: u32) -> Arc<Movie> {
        let dir = tempfile::tempdir().unwrap();
        let movie = Arc::new(Movie {
            executable: std::env::var_os("NIGHTPORT_TEST_FFMPEG")
                .map(PathBuf::from)
                .unwrap_or_else(|| executable(&dir).unwrap()),
            dir,
            seconds: f64::from(seconds),
            fps: 30.,
            size: [160, 90],
        });
        let source = movie.dir.path().join("buffer.mp4");
        assert!(Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                &format!("testsrc2=size=160x90:rate=30:duration={video}"),
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=48000:cl=stereo",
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
        assert!(movie.sound().len() >= 24 * 48000 * 4);
        let mut frames = Pictures::new(movie.clone(), egui::Context::default());
        for frame in [0, 1, 530, 27, 719] {
            let before = frames.process.lock().starts;
            assert_eq!(picture(&mut frames, frame).resolution(), movie.size);
            assert!(frames.process.lock().starts <= before + 1);
        }
        let clip = movie.dir.path().join("clip.mp4");
        movie.export(2.4, 21.7, &clip).unwrap();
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
