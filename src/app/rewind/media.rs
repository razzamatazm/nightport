//! A pinned replay is an ordinary Nightport movie. Decode away from both
//! capture and UI, keeping just the latest requested picture in memory.
use super::*;
use std::io::Read;
use std::process::{Child, Command, Stdio};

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
        let mut cmd = Command::new(&self.executable);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(0x08000000);
        }
        cmd.args(["-nostdin", "-v", "error", "-ss", &time.to_string(), "-i"]).arg(self.dir.path().join("buffer.mp4"));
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

    fn decoder(&self, frame: u64) -> std::io::Result<Decoder> {
        let [w, h] = self.size;
        // A variable-rate source may finish just before the last nominal frame.
        let filter = format!("tpad=stop_mode=clone:stop_duration=0.25,fps={},scale={w}:{h}:flags=bilinear", self.fps);
        let child = self
            .input(frame as f64 / self.fps)
            .args(["-an", "-vf", &filter, "-pix_fmt", "rgb24", "-f", "rawvideo", "pipe:1"])
            .stdout(Stdio::piped())
            .spawn()?;
        Ok(Decoder { child, next: frame })
    }
}

struct Decoder {
    child: Child,
    next: u64,
}
impl Drop for Decoder {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(super) struct Pictures {
    request: Sender<u64>,
    last: Option<u64>,
    ready: Arc<Mutex<Option<Result<egui::ColorImage, String>>>>,
    worker: Option<std::thread::JoinHandle<()>>,
}
impl Pictures {
    pub fn new(movie: Arc<Movie>, ctx: egui::Context) -> Self {
        let (request, rx) = channel::<u64>();
        let ready = Arc::new(Mutex::new(None));
        let output = ready.clone();
        let worker = std::thread::spawn(move || {
            let mut decoder: Option<Decoder> = None;
            let mut bytes = vec![0; movie.size[0] * movie.size[1] * 3];
            while let Ok(first) = rx.recv() {
                let frame = rx.try_iter().last().unwrap_or(first);
                if frame == u64::MAX {
                    break;
                }
                let mut read = || -> std::io::Result<_> {
                    if decoder.as_ref().is_none_or(|d| frame < d.next || frame > d.next + 12) {
                        decoder = None;
                        decoder = Some(movie.decoder(frame)?);
                    }
                    let d = decoder.as_mut().unwrap();
                    while d.next <= frame {
                        d.child.stdout.as_mut().unwrap().read_exact(&mut bytes)?;
                        d.next += 1;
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
        Self { request, last: None, ready, worker: Some(worker) }
    }
    pub fn picture(&mut self, frame: u64) -> Option<Result<egui::ColorImage, String>> {
        if self.last != Some(frame) {
            let _ = self.request.send(frame);
            self.last = Some(frame);
        }
        self.ready.lock().take()
    }
}
impl Drop for Pictures {
    fn drop(&mut self) {
        let _ = self.request.send(u64::MAX);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "needs local FFmpeg with libx264 and ffprobe"]
    fn seek_decode_and_export_with_sound() {
        let dir = tempfile::tempdir().unwrap();
        let movie = Arc::new(Movie {
            executable: std::env::var_os("NIGHTPORT_TEST_FFMPEG")
                .map(PathBuf::from)
                .unwrap_or_else(|| executable(&dir).unwrap()),
            dir,
            seconds: 24.,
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
                "testsrc2=size=160x90:rate=30",
                "-f",
                "lavfi",
                "-i",
                "anullsrc=r=48000:cl=stereo",
                "-t",
                "24",
                "-c:v",
                "libx264",
                "-c:a",
                "aac"
            ])
            .arg(&source)
            .status()
            .unwrap()
            .success());
        assert!(movie.sound().len() >= 24 * 48000 * 4);
        let mut frames = Pictures::new(movie.clone(), egui::Context::default());
        for frame in [0, 1, 530, 27, 719] {
            let start = Instant::now();
            loop {
                if let Some(result) = frames.picture(frame) {
                    assert_eq!(result.unwrap().resolution(), movie.size);
                    break;
                }
                assert!(start.elapsed() < Duration::from_secs(10));
                std::thread::sleep(Duration::from_millis(5));
            }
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
