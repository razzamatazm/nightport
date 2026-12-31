//! User settings, kept as JSON in the platform config directory.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::shortcuts::Shortcuts;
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

/// How many bits a recording spends on the picture.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default, Serialize, Deserialize)]
pub enum Quality {
    /// Smaller files.
    Compact,
    #[default]
    Standard,
    /// Larger files that hold up better in fast scenes.
    High,
}

impl Quality {
    pub const ALL: [Quality; 3] = [Quality::Compact, Quality::Standard, Quality::High];

    pub fn label(self) -> &'static str {
        match self {
            Quality::Compact => "Compact",
            Quality::Standard => "Standard",
            Quality::High => "High",
        }
    }

    /// Video bitrate against Standard's.
    pub fn scale(self) -> f64 {
        match self {
            Quality::Compact => 0.6,
            Quality::Standard => 1.0,
            Quality::High => 1.5,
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

/// `Settings::mic_device` for the microphone of whichever camera the inset uses.
pub const WEBCAM_MIC: &str = "webcam";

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
    /// Microphone mixed into recordings. `None` is off, `WEBCAM_MIC` the inset camera's own.
    pub mic_device: Option<String>,
    pub mic_gain: f32,
    /// Off mutes the microphone and leaves its level where it was.
    pub mic_on: bool,
    pub codec: Codec,
    pub quality: Quality,
    /// Instant replay: keep the last `replay_seconds` of the session
    /// encoded in memory, ready to save.
    pub replay_on: bool,
    /// One of `replay::LENGTHS`. See `replay_length`.
    pub replay_seconds: u32,
    /// Folders chosen for recordings and screenshots. `None` is
    /// "Nightport" in the Movies or Pictures folder.
    pub recordings_dir: Option<PathBuf>,
    pub screenshots_dir: Option<PathBuf>,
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
    /// The keyboard shortcuts the user changed.
    pub shortcuts: Shortcuts,
    /// Look for a newer version once a day. Off until the user turns it on.
    pub update_auto: bool,
    /// The user has said whether they want that check, so the app stops asking.
    pub update_asked: bool,
    /// When the last daily check was made, in seconds since 1970, and the
    /// newer version found, if any. Windows only: Sparkle keeps its own.
    pub update_checked: u64,
    pub update_found: Option<String>,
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
            mic_on: true,
            codec: Codec::Auto,
            quality: Quality::Standard,
            replay_on: false,
            replay_seconds: 60,
            recordings_dir: None,
            screenshots_dir: None,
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
            shortcuts: Shortcuts::default(),
            update_auto: false,
            update_asked: false,
            update_checked: 0,
            update_found: None,
        }
    }
}

pub const APP_DIR: &str = "Nightport";

/// The app's name before it was Nightport. Settings saved under it are taken
/// over; recordings and screenshots stay in the folders they were saved to.
const OLD_APP_DIR: &str = "Genki Arcade";

/// `NIGHTPORT_DATA_DIR` moves settings, screenshots and recordings under one
/// directory. A `--ui-shot` test run without it gets a scratch directory,
/// so tests never touch the user's own files.
pub fn data_dir() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("NIGHTPORT_DATA_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    std::env::args().any(|a| a == "--ui-shot").then(|| std::env::temp_dir().join("nightport-test"))
}

/// Where working files go: under the test directory in a test run, in the
/// system's temporary folder otherwise. Made if it is not there.
pub fn scratch_root() -> std::io::Result<PathBuf> {
    let root = data_dir().unwrap_or_else(std::env::temp_dir);
    std::fs::create_dir_all(&root)?;
    Ok(root)
}

/// Run the calling test again in a process of its own, with `data` as its
/// data directory. The test tells which side it is on with `in_test_child`.
/// A child can be left to exit with locks held and destructors not run, and
/// its data directory does not change the other tests' environment. With
/// `temp`, the child's system temporary folder is there too, so the caller
/// can see what was written outside the data directory.
#[cfg(test)]
pub fn rerun_test_in_child(data: &std::path::Path, temp: Option<&std::path::Path>) {
    let mut child = std::process::Command::new(std::env::current_exe().unwrap());
    for name in ["TMPDIR", "TMP", "TEMP"] {
        if let Some(temp) = temp {
            child.env(name, temp);
        }
    }
    let status = child
        .args(["--exact", std::thread::current().name().unwrap(), "--test-threads=4"])
        .env(TEST_CHILD, "1")
        .env("NIGHTPORT_DATA_DIR", data)
        .status()
        .unwrap();
    assert!(status.success());
}

#[cfg(test)]
const TEST_CHILD: &str = "NIGHTPORT_TEST_CHILD";

#[cfg(test)]
pub fn in_test_child() -> bool {
    std::env::var_os(TEST_CHILD).is_some()
}

fn path() -> Option<PathBuf> {
    let dir = match data_dir() {
        Some(dir) => dir,
        None => dirs::config_dir()?.join(APP_DIR),
    };
    Some(dir.join("settings.json"))
}

impl Settings {
    /// The replay buffer's length: `replay_seconds`, or the nearest length
    /// on offer when a settings file holds something else.
    pub fn replay_length(&self) -> u32 {
        let lengths = crate::replay::LENGTHS;
        lengths.into_iter().min_by_key(|l| l.abs_diff(self.replay_seconds)).unwrap_or(lengths[2])
    }

    /// Whether to ask about the daily check for updates: once, and never
    /// someone who has already turned it on.
    pub fn ask_about_updates(&self) -> bool {
        !self.update_asked && !self.update_auto
    }

    /// Take the user's answer, from the question or from Settings.
    pub fn answer_updates(&mut self, auto: bool) {
        self.update_auto = auto;
        self.update_asked = true;
    }

    pub fn load() -> Self {
        // A test run never sees the user's own settings, old or new.
        let old = match data_dir() {
            Some(_) => None,
            None => dirs::config_dir().map(|dir| dir.join(OLD_APP_DIR).join("settings.json")),
        };
        path().map(|path| Self::read(&path, old.as_deref())).unwrap_or_default()
    }

    /// The settings in `path`, or in `old` while `path` does not exist yet.
    fn read(path: &Path, old: Option<&Path>) -> Self {
        let from = if path.exists() { Some(path) } else { old };
        from.and_then(|p| std::fs::read(p).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// Set the setting saved as `name`. `value` is written as in the settings
    /// file, or as plain text without quotes, and a name from a list may
    /// start with a small letter (`h264`). Any setting that is saved can be
    /// set, with no code of its own.
    pub fn set(&mut self, name: &str, value: &str) -> Result<(), String> {
        let saved = serde_json::to_value(&*self).map_err(|e| e.to_string())?;
        if saved.get(name).is_none() {
            return Err(format!("no setting is called {name}"));
        }
        let with = |value: serde_json::Value| {
            let mut all = saved.clone();
            all[name] = value;
            serde_json::from_value::<Self>(all).map_err(|e| e.to_string())
        };
        let mut letters = value.chars();
        let capital: String = letters.next().into_iter().flat_map(char::to_uppercase).chain(letters).collect();
        let text = || with(value.into()).or_else(|refused| with(capital.into()).map_err(|_| refused));
        // Text such as a device's id can read as a number too, so what is
        // refused as one is tried as the other.
        let new = match serde_json::from_str(value) {
            Ok(json) => with(json).or_else(|refused| text().map_err(|_| refused))?,
            Err(_) => text()?,
        };
        if new.shortcuts != self.shortcuts {
            new.shortcuts.check()?;
        }
        *self = new;
        Ok(())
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

/// The folder a save goes to.
#[derive(Debug, PartialEq)]
pub struct SaveDir {
    pub path: PathBuf,
    /// The folder chosen in Settings, when it could not be used and the
    /// default stands in for it.
    pub unavailable: Option<PathBuf>,
}

/// The order every save follows: a test run's directory, then the folder
/// chosen in Settings if it can be used, then the default.
fn resolve(test: Option<PathBuf>, chosen: Option<&Path>, default: PathBuf, usable: impl Fn(&Path) -> bool) -> SaveDir {
    if let Some(path) = test {
        return SaveDir { path, unavailable: None };
    }
    match chosen {
        Some(dir) if usable(dir) => SaveDir { path: dir.to_path_buf(), unavailable: None },
        Some(dir) => SaveDir { path: default, unavailable: Some(dir.to_path_buf()) },
        None => SaveDir { path: default, unavailable: None },
    }
}

/// True if files can be created in `dir` right now. A folder on a drive
/// that was unplugged is missing; one on a read-only volume is there but
/// refuses the file.
fn writable(dir: &Path) -> bool {
    if !dir.is_dir() {
        return false;
    }
    let probe = dir.join(format!(".nightport-{}", std::process::id()));
    let made = std::fs::File::create(&probe).is_ok();
    let _ = std::fs::remove_file(&probe);
    made
}

/// Resolve a save folder: `sub` under a test run's directory, else
/// `chosen`, else the app's folder inside `system`.
///
/// A test run ignores `chosen`, so it never writes to a folder the user
/// picked. `--use-folders` is the one exception, for testing the folder
/// settings themselves against paths given on the command line; the test
/// directory then stands in for the default.
fn save_dir(sub: &str, chosen: Option<&Path>, system: Option<PathBuf>) -> SaveDir {
    let test = data_dir().map(|dir| dir.join(sub));
    let default = || system.unwrap_or_else(std::env::temp_dir).join(APP_DIR);
    match test {
        Some(dir) if std::env::args().any(|a| a == "--use-folders") => resolve(None, chosen, dir, writable),
        Some(dir) => resolve(Some(dir), chosen, PathBuf::new(), writable),
        None => resolve(None, chosen, default(), writable),
    }
}

/// Where screenshots go. `chosen` is the folder from Settings.
pub fn pictures_dir(chosen: Option<&Path>) -> SaveDir {
    save_dir("Pictures", chosen, dirs::picture_dir())
}

/// Where recordings go. `chosen` is the folder from Settings.
pub fn movies_dir(chosen: Option<&Path>) -> SaveDir {
    save_dir("Movies", chosen, dirs::video_dir())
}

/// A path as shown to the user, with the home folder written as `~`.
pub fn display_path(path: &Path) -> String {
    match dirs::home_dir().and_then(|home| path.strip_prefix(home).ok().map(Path::to_path_buf)) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display()),
        None => path.display().to_string(),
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
        // Instant replay is off until asked for, and a minute long.
        assert!(!s.replay_on);
        // So is anything that goes out to the network.
        assert!(!s.update_auto);
        assert_eq!(s.replay_length(), 60);
    }

    #[test]
    fn the_daily_check_is_asked_about_once() {
        assert!(Settings::default().ask_about_updates());
        for auto in [true, false] {
            let mut s = Settings::default();
            s.answer_updates(auto);
            let mut back: Settings = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
            assert_eq!((back.update_auto, back.ask_about_updates()), (auto, false));
            // Turning it off later is an answer too.
            back.answer_updates(false);
            assert!(!back.ask_about_updates());
        }
        // Version 1.0.0 had the check but not the question.
        let from_1_0_0 = |json: &str| serde_json::from_str::<Settings>(json).unwrap().ask_about_updates();
        assert!(!from_1_0_0(r#"{"update_auto": true}"#));
        assert!(from_1_0_0(r#"{"update_auto": false}"#));
    }

    #[test]
    fn settings_from_the_old_name_are_taken_over_once() {
        let dir = std::env::temp_dir().join(format!("nightport-settings-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (new, old) = (dir.join("new.json"), dir.join("old.json"));
        assert_eq!(Settings::read(&new, Some(&old)), Settings::default());
        std::fs::write(&old, r#"{"volume": 0.25}"#).unwrap();
        assert_eq!(Settings::read(&new, Some(&old)).volume, 0.25);
        // Once there are settings under the new name, the old ones are left alone.
        std::fs::write(&new, r#"{"volume": 0.75}"#).unwrap();
        assert_eq!(Settings::read(&new, Some(&old)).volume, 0.75);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_replay_length_is_one_of_those_on_offer() {
        let length = |replay_seconds| Settings { replay_seconds, ..Settings::default() }.replay_length();
        assert_eq!([15, 30, 60, 120].map(length), [15, 30, 60, 120]);
        assert_eq!([0, 20, 45, 100, 9000].map(length), [15, 15, 30, 120, 120]);
    }

    #[test]
    fn the_fullscreen_display_survives_a_save() {
        let s =
            Settings { fullscreen_display: Some("37D8832A-2D66-02CA-B9F7-8F30A301B230".into()), ..Settings::default() };
        let back: Settings = serde_json::from_slice(&serde_json::to_vec(&s).unwrap()).unwrap();
        assert_eq!(back, s);
    }

    #[test]
    fn save_folders_resolve_in_order() {
        let (test, chosen, default) = (PathBuf::from("/test/Movies"), Path::new("/chosen"), PathBuf::from("/default"));
        let dir = |path: &str, unavailable: Option<&str>| SaveDir {
            path: path.into(),
            unavailable: unavailable.map(PathBuf::from),
        };
        // A test run's directory beats everything, usable folder or not.
        assert_eq!(resolve(Some(test.clone()), Some(chosen), default.clone(), |_| true), dir("/test/Movies", None));
        assert_eq!(resolve(Some(test.clone()), Some(chosen), default.clone(), |_| false), dir("/test/Movies", None));
        assert_eq!(resolve(Some(test), None, default.clone(), |_| true), dir("/test/Movies", None));
        // Then the chosen folder, while it can be written to.
        assert_eq!(resolve(None, Some(chosen), default.clone(), |_| true), dir("/chosen", None));
        // A chosen folder that cannot be used falls back, and says which folder it was.
        assert_eq!(resolve(None, Some(chosen), default.clone(), |_| false), dir("/default", Some("/chosen")));
        // With nothing chosen the default is used and never probed.
        assert_eq!(resolve(None, None, default, |_| panic!("probed")), dir("/default", None));
    }

    #[test]
    fn a_missing_or_read_only_folder_is_not_writable() {
        let dir = std::env::temp_dir().join(format!("nightport-writable-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!writable(&dir));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(writable(&dir));
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "the probe file is removed");
        // A file is not a folder.
        let file = dir.join("file");
        std::fs::write(&file, b"").unwrap();
        assert!(!writable(&file));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn settings_from_before_the_new_fields_still_load() {
        let old: Settings = serde_json::from_str(r#"{"volume": 0.5, "codec": "Hevc"}"#).unwrap();
        assert_eq!(old.volume, 0.5);
        assert_eq!(old.codec, Codec::Hevc);
        assert_eq!(old.quality, Quality::Standard);
        assert_eq!((old.recordings_dir, old.screenshots_dir), (None, None));
    }

    fn with(sets: &[(&str, &str)]) -> Result<Settings, String> {
        let mut s = Settings::default();
        sets.iter().try_for_each(|(name, value)| s.set(name, value)).map(|()| s)
    }

    #[test]
    fn any_setting_is_set_by_the_name_it_is_saved_under() {
        let s = with(&[
            ("codec", "H264"),
            ("replay_seconds", "30"),
            ("replay_on", "true"),
            ("mic_gain", "0.5"),
            ("fps", "120"),
            ("recordings_dir", "/tmp/My clips"),
            ("shortcuts", r#"{"record": ["F9", "Shift+J"]}"#),
        ])
        .unwrap();
        let shortcuts = serde_json::from_str(r#"{"record": ["F9", "Shift+J"]}"#).unwrap();
        let expected = Settings {
            codec: Codec::H264,
            replay_seconds: 30,
            replay_on: true,
            mic_gain: 0.5,
            fps: 120.0,
            recordings_dir: Some("/tmp/My clips".into()),
            shortcuts,
            ..Settings::default()
        };
        assert_eq!(s, expected);
    }

    #[test]
    fn a_name_from_a_list_may_start_with_a_small_letter() {
        let s = with(&[("codec", "h264"), ("aspect", "ultrawide"), ("effect", "none")]).unwrap();
        assert_eq!((s.codec, s.aspect, s.effect), (Codec::H264, Aspect::Ultrawide, Effect::None));
        // Text is taken as it is.
        assert_eq!(with(&[("video_device", "card")]).unwrap().video_device.as_deref(), Some("card"));
    }

    #[test]
    fn text_needs_no_quotes_and_null_clears() {
        let device = |value| with(&[("video_device", "card"), ("video_device", value)]).unwrap().video_device;
        assert_eq!(device("null"), None);
        assert_eq!(device(r#""null""#).as_deref(), Some("null"));
        // Text that would also read as something else.
        assert_eq!(device("1234").as_deref(), Some("1234"));
        assert_eq!(device("true").as_deref(), Some("true"));
        assert_eq!(device("a=b").as_deref(), Some("a=b"));
    }

    #[test]
    fn an_unknown_setting_or_a_bad_value_is_refused() {
        let refusal = |name, value| with(&[(name, value)]).unwrap_err();
        assert_eq!(refusal("replay_length", "30"), "no setting is called replay_length");
        assert_eq!(refusal("codec", "h265"), "unknown variant `h265`, expected one of `Auto`, `H264`, `Hevc`");
        assert_eq!(refusal("volume", "loud"), "invalid type: string \"loud\", expected f32");
        assert_eq!(refusal("width", "-1"), "invalid value: integer `-1`, expected u32");
        assert_eq!(refusal("volume", "null"), "invalid type: null, expected f32");
        // The settings file may hold these, and the app passes over them.
        assert_eq!(refusal("shortcuts", r#"{"recrod": ["F9"]}"#), "no action is called recrod");
        assert_eq!(refusal("shortcuts", r#"{"record": ["F99"]}"#), "F99 cannot be a shortcut");
        assert_eq!(refusal("shortcuts", r#"{"record": ["Escape"]}"#), "Escape cannot be a shortcut");
    }

    #[test]
    fn a_refused_value_leaves_the_settings_alone() {
        let mut s = with(&[("volume", "0.5")]).unwrap();
        assert!(s.set("volume", "loud").is_err());
        assert_eq!(s, Settings { volume: 0.5, ..Settings::default() });
    }
}
