#![cfg_attr(all(windows, feature = "bundle"), windows_subsystem = "windows")]

mod app;
mod audio;
mod capture;
// The Mac's shared encoder. Windows has its own under `record/windows`.
#[cfg(target_os = "macos")]
mod encoder;
mod folder;
mod inset;
mod latency;
mod power;
mod record;
mod replay;
mod selftest;
mod settings;
mod shortcuts;
mod updates;
mod video;

use eframe::egui_wgpu::{self, wgpu};

fn list() {
    println!("camera permission: {:?}", capture::camera_permission());
    println!("microphone permission: {:?}", capture::microphone_permission());
    for d in capture::video_devices() {
        println!("\n{}  [{}]", d.name, d.id);
        for (w, h) in d.resolutions() {
            let mut line = format!("  {w}x{h}:");
            for m in d.modes.iter().filter(|m| m.width == w && m.height == h) {
                line += &format!(" {:.2}fps/{}({})", m.max_fps, m.fourcc.friendly(), m.fourcc.as_string());
            }
            println!("{line}");
        }
    }
    let audio = audio::devices();
    println!("\naudio inputs:");
    for a in &audio.inputs {
        println!("  {}  [{}]", a.name, a.id);
    }
    println!("\naudio outputs:");
    for a in &audio.outputs {
        println!("  {}  [{}]", a.name, a.id);
    }
}

fn main() -> eframe::Result {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();
    if std::env::args().any(|a| a == "--list") {
        list();
        return Ok(());
    }
    let args: Vec<String> = std::env::args().collect();
    if let Some(i) = args.iter().position(|a| a == "--formats") {
        capture::dump_formats(args.get(i + 1).map(String::as_str).unwrap_or("shadowcast"));
        return Ok(());
    }
    if let Some(i) = args.iter().position(|a| a == "--record") {
        let Some(out) = args.get(i + 1).cloned() else {
            eprintln!("--record needs a path to write to");
            std::process::exit(2);
        };
        if let Err(e) = selftest::record(&out) {
            eprintln!("record failed: {e}");
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(i) = args.iter().position(|a| a == "--replay") {
        let Some(out) = args.get(i + 1).cloned() else {
            eprintln!("--replay needs a path to write to");
            std::process::exit(2);
        };
        if let Err(e) = selftest::replay(&out) {
            eprintln!("replay failed: {e}");
            std::process::exit(1);
        }
        return Ok(());
    }
    if let Some(i) = args.iter().position(|a| a == "--audio-test") {
        if let Err(e) = selftest::audio(args.get(i + 1).map(String::as_str).unwrap_or("shadowcast")) {
            eprintln!("audio test failed: {e}");
            std::process::exit(1);
        }
        return Ok(());
    }
    if args.iter().any(|a| a == "--latency") {
        std::process::exit(latency::run());
    }
    if let Some(i) = args.iter().position(|a| a == "--snapshot") {
        let Some(out) = args.get(i + 1).cloned() else {
            eprintln!("--snapshot needs a path to write to");
            std::process::exit(2);
        };
        if let Err(e) = selftest::run(&out) {
            eprintln!("snapshot failed: {e}");
            std::process::exit(1);
        }
        return Ok(());
    }

    let script = app::Script::parse(&args[1..], settings::Settings::load).unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(2);
    });

    #[cfg_attr(not(windows), allow(unused_mut))]
    let mut options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Nightport")
            .with_inner_size([1280.0, 720.0])
            .with_min_inner_size([640.0, 360.0]),
        renderer: eframe::Renderer::Wgpu,
        wgpu_options: egui_wgpu::WgpuConfiguration {
            // Frames are shown as they arrive rather than held for the next
            // display refresh, with at most one queued.
            surface: egui_wgpu::SurfaceConfig {
                present_mode: wgpu::PresentMode::AutoNoVsync,
                desired_maximum_frame_latency: Some(1),
            },
            ..Default::default()
        },
        ..Default::default()
    };
    #[cfg(windows)]
    if let Ok(icon) = eframe::icon_data::from_png_bytes(include_bytes!("../assets/icon.png")) {
        options.viewport.icon = Some(std::sync::Arc::new(icon));
    }
    // On the Mac the icon comes from the app bundle. Given no icon, eframe
    // puts its own in the Dock over the bundle's; an empty one it leaves alone.
    #[cfg(target_os = "macos")]
    {
        options.viewport.icon = Some(std::sync::Arc::new(eframe::egui::IconData::default()));
    }
    eframe::run_native("Nightport", options, Box::new(|cc| Ok(Box::new(app::App::new(cc, script)))))
}
