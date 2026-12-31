//! Headless check of the capture and GPU path against real hardware:
//! `nightport --snapshot out.png [--device NAME] [--mode 1920x1080@60] [--format yuvs] [--effect crt|sharpen]`.
//! Opens the device, measures the delivered rate, and writes one converted
//! frame as a PNG.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use eframe::egui_wgpu::wgpu;

use crate::capture::{self, Capture, CaptureState, ColorMatrix, Permission, StartRequest};
use crate::video::{self, Effect, Gpu, Levels, Look, Source};

pub fn arg(name: &str) -> Option<String> {
    let args: Vec<String> = std::env::args().collect();
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1).cloned())
}

/// The mode named by `--mode WxH@FPS` (1080p60 if absent), `--signal` and
/// `--index N`, with the frame rate to run it at.
pub fn mode_arg(dev: &capture::VideoDevice) -> Result<(capture::VideoMode, f64), String> {
    let (w, h, fps) = match arg("--mode") {
        Some(m) => {
            let (res, fps) = m.split_once('@').ok_or("mode is WxH@FPS")?;
            let (w, h) = res.split_once('x').ok_or("mode is WxH@FPS")?;
            (
                w.parse().map_err(|_| "bad width")?,
                h.parse().map_err(|_| "bad height")?,
                fps.parse().map_err(|_| "bad fps")?,
            )
        }
        None => (1920, 1080, 60.0),
    };
    let Some(index) = arg("--index").and_then(|i| i.parse::<usize>().ok()) else {
        return Ok((dev.pick_mode(w, h, fps, arg("--signal").as_deref()).ok_or("no modes")?.clone(), fps));
    };
    let mode = dev
        .modes
        .iter()
        .filter(|m| m.format_index == index)
        .max_by(|a, b| a.max_fps.total_cmp(&b.max_fps))
        .ok_or("no such format index")?
        .clone();
    let fps = mode.max_fps;
    Ok((mode, fps))
}

/// `--aspect W:H` as width over height.
fn aspect_arg() -> Option<f64> {
    let a = arg("--aspect")?;
    let (n, d) = a.split_once(':')?;
    Some(n.parse::<f64>().ok()? / d.parse::<f64>().ok()?)
}

/// `--quality compact|high`.
fn quality_arg() -> crate::settings::Quality {
    match arg("--quality").as_deref() {
        Some("compact") => crate::settings::Quality::Compact,
        Some("high") => crate::settings::Quality::High,
        _ => crate::settings::Quality::Standard,
    }
}

/// `--codec h264|hevc` overrides the automatic choice.
fn codec_arg() -> crate::settings::Codec {
    codec_named("--codec")
}

fn codec_named(flag: &str) -> crate::settings::Codec {
    match arg(flag).as_deref() {
        Some("h264") => crate::settings::Codec::H264,
        Some("hevc") => crate::settings::Codec::Hevc,
        _ => crate::settings::Codec::Auto,
    }
}

/// `--mic NAME`: open a microphone to mix in, as the app does. The first
/// half keeps the microphone open; the second goes to the recorder.
fn mic_arg(has_sound: bool) -> Result<Option<(crate::audio::Mic, crate::audio::MicSource)>, String> {
    let Some(name) = arg("--mic") else {
        return Ok(None);
    };
    let inputs = crate::audio::devices().inputs;
    let dev = inputs.iter().find(|d| d.name.to_lowercase().contains(&name.to_lowercase())).ok_or("mic not found")?;
    if !has_sound {
        return Err("the capture device has no sound to mix the microphone into".into());
    }
    println!("mixing in {}", dev.name);
    let gain = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(1.0f32.to_bits()));
    crate::audio::open_mic(&dev.id, gain).map(Some)
}

/// `--pause AT:FOR[,AT:FOR...]`: stretches to pause a test recording for,
/// in seconds from its start. One that runs past the end stops the
/// recording while paused.
fn pauses_arg() -> Vec<(f32, f32)> {
    arg("--pause").map(|list| list.split(',').filter_map(pause).collect()).unwrap_or_default()
}

/// One `AT:FOR` of `--pause`.
pub fn pause(part: &str) -> Option<(f32, f32)> {
    let (at, len) = part.split_once(':')?;
    Some((at.parse().ok()?, len.parse().ok()?))
}

/// Whether a test recording `t` seconds old should be paused.
pub fn paused_at(pauses: &[(f32, f32)], t: f32) -> bool {
    pauses.iter().any(|(at, len)| t >= *at && t < at + len)
}

/// Ask for camera access if it has never been asked, and fail without it.
pub fn camera_access() -> Result<(), String> {
    if capture::camera_permission() == Permission::NotDetermined {
        println!("requesting camera access; approve the system prompt");
        let (tx, rx) = std::sync::mpsc::channel();
        capture::request_camera(move |ok| {
            let _ = tx.send(ok);
        });
        let _ = rx.recv_timeout(Duration::from_secs(120));
    }
    if capture::camera_permission() != Permission::Granted {
        return Err("camera access not granted".into());
    }
    Ok(())
}

pub fn run(out: &str) -> Result<(), String> {
    camera_access()?;

    let devices = capture::video_devices();
    let want = arg("--device").unwrap_or_else(|| "shadowcast".into()).to_lowercase();
    let dev = devices.iter().find(|d| d.name.to_lowercase().contains(&want)).ok_or("device not found")?;
    let (mode, fps) = mode_arg(dev)?;
    println!("device {}  mode {}x{} @{:.2} {}", dev.name, mode.width, mode.height, mode.max_fps, mode.signal().label());

    let instance = wgpu::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default()))
        .map_err(|e| e.to_string())?;
    let (device, queue) =
        pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default())).map_err(|e| e.to_string())?;
    let gpu = Gpu::new(device, queue, wgpu::TextureFormat::Bgra8Unorm);
    let mut source = Source::new(gpu.clone());

    let capture = Capture::new(None, || {});
    let opened = Instant::now();
    capture.start(StartRequest { device_id: dev.id.clone(), fps: fps.min(mode.max_fps), mode, audio_device_id: None });

    let mut first = None;
    let mut last = None;
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut measure_until = None;
    loop {
        if let CaptureState::Failed(e) = capture.state() {
            return Err(e);
        }
        if let Some(frame) = capture.slot.take() {
            if first.is_none() {
                first = Some(opened.elapsed());
                measure_until = Some(Instant::now() + Duration::from_secs(2));
            }
            last = Some(frame);
        }
        if measure_until.is_some_and(|t| Instant::now() > t) || Instant::now() > deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    let frame = last.ok_or("no frames arrived")?;
    let i = &frame.info;
    println!(
        "first frame after {:.0} ms; {}x{} {:?} {:?} {} range, {}",
        first.unwrap().as_secs_f64() * 1000.0,
        i.width,
        i.height,
        i.layout,
        i.matrix,
        if i.full_range { "full" } else { "limited" },
        if i.decoded { "system-decoded" } else { "off the wire" }
    );
    println!(
        "measured {:.2} fps, {} frames, {} dropped",
        capture.slot.measured_fps(),
        capture.slot.stats.frames.load(Ordering::Relaxed),
        capture.slot.stats.dropped.load(Ordering::Relaxed)
    );

    if std::env::args().any(|a| a == "--describe") {
        println!("{}", frame.describe());
    }
    let t = Instant::now();
    let levels = match arg("--levels").as_deref() {
        Some("full") => Levels::Full,
        Some("limited") => Levels::Limited,
        Some("twice") => Levels::LimitedTwice,
        _ => crate::app::levels_for(i, crate::settings::LevelsMode::Auto),
    };
    let matrix = match arg("--matrix").as_deref() {
        Some("601") => ColorMatrix::Bt601,
        Some("709") => ColorMatrix::Bt709,
        _ => i.matrix,
    };
    println!("decoding as {matrix:?} {levels:?}");
    source.upload(&frame, matrix, levels);
    let _ = gpu.device.poll(wgpu::PollType::wait_indefinitely());
    println!("upload + convert {:.2} ms", t.elapsed().as_secs_f64() * 1000.0);

    let look = Look {
        effect: match arg("--effect").as_deref() {
            Some("crt") => Effect::Crt,
            Some("sharpen") => Effect::Sharpen,
            _ => Effect::None,
        },
        ..Look::default()
    };
    let (tx, rx) = std::sync::mpsc::channel();
    let path = out.to_string();
    let aspect = aspect_arg().map(|a| a as f32);
    video::capture_still(&gpu, &source, &look, None, aspect, move |w, h, pixels| {
        let _ = tx.send(video::write_png(&path, w, h, &pixels));
    });
    rx.recv_timeout(Duration::from_secs(10)).map_err(|_| "readback timed out".to_string())??;
    println!("wrote {out}");
    Ok(())
}

/// Stop a recording and wait for its file. One that was cut short before
/// this is an error, with the recorder's reason.
fn finish(recorder: &crate::record::Recorder) -> Result<std::path::PathBuf, String> {
    let limit = Duration::from_secs(20);
    let cut_short = || {
        let reason = recorder.take_failure()?;
        recorder.wait_until_finished(limit);
        Some(format!("recording stopped: {reason}"))
    };
    if let Some(e) = cut_short() {
        return Err(e);
    }
    let (tx, rx) = std::sync::mpsc::channel();
    recorder.stop(move |r| {
        let _ = tx.send(r);
    });
    // It may have been cut short just now, and then nothing answers.
    rx.recv_timeout(limit).map_err(|_| cut_short().unwrap_or_else(|| "finish timed out".into()))?
}

/// `nightport --audio-test [NAME]`: run the passthrough silently for a few
/// seconds and print how deep the buffer sits.
pub fn audio(name: &str) -> Result<(), String> {
    let devices = crate::audio::devices();
    let input = devices
        .inputs
        .iter()
        .find(|d| d.name.to_lowercase().contains(&name.to_lowercase()))
        .ok_or("audio input not found")?;
    let shared = crate::audio::Shared::new(0.0);
    let monitor = crate::audio::Monitor::start(Some(&input.id), None, shared.clone())?;
    println!("{} -> default output, nominal path {:.1} ms", input.name, monitor.nominal_latency_ms);
    for second in 1..=8 {
        std::thread::sleep(Duration::from_secs(1));
        println!(
            "t={second}s buffer {:.1} ms  peak {:.3}  underruns {}",
            shared.buffered_ms(),
            shared.take_peak(),
            shared.underruns.load(Ordering::Relaxed)
        );
    }
    Ok(())
}

/// `nightport --record out.mp4 [--mode WxH@FPS] [--index N] [--seconds N]`:
/// record a short clip with audio, headless.
pub fn record(out: &str) -> Result<(), String> {
    let devices = capture::video_devices();
    let dev = devices.iter().find(|d| d.name.to_lowercase().contains("shadowcast")).ok_or("device not found")?;
    let (mode, _) = mode_arg(dev)?;
    let audio = crate::audio::devices().input_of(dev).cloned();
    println!(
        "recording {}x{} @{:.0} {}  audio: {}",
        mode.width,
        mode.height,
        mode.max_fps,
        mode.signal().label(),
        audio.as_ref().map(|a| a.name.as_str()).unwrap_or("none")
    );
    let recorder = crate::record::Recorder::new();
    let capture = Capture::new(Some(recorder.clone()), || {});
    let fps = mode.max_fps;
    capture.start(StartRequest {
        device_id: dev.id.clone(),
        fps,
        mode,
        audio_device_id: audio.as_ref().map(|a| a.id.clone()),
    });
    std::thread::sleep(Duration::from_millis(1500));
    if let CaptureState::Failed(e) = capture.state() {
        return Err(e);
    }
    let _ = std::fs::remove_file(out);
    let (_mic, source) = mic_arg(audio.is_some())?.map(|(m, s)| (Some(m), Some(s))).unwrap_or((None, None));
    let display_aspect = aspect_arg();
    let codec = codec_arg();
    recorder.start(
        out.into(),
        crate::record::Options {
            with_audio: audio.is_some(),
            fps,
            mic: source,
            display_aspect,
            codec,
            quality: quality_arg(),
        },
    );
    let seconds = arg("--seconds").and_then(|s| s.parse().ok()).unwrap_or(4);
    let (pauses, began) = (pauses_arg(), Instant::now());
    while began.elapsed() < Duration::from_secs(seconds) {
        let t = began.elapsed().as_secs_f32();
        if paused_at(&pauses, t) != recorder.paused() {
            if recorder.paused() {
                recorder.resume();
                println!("resumed at {t:.2} s");
            } else {
                recorder.pause();
                println!("paused at {t:.2} s");
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    if let Some(recorded) = recorder.elapsed() {
        println!("timer reads {:.2} s{}", recorded.as_secs_f32(), if recorder.paused() { ", paused" } else { "" });
    }
    let measured = capture.slot.measured_fps();
    let path = finish(&recorder)?;
    // Counted once the file is whole: the last frames are still in the encoder at the stop.
    println!(
        "measured {measured:.2} fps; encoder took {} frames, skipped {}",
        recorder.written.load(Ordering::Relaxed),
        recorder.skipped.load(Ordering::Relaxed)
    );
    println!(
        "wrote {}  ({} frames captured, {} dropped)",
        path.display(),
        capture.slot.stats.frames.load(Ordering::Relaxed),
        capture.slot.stats.dropped.load(Ordering::Relaxed)
    );
    Ok(())
}

/// `nightport --replay out.mp4 [--mode WxH@FPS] [--seconds N] [--buffer N] [--last N[,N...]]`:
/// run the replay buffer headless for a while, then save from it.
///
/// `--buffer` is the Length setting (60), `--seconds` how long the buffer
/// runs before the save (12), and `--last` the tail to save: a number of
/// seconds, or `all` for the whole buffer, which is the default. Several
/// are saved one after another, each to `out` with the length added to its
/// name. `--with-recording PATH` also makes a normal recording around the
/// save, starting five seconds before it and ten seconds long, or
/// `--recording-seconds N`. `--pause AT:FOR` pauses that recording, timed
/// from its start, and `--recording-codec` gives it a codec the buffer does
/// not have, which should start the buffer again on the recording's encoder. `--mic`, `--aspect`,
/// `--codec` and `--quality` are as for `--record`.
pub fn replay(out: &str) -> Result<(), String> {
    use crate::record::{Options, Recorder, ReplayOptions};
    let devices = capture::video_devices();
    let dev = devices.iter().find(|d| d.name.to_lowercase().contains("shadowcast")).ok_or("device not found")?;
    let (mode, _) = mode_arg(dev)?;
    let audio = crate::audio::devices().input_of(dev).cloned();
    let number = |name: &str, default: u64| arg(name).and_then(|s| s.parse().ok()).unwrap_or(default);
    let (seconds, buffer) = (number("--seconds", 12), number("--buffer", u64::from(crate::replay::LENGTHS[2])) as u32);
    println!(
        "replay buffer of {buffer} s at {}x{} @{:.0} {}  audio: {}",
        mode.width,
        mode.height,
        mode.max_fps,
        mode.signal().label(),
        audio.as_ref().map(|a| a.name.as_str()).unwrap_or("none")
    );
    let recorder = Recorder::new();
    let capture = Capture::new(Some(recorder.clone()), || {});
    let fps = mode.max_fps;
    let (_mic, source) = mic_arg(audio.is_some())?.map(|(m, s)| (Some(m), Some(s))).unwrap_or((None, None));
    recorder.set_mic(source);
    let (display_aspect, codec, quality) = (aspect_arg(), codec_arg(), quality_arg());
    recorder.set_replay(Some(ReplayOptions {
        seconds: buffer,
        with_audio: audio.is_some(),
        fps,
        display_aspect,
        codec,
        quality,
    }));
    capture.start(StartRequest {
        device_id: dev.id.clone(),
        fps,
        mode,
        audio_device_id: audio.as_ref().map(|a| a.id.clone()),
    });

    let count = |c: &std::sync::atomic::AtomicU32| c.load(Ordering::Relaxed);
    let report = |recorder: &Recorder, t: f32| {
        let held = recorder.replay_held().unwrap_or_default();
        println!(
            "t={t:.0}s  held {:.1} s, {:.1} MB; buffered {} frames, skipped {}",
            held.seconds,
            held.bytes as f64 / 1e6,
            count(&recorder.replay_frames),
            count(&recorder.replay_skipped)
        );
        // Windows runs the buffer on an encoder of its own, which stands back for a recording.
        #[cfg(windows)]
        println!("        left to the recording {}", count(&recorder.replay_yielded));
    };
    // A normal recording around the save, to show neither costs the other a frame.
    let recording = arg("--with-recording");
    let recording_seconds = number("--recording-seconds", 10);
    let pauses = pauses_arg();
    let pause = |recorder: &Recorder, since: Instant| {
        let t = since.elapsed().as_secs_f32();
        if paused_at(&pauses, t) != recorder.paused() {
            if recorder.paused() {
                recorder.resume();
                println!("recording resumed at {t:.2} s");
            } else {
                recorder.pause();
                println!("recording paused at {t:.2} s");
            }
        }
    };
    let (began, mut reported, mut recording_began) = (Instant::now(), 0u64, None);
    while began.elapsed() < Duration::from_secs(seconds) {
        if let CaptureState::Failed(e) = capture.state() {
            return Err(e);
        }
        let t = began.elapsed().as_secs();
        if t >= reported + 10 {
            reported = t;
            report(&recorder, t as f32);
        }
        if let (Some(path), None, true) = (&recording, recording_began, t + 5 >= seconds) {
            let _ = std::fs::remove_file(path);
            let codec = if arg("--recording-codec").is_some() { codec_named("--recording-codec") } else { codec };
            let options = Options { with_audio: audio.is_some(), fps, mic: None, display_aspect, codec, quality };
            recorder.start(path.into(), options);
            recording_began = Some(Instant::now());
            println!("recording started at t={:.2} s", began.elapsed().as_secs_f32());
        }
        if let Some(since) = recording_began {
            pause(&recorder, since);
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    report(&recorder, began.elapsed().as_secs_f32());
    println!("measured {:.2} fps", capture.slot.measured_fps());

    let lasts: Vec<Option<u32>> = match arg("--last") {
        Some(list) => list.split(',').map(|n| n.parse().ok()).collect(),
        None => vec![None],
    };
    let several = lasts.len() > 1;
    for last in lasts {
        let path = match (several, last) {
            (false, _) => std::path::PathBuf::from(out),
            (true, last) => {
                let name = last.map_or("all".to_string(), |n| n.to_string());
                let out = std::path::Path::new(out);
                let stem = out.file_stem().unwrap_or_default().to_string_lossy();
                out.with_file_name(format!("{stem}-{name}.mp4"))
            }
        };
        let (tx, rx) = std::sync::mpsc::channel();
        let pressed = Instant::now();
        recorder.save_replay(last, path, move |r| {
            let _ = tx.send(r);
        })?;
        // A press while that save is writing is turned away.
        if let Err(notice) = recorder.save_replay(last, std::path::PathBuf::new(), |_| {}) {
            println!("second press: {notice}");
        }
        let (path, length) = rx.recv_timeout(Duration::from_secs(120)).map_err(|_| "save timed out".to_string())??;
        println!("saved {}: {length:.2} s, {:.2} s after the press", path.display(), pressed.elapsed().as_secs_f32());
    }
    if let Some(since) = recording_began {
        while since.elapsed() < Duration::from_secs(recording_seconds) {
            pause(&recorder, since);
            std::thread::sleep(Duration::from_millis(2));
        }
        let path = finish(&recorder)?;
        // Counted once the file is whole: the last frames are still in the encoder at the stop.
        println!("recording: encoder took {} frames, skipped {}", count(&recorder.written), count(&recorder.skipped));
        println!("wrote {}", path.display());
    }
    report(&recorder, began.elapsed().as_secs_f32());
    println!(
        "{} frames captured, {} dropped",
        capture.slot.stats.frames.load(Ordering::Relaxed),
        capture.slot.stats.dropped.load(Ordering::Relaxed)
    );
    // Turning the buffer off lets go of what it held.
    recorder.set_replay(None);
    println!("buffer off: {}", if recorder.replay_held().is_none() { "nothing held" } else { "still holding" });
    if let Some(reason) = recorder.take_replay_failure() {
        return Err(reason);
    }
    Ok(())
}
