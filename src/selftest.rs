//! Headless check of the capture and GPU path against real hardware:
//! `arcade --snapshot out.png [--device NAME] [--mode 1920x1080@60] [--format yuvs] [--effect crt|sharpen]`.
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

/// `--quality compact|high`, for `--record` and `--ui-shot`.
pub fn quality_arg() -> crate::settings::Quality {
    match arg("--quality").as_deref() {
        Some("compact") => crate::settings::Quality::Compact,
        Some("high") => crate::settings::Quality::High,
        _ => crate::settings::Quality::Standard,
    }
}

/// `--pause AT:FOR[,AT:FOR...]`: stretches to pause a test recording for,
/// in seconds from its start. One that runs past the end stops the
/// recording while paused.
pub fn pauses_arg() -> Vec<(f32, f32)> {
    let parse = |part: &str| {
        let (at, len) = part.split_once(':')?;
        Some((at.parse().ok()?, len.parse().ok()?))
    };
    arg("--pause").map(|list| list.split(',').filter_map(parse).collect()).unwrap_or_default()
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

/// `arcade --audio-test [NAME]`: run the passthrough silently for a few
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

/// `arcade --record out.mp4 [--mode WxH@FPS] [--index N] [--seconds N]`:
/// record a short clip with audio, headless.
pub fn record(out: &str) -> Result<(), String> {
    let devices = capture::video_devices();
    let dev = devices.iter().find(|d| d.name.to_lowercase().contains("shadowcast")).ok_or("device not found")?;
    let (mode, _) = mode_arg(dev)?;
    let audio = crate::audio::devices().inputs.into_iter().find(|d| d.name == dev.name);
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
    // `--mic NAME` mixes a microphone in, as the app does.
    let gain = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(1.0f32.to_bits()));
    let mic = match arg("--mic") {
        Some(name) => {
            let inputs = crate::audio::devices().inputs;
            let dev =
                inputs.iter().find(|d| d.name.to_lowercase().contains(&name.to_lowercase())).ok_or("mic not found")?;
            if audio.is_none() {
                return Err("the capture device has no sound to mix the microphone into".into());
            }
            println!("mixing in {}", dev.name);
            Some(crate::audio::open_mic(&dev.id, gain.clone())?)
        }
        None => None,
    };
    let (_mic, source) = mic.map(|(m, s)| (Some(m), Some(s))).unwrap_or((None, None));
    let display_aspect = aspect_arg();
    // `--codec h264|hevc` overrides the automatic choice.
    let codec = match arg("--codec").as_deref() {
        Some("h264") => crate::settings::Codec::H264,
        Some("hevc") => crate::settings::Codec::Hevc,
        _ => crate::settings::Codec::Auto,
    };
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
    println!(
        "measured {:.2} fps; encoder took {} frames, skipped {}",
        capture.slot.measured_fps(),
        recorder.written.load(Ordering::Relaxed),
        recorder.skipped.load(Ordering::Relaxed)
    );
    let (tx, rx) = std::sync::mpsc::channel();
    recorder.stop(move |r| {
        let _ = tx.send(r);
    });
    let path = rx.recv_timeout(Duration::from_secs(20)).map_err(|_| "finish timed out".to_string())??;
    println!(
        "wrote {}  ({} frames captured, {} dropped)",
        path.display(),
        capture.slot.stats.frames.load(Ordering::Relaxed),
        capture.slot.stats.dropped.load(Ordering::Relaxed)
    );
    Ok(())
}
