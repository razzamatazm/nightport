//! User settings, kept as JSON in the platform config directory.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::video::{Effect, Scaling};

/// How to read black and white levels from the capture device.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum LevelsMode {
    /// Work it out from the frames.
    #[default]
    Auto,
    /// Trust the pixel format as delivered.
    Standard,
    /// Always undo the extra range compression of decoded MJPEG.
    Expanded,
}

/// The shape the picture is shown at. Capture cards only send 16:9 frames,
/// so a wider desktop arrives squeezed and is stretched back out here.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum Aspect {
    /// As the pixels are.
    #[default]
    Source,
    /// 21:9 monitors: 3440x1440, 2560x1080 and the like.
    Ultrawide,
    /// 32:9.
    SuperUltrawide,
    Wide16x10,
    Classic4x3,
    /// Whatever shape the window is.
    Window,
}

impl Aspect {
    pub const ALL: [Aspect; 6] = [
        Aspect::Source,
        Aspect::Ultrawide,
        Aspect::SuperUltrawide,
        Aspect::Wide16x10,
        Aspect::Classic4x3,
        Aspect::Window,
    ];

    /// Width over height, for the fixed shapes.
    pub fn ratio(self) -> Option<f32> {
        match self {
            Aspect::Source | Aspect::Window => None,
            Aspect::Ultrawide => Some(43.0 / 18.0),
            Aspect::SuperUltrawide => Some(32.0 / 9.0),
            Aspect::Wide16x10 => Some(16.0 / 10.0),
            Aspect::Classic4x3 => Some(4.0 / 3.0),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Aspect::Source => "As captured",
            Aspect::Ultrawide => "Ultrawide 21:9",
            Aspect::SuperUltrawide => "Super ultrawide 32:9",
            Aspect::Wide16x10 => "16:10",
            Aspect::Classic4x3 => "4:3",
            Aspect::Window => "Stretch to window",
        }
    }
}

/// How recordings are compressed.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum Codec {
    /// H.264 where the encoder keeps up, HEVC above that.
    #[default]
    Auto,
    H264,
    Hevc,
}

impl Codec {
    pub const ALL: [Codec; 3] = [Codec::Auto, Codec::H264, Codec::Hevc];

    pub fn label(self) -> &'static str {
        match self {
            Codec::Auto => "Automatic",
            Codec::H264 => "H.264",
            Codec::Hevc => "HEVC",
        }
    }
}

/// Outline of the webcam inset.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum InsetShape {
    #[default]
    Wide,
    Square,
    Circle,
}

impl InsetShape {
    /// Width over height of the inset's box.
    pub fn aspect(self) -> f32 {
        match self {
            InsetShape::Wide => 16.0 / 9.0,
            InsetShape::Square | InsetShape::Circle => 1.0,
        }
    }
}

#[derive(Clone, PartialEq, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Capture device id. `None` picks a capture card automatically.
    pub video_device: Option<String>,
    /// Preferred mode. Zero width means "let the app choose".
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    /// Signal key (see `capture::Signal::key`). `None` picks the one that
    /// keeps the most of the picture.
    pub format: Option<String>,
    pub levels: LevelsMode,
    pub aspect: Aspect,
    /// `None` follows the capture device.
    pub audio_input: Option<String>,
    /// `None` is the system default output.
    pub audio_output: Option<String>,
    pub audio_on: bool,
    pub volume: f32,
    /// Microphone mixed into recordings. `None` is off.
    pub mic_device: Option<String>,
    pub mic_gain: f32,
    pub codec: Codec,
    pub mirror: bool,
    pub effect: Effect,
    pub scaling: Scaling,
    pub brightness: f32,
    pub contrast: f32,
    pub saturation: f32,
    pub pip_on: bool,
    pub pip_device: Option<String>,
    pub pip_mirror: bool,
    /// Inset position and width as fractions of the picture. Negative x
    /// means "not placed yet" and parks it bottom-right.
    pub pip_x: f32,
    pub pip_y: f32,
    pub pip_w: f32,
    pub pip_shape: InsetShape,
    /// Framing inside the camera's picture: magnification, and where the
    /// magnified window sits (-1..1 each way).
    pub pip_zoom: f32,
    pub pip_pan_x: f32,
    pub pip_pan_y: f32,
    pub auto_start: bool,
    /// Display that fullscreen uses, by the system's UUID for it. `None`,
    /// or a display that is not connected, is the one the window is on.
    pub fullscreen_display: Option<String>,
    /// Keep the window above other apps' windows.
    pub always_on_top: bool,
    pub show_stats: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            video_device: None,
            width: 0,
            height: 0,
            fps: 0.0,
            format: None,
            levels: LevelsMode::Auto,
            aspect: Aspect::Source,
            audio_input: None,
            audio_output: None,
            audio_on: true,
            volume: 1.0,
            mic_device: None,
            mic_gain: 1.0,
            codec: Codec::Auto,
            mirror: false,
            effect: Effect::None,
            scaling: Scaling::Smooth,
            brightness: 1.0,
            contrast: 1.0,
            saturation: 1.0,
            pip_on: false,
            pip_device: None,
            pip_mirror: true,
            pip_x: -1.0,
            pip_y: -1.0,
            pip_w: 0.22,
            pip_shape: InsetShape::Wide,
            pip_zoom: 1.0,
            pip_pan_x: 0.0,
            pip_pan_y: 0.0,
            auto_start: true,
            fullscreen_display: None,
            always_on_top: false,
            show_stats: false,
        }
    }
}

pub const APP_DIR: &str = "Genki Arcade";

/// `ARCADE_DATA_DIR` moves settings, screenshots and recordings under one
/// directory. A `--ui-shot` test run without it gets a scratch directory,
/// so tests never touch the user's own files.
pub fn data_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("ARCADE_DATA_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    std::env::args().any(|a| a == "--ui-shot").then(|| std::env::temp_dir().join("arcade-test"))
}

fn path() -> Option<PathBuf> {
    let dir = match data_dir() {
        Some(dir) => dir,
        None => dirs::config_dir()?.join(APP_DIR),
    };
    Some(dir.join("settings.json"))
}

impl Settings {
    pub fn load() -> Self {
        path()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let Some(path) = path() else {
            return;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        if let Ok(json) = serde_json::to_vec_pretty(self) {
            let _ = std::fs::write(path, json);
        }
    }
}

/// Where stills and recordings go.
pub fn pictures_dir() -> PathBuf {
    match data_dir() {
        Some(dir) => dir.join("Pictures"),
        None => dirs::picture_dir().unwrap_or_else(std::env::temp_dir).join(APP_DIR),
    }
}

pub fn movies_dir() -> PathBuf {
    match data_dir() {
        Some(dir) => dir.join("Movies"),
        None => dirs::video_dir().unwrap_or_else(std::env::temp_dir).join(APP_DIR),
    }
}

pub fn stamp() -> String {
    chrono::Local::now().format("%Y-%m-%d at %H.%M.%S").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_from_before_a_field_existed_still_loads() {
        let s: Settings = serde_json::from_str(r#"{"volume": 0.5}"#).unwrap();
        assert_eq!(s.volume, 0.5);
        assert_eq!(s.fullscreen_display, None);
        assert!(!s.always_on_top);
    }

    #[test]
    fn the_fullscreen_display_survives_a_save() {
        let s =
            Settings { fullscreen_display: Some("37D8832A-2D66-02CA-B9F7-8F30A301B230".into()), ..Settings::default() };
        let back: Settings = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
        assert_eq!(back, s);
    }
}
