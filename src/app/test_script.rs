//! What a test run is asked to do, read from its flags, and when each part
//! of it is due. Nothing here needs a window: `test_hook` carries it out.
//! Flags are listed in docs/verifying.md.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::Duration;

use egui::{pos2, Pos2};

use crate::selftest::pause;
use crate::settings::{InsetShape, Settings};
use crate::shortcuts::{Action, Chord, Panel, ALL};

/// How long a run lasts when nothing in it needs longer.
const LENGTH: Duration = Duration::from_secs(4);
/// Leave time for the window to repaint after the last input.
const SETTLE: Duration = Duration::from_millis(250);
/// How long the test recording is without `--rec-seconds`.
const RECORDING: Duration = Duration::from_millis(1800);

/// A test run (`--ui-shot PATH`) as its flags describe it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Script {
    /// Where the picture of the window goes.
    pub(super) path: PathBuf,
    /// The settings the run starts with.
    pub(super) settings: Settings,
    /// The run loads and saves its settings, as a normal launch does.
    pub(super) keep_settings: bool,
    pub(super) idle: bool,
    /// The panel to open: that of the last flag, as there is one at most.
    pub(super) panel: Option<Panel>,
    /// The action whose first shortcut waits for new keys.
    pub(super) rebind: Option<Action>,
    /// How far down the settings panel is scrolled.
    pub(super) scroll: Option<f32>,
    /// Part of the name of the microphone to select.
    pub(super) mic: Option<String>,
    /// The newer version to show the notice of, without a check.
    pub(super) update_found: Option<String>,
    /// Show the question about the daily check.
    pub(super) update_ask: bool,
    /// When to pause the test recording and for how long, in seconds.
    pub(super) pauses: Vec<(f32, f32)>,
    pub(super) mic_meter: bool,
    pub(super) window_info: bool,
    pub(super) menu_dump: bool,
    pub(super) record: bool,
    rec_leave: bool,
    rec_seconds: Duration,
    /// When to save a replay, and how many of its last seconds, or all.
    replay_saves: Vec<(Duration, Option<u32>)>,
    settings_close: bool,
    hover: Option<Pos2>,
    clicks: Vec<Pos2>,
    /// The keys as they were written, and what they are.
    presses: Vec<(String, Chord)>,
    menu_clicks: Vec<String>,
}

/// Something a run does at a set time.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Step {
    Hover(Pos2),
    Click(Pos2),
    Press(String, Chord),
    Record,
    Screenshot,
    StopRecording,
    SaveReplay(Option<u32>),
    MenuClick(String),
    ClosePanel,
    /// Save the window's contents and quit.
    Picture,
}

/// Steps in one lane wait for each other. The lanes do not.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Lane {
    Hover,
    Click,
    Keys,
    Recording,
    Replay,
    Menu,
    Panel,
    Window,
}

impl Lane {
    fn is_input(self) -> bool {
        matches!(self, Self::Hover | Self::Click | Self::Keys | Self::Menu | Self::Panel)
    }
}

impl Step {
    fn lane(&self) -> Lane {
        match self {
            Step::Hover(_) => Lane::Hover,
            Step::Click(_) => Lane::Click,
            Step::Press(..) => Lane::Keys,
            Step::Record | Step::Screenshot | Step::StopRecording => Lane::Recording,
            Step::SaveReplay(_) => Lane::Replay,
            Step::MenuClick(_) => Lane::Menu,
            Step::ClosePanel => Lane::Panel,
            Step::Picture => Lane::Window,
        }
    }
}

fn point(text: &str) -> Option<Pos2> {
    let (x, y) = text.split_once(',')?;
    Some(pos2(x.parse().ok()?, y.parse().ok()?))
}

/// Seconds from now, to the millisecond.
fn seconds(text: &str) -> Option<Duration> {
    let time = Duration::try_from_secs_f64(text.parse().ok()?).ok()?;
    Some(Duration::from_millis(time.as_millis() as u64))
}

/// `AT[:LAST]`, where LAST is a number of seconds or `all`.
fn replay_save(text: &str) -> Option<(Duration, Option<u32>)> {
    let (at, last) = text.split_once(':').unwrap_or((text, "all"));
    let last = if last == "all" { None } else { Some(last.parse().ok()?) };
    Some((seconds(at)?, last))
}

impl Script {
    /// The run `args` ask for, or `None` for a normal launch. `load` gives
    /// the saved settings, for a run that keeps them. A flag that is unknown
    /// or cannot be followed is an error: a run without it would look like
    /// one that tested it.
    pub fn parse(args: &[String], load: impl FnOnce() -> Settings) -> Result<Option<Self>, String> {
        if !args.iter().any(|a| a == "--ui-shot") {
            let set = args.iter().any(|a| a == "--set");
            return if set { Err("--set is only for test runs, with --ui-shot".into()) } else { Ok(None) };
        }
        let mut run = Self { rec_seconds: RECORDING, ..Self::default() };
        // Every test run starts from the same settings, unless it is a test
        // of what a relaunch remembers.
        run.keep_settings = args.iter().any(|a| a == "--keep-settings");
        if run.keep_settings {
            run.settings = load();
            // `--use-folders` would write to these. Only folders named on
            // the command line are for tests.
            (run.settings.recordings_dir, run.settings.screenshots_dir) = (None, None);
        }
        let mut sets = Vec::new();
        let mut args = args.iter();
        while let Some(flag) = args.next() {
            let mut value = || {
                // The next flag is not this one's value.
                let next = args.next().filter(|value| !value.starts_with("--"));
                next.cloned().ok_or(format!("{flag} needs a value"))
            };
            macro_rules! read {
                ($read:expr) => {{
                    let text = value()?;
                    $read(text.as_str()).ok_or(format!("{flag} cannot be {text}"))?
                }};
            }
            let s = &mut run.settings;
            match flag.as_str() {
                "--ui-shot" => run.path = value()?.into(),
                "--set" => sets.push(value()?),
                "--keep-settings" => {}
                // Read where the folders are resolved, in `settings::save_dir`.
                "--use-folders" => {}
                "--1080" => (s.width, s.height, s.fps) = (1920, 1080, 0.0),
                "--1440" => (s.width, s.height, s.fps) = (2560, 1440, 120.0),
                "--4k" => (s.width, s.height, s.fps) = (3840, 2160, 60.0),
                "--circle" => {
                    s.pip_shape = InsetShape::Circle;
                    (s.pip_zoom, s.pip_pan_x, s.pip_pan_y) = (2.2, 0.35, -0.2);
                }
                "--mic" => run.mic = Some(value()?),
                "--idle" => run.idle = true,
                "--settings" => run.panel = Some(Panel::Settings),
                "--mixer" => run.panel = Some(Panel::Mixer),
                "--shortcuts" => run.panel = Some(Panel::Shortcuts),
                "--rebind" => {
                    let action = |label: &str| ALL.iter().find(|s| s.label == label).map(|s| s.action);
                    run.rebind = Some(read!(action));
                    run.panel = Some(Panel::Shortcuts);
                }
                "--settings-scroll" => run.scroll = Some(read!(|n: &str| n.parse().ok())),
                "--settings-close" => run.settings_close = true,
                "--mic-meter" => run.mic_meter = true,
                "--update-found" => run.update_found = Some(value()?),
                "--update-ask" => run.update_ask = true,
                "--rec" => run.record = true,
                "--rec-seconds" => run.rec_seconds = read!(seconds),
                "--rec-leave" => run.rec_leave = true,
                "--pause" => run.pauses = read!(|list: &str| list.split(',').map(pause).collect::<Option<_>>()),
                "--replay-save" => {
                    run.replay_saves = read!(|list: &str| list.split(',').map(replay_save).collect::<Option<_>>());
                }
                "--hover" => run.hover = Some(read!(point)),
                "--click" => run.clicks = read!(|list: &str| list.split('/').map(point).collect::<Option<_>>()),
                "--press" => {
                    let press = |name: &str| Some((name.to_string(), Chord::parse(name)?));
                    run.presses = read!(|list: &str| list.split(',').map(press).collect::<Option<_>>());
                }
                "--menu-click" => run.menu_clicks.push(value()?),
                "--menu-dump" => run.menu_dump = true,
                "--window-info" => run.window_info = true,
                _ => return Err(format!("no test flag is called {flag}")),
            }
        }
        // Last, so that they win over flags that set several settings at once.
        for set in sets {
            let (name, value) = set.split_once('=').ok_or(format!("--set {set}: write it as NAME=VALUE"))?;
            run.settings.set(name, value).map_err(|e| format!("--set {set}: {e}"))?;
        }
        Ok(Some(run))
    }

    /// Everything the run does, with the time since its start each is due at.
    fn steps(&self) -> Vec<(Duration, Step)> {
        let ms = Duration::from_millis;
        let extra = self.rec_seconds.saturating_sub(RECORDING);
        // A replay save gets three seconds after it to reach its file.
        let saves = self.replay_saves.iter().map(|(at, _)| at.saturating_sub(ms(1000))).max().unwrap_or_default();
        // The run lasts long enough for the last menu click to settle.
        let clicks = ms((1500 * self.menu_clicks.len() as u64).saturating_sub(2500));
        // Clicks and keys run side by side, starting at one second.
        let input_at = |n: usize| ms(1000 + 500 * n as u64);
        let last = self.clicks.len().max(self.presses.len()).saturating_sub(1);
        let length = (LENGTH + extra.max(saves) + clicks).max(input_at(last) + SETTLE);

        let mut steps = Vec::new();
        steps.extend(self.hover.map(|pos| (length - ms(2000), Step::Hover(pos))));
        let half_seconds = || (0..).map(input_at);
        steps.extend(half_seconds().zip(self.clicks.iter().map(|pos| Step::Click(*pos))));
        steps.extend(half_seconds().zip(self.presses.iter().map(|(name, chord)| Step::Press(name.clone(), *chord))));
        if self.record {
            steps.push((length - ms(2500) - extra, Step::Record));
            steps.push((length - ms(1200), Step::Screenshot));
            if !self.rec_leave {
                steps.push((length - ms(700), Step::StopRecording));
            }
        }
        steps.extend(self.replay_saves.iter().map(|(at, last)| (*at, Step::SaveReplay(*last))));
        let menu = self.menu_clicks.iter().map(|path| Step::MenuClick(path.clone()));
        steps.extend((0..).map(|n| ms(1000 + 1500 * n)).zip(menu));
        if self.settings_close {
            steps.push((length - ms(1000), Step::ClosePanel));
        }
        steps.push((length, Step::Picture));
        steps
    }
}

/// The steps of a run that are still to come.
pub(super) struct Steps {
    pending: VecDeque<(Duration, Step)>,
    settled: Duration,
}

impl Steps {
    pub fn new(script: &Script) -> Self {
        Self { pending: script.steps().into(), settled: Duration::ZERO }
    }

    /// Take the next step in `lane` if it is due `elapsed` into the run.
    /// One that `can` turns down stays, and is asked about again.
    pub fn due(&mut self, lane: Lane, elapsed: Duration, can: impl Fn(&Step) -> bool) -> Option<Step> {
        let next = self.pending.iter().position(|(_, step)| step.lane() == lane)?;
        let (at, step) = &self.pending[next];
        if elapsed < *at || !can(step) {
            return None;
        }
        // A slow frame can leave several inputs overdue. Wait for their
        // delivery, never for a recording that may have no capture frames.
        if lane == Lane::Window && (elapsed < self.settled || self.pending.iter().any(|(_, s)| s.lane().is_input())) {
            return None;
        }
        if lane.is_input() {
            self.settled = elapsed + SETTLE;
        }
        self.pending.remove(next).map(|(_, step)| step)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(line: &str) -> Result<Option<Script>, String> {
        let args: Vec<String> = line.split_whitespace().map(String::from).collect();
        Script::parse(&args, || Settings { volume: 0.25, mirror: true, ..Settings::default() })
    }

    fn script(line: &str) -> Script {
        parse(&format!("--ui-shot /tmp/x.png {line}")).unwrap().unwrap()
    }

    fn refusal(line: &str) -> String {
        parse(&format!("--ui-shot /tmp/x.png {line}")).map(|_| ()).unwrap_err()
    }

    /// Every step of the run with the milliseconds it falls due at.
    fn times(line: &str) -> Vec<(u64, Step)> {
        script(line).steps().into_iter().map(|(at, step)| (at.as_millis() as u64, step)).collect()
    }

    #[test]
    fn only_ui_shot_makes_a_test_run() {
        assert_eq!(parse(""), Ok(None));
        assert_eq!(parse("--something else"), Ok(None));
        assert_eq!(parse("--ui-shot"), Err("--ui-shot needs a value".into()));
        // A normal launch would save what this sets.
        assert_eq!(parse("--set volume=0.5"), Err("--set is only for test runs, with --ui-shot".into()));
    }

    #[test]
    fn a_run_starts_from_the_defaults_unless_told_to_keep_settings() {
        assert_eq!(script("").settings, Settings::default());
        let kept = script("--keep-settings --set mirror=false");
        assert!(kept.keep_settings);
        assert_eq!(kept.settings, Settings { volume: 0.25, mirror: false, ..Settings::default() });
    }

    #[test]
    fn a_remembered_folder_is_not_kept() {
        let args = |line: &str| line.split(' ').map(String::from).collect::<Vec<_>>();
        let load = || Settings {
            recordings_dir: Some("/Users/someone/Movies".into()),
            screenshots_dir: Some("/Users/someone/Pictures".into()),
            ..Settings::default()
        };
        let line = "--ui-shot x.png --keep-settings --use-folders --set recordings_dir=/tmp/scratch";
        let s = Script::parse(&args(line), load).unwrap().unwrap().settings;
        assert_eq!((s.recordings_dir, s.screenshots_dir), (Some("/tmp/scratch".into()), None));
    }

    #[test]
    fn settings_are_set_in_order_over_what_the_other_flags_set() {
        let s = script("--set fps=30 --4k --circle --set volume=0.5 --set volume=0.75").settings;
        assert_eq!((s.width, s.height, s.fps, s.volume), (3840, 2160, 30.0, 0.75));
        assert_eq!((s.pip_shape, s.pip_zoom, s.pip_pan_x, s.pip_pan_y), (InsetShape::Circle, 2.2, 0.35, -0.2));
        let size = |line| {
            let s = script(line).settings;
            (s.width, s.height, s.fps)
        };
        assert_eq!(size("--1080"), (1920, 1080, 0.0));
        assert_eq!(size("--1440"), (2560, 1440, 120.0));
        assert_eq!(size("--4k"), (3840, 2160, 60.0));
    }

    #[test]
    fn flags_that_cannot_be_followed_are_refused() {
        for (line, why) in [
            ("--set codex=H264", "--set codex=H264: no setting is called codex"),
            ("--set volume=loud", "--set volume=loud: invalid type: string \"loud\", expected f32"),
            ("--set volume", "--set volume: write it as NAME=VALUE"),
            ("--set", "--set needs a value"),
            // The next flag is not a value.
            ("--mic --rec", "--mic needs a value"),
            ("--menu-click --menu-dump", "--menu-click needs a value"),
            // One that is gone, and several passed as one word.
            ("--h264", "no test flag is called --h264"),
            ("--rec-seconds ten", "--rec-seconds cannot be ten"),
            ("--rec-seconds -1", "--rec-seconds cannot be -1"),
            ("--pause 2", "--pause cannot be 2"),
            ("--replay-save 5:some", "--replay-save cannot be 5:some"),
            ("--click 10,20/30", "--click cannot be 10,20/30"),
            ("--press R,Hyper+J", "--press cannot be R,Hyper+J"),
            ("--rebind Dance", "--rebind cannot be Dance"),
        ] {
            assert_eq!(refusal(line), why);
        }
    }

    #[test]
    fn the_flags_of_a_run_are_read() {
        let s = script("--idle --settings --settings-scroll 40 --mic BlackHole --pause 2:1,5:1.5 --update-found 9.9");
        assert_eq!(s.path, PathBuf::from("/tmp/x.png"));
        assert!(s.idle);
        assert_eq!(s.panel, Some(Panel::Settings));
        assert_eq!(
            (s.scroll, s.mic.as_deref(), s.update_found.as_deref()),
            (Some(40.0), Some("BlackHole"), Some("9.9"))
        );
        assert_eq!(s.pauses, [(2.0, 1.0), (5.0, 1.5)]);
        let args = ["--ui-shot", "x.png", "--rebind", "Take a screenshot"].map(String::from);
        let s = Script::parse(&args, Settings::default).unwrap().unwrap();
        assert_eq!((s.rebind, s.panel), (Some(Action::Screenshot), Some(Panel::Shortcuts)));
    }

    #[test]
    fn the_last_panel_flag_wins() {
        assert_eq!(script("--idle").panel, None);
        assert_eq!(script("--settings --mixer").panel, Some(Panel::Mixer));
        assert_eq!(script("--mixer --settings --idle").panel, Some(Panel::Settings));
        assert_eq!(script("--settings --rebind Mixer").panel, Some(Panel::Shortcuts));
        assert_eq!(script("--rebind Mixer --shortcuts").panel, Some(Panel::Shortcuts));
    }

    #[test]
    fn a_plain_run_takes_its_picture_after_four_seconds() {
        assert_eq!(times("--settings"), [(4000, Step::Picture)]);
        assert_eq!(
            times("--hover 10,20 --settings-close"),
            [(2000, Step::Hover(pos2(10.0, 20.0))), (3000, Step::ClosePanel), (4000, Step::Picture)]
        );
    }

    #[test]
    fn clicks_and_presses_come_half_a_second_apart() {
        assert_eq!(
            times("--click 10,20/30,40 --press R,Shift+J"),
            [
                (1000, Step::Click(pos2(10.0, 20.0))),
                (1500, Step::Click(pos2(30.0, 40.0))),
                (1000, Step::Press("R".into(), Chord::parse("R").unwrap())),
                (1500, Step::Press("Shift+J".into(), Chord::parse("Shift+J").unwrap())),
                (4000, Step::Picture),
            ]
        );
    }

    #[test]
    fn the_picture_follows_the_last_click_or_press() {
        for line in ["--idle --press A,B,C,D,E,F,G,H", "--click 1,1/2,2/3,3/4,4/5,5/6,6/7,7/8,8"] {
            let steps = times(line);
            assert_eq!(steps[7].0, 4500);
            assert_eq!(steps[8], (4750, Step::Picture));
        }
        let mixed = "--menu-click A --menu-click B --click 1,1/2,2/3,3/4,4/5,5/6,6/7,7/8,8";
        assert_eq!(times(mixed).last(), Some(&(4750, Step::Picture)));
        assert_eq!(times(&format!("{mixed} --menu-click C")).last(), Some(&(6000, Step::Picture)));
    }

    #[test]
    fn late_input_gets_time_to_render_even_without_capture_frames() {
        let mut steps = Steps::new(&script("--rec --click 1,2/3,4 --press A --menu-click B"));
        let mut due = |lane, ms| steps.due(lane, Duration::from_millis(ms), |s| *s != Step::Record);
        assert_eq!(due(Lane::Recording, 4000), None);
        for lane in [Lane::Click, Lane::Keys, Lane::Menu] {
            assert!(due(lane, 4000).is_some());
        }
        assert_eq!(due(Lane::Window, 4500), None);
        assert_eq!(due(Lane::Click, 4500), Some(Step::Click(pos2(3.0, 4.0))));
        assert_eq!(due(Lane::Window, 4749), None);
        assert_eq!(due(Lane::Window, 4750), Some(Step::Picture));
    }

    #[test]
    fn menu_clicks_lengthen_the_run() {
        let click = |path: &str| Step::MenuClick(path.into());
        assert_eq!(times("--menu-click A --menu-click B")[2], (4500, Step::Picture));
        assert_eq!(
            times("--menu-click A --menu-click B --menu-click C"),
            [(1000, click("A")), (2500, click("B")), (4000, click("C")), (6000, Step::Picture)]
        );
    }

    #[test]
    fn a_recording_sits_at_the_end_of_the_run() {
        assert_eq!(
            times("--rec"),
            [(1500, Step::Record), (2800, Step::Screenshot), (3300, Step::StopRecording), (4000, Step::Picture)]
        );
        assert_eq!(
            times("--rec --rec-seconds 11.8 --rec-leave"),
            [(1500, Step::Record), (12800, Step::Screenshot), (14000, Step::Picture)]
        );
        // The replay save at 125 s leaves the ten second recording where it ends the run.
        assert_eq!(
            times("--rec --rec-seconds 11.8 --replay-save 20:all,125:15"),
            [
                (115_500, Step::Record),
                (126_800, Step::Screenshot),
                (127_300, Step::StopRecording),
                (20_000, Step::SaveReplay(None)),
                (125_000, Step::SaveReplay(Some(15))),
                (128_000, Step::Picture),
            ]
        );
    }

    #[test]
    fn menu_clicks_move_a_recording_and_not_a_replay_save() {
        let click = |path: &str| Step::MenuClick(path.into());
        assert_eq!(
            times("--rec --rec-seconds 3.8 --replay-save 5:15 --menu-click A --menu-click B --menu-click C"),
            [
                (5500, Step::Record),
                (8800, Step::Screenshot),
                (9300, Step::StopRecording),
                (5000, Step::SaveReplay(Some(15))),
                (1000, click("A")),
                (2500, click("B")),
                (4000, click("C")),
                (10_000, Step::Picture),
            ]
        );
    }

    #[test]
    fn a_step_is_due_once_when_its_time_has_come() {
        let mut steps = Steps::new(&script("--click 1,2/3,4"));
        let mut due = |ms| steps.due(Lane::Click, Duration::from_millis(ms), |_| true);
        assert_eq!(due(999), None);
        assert_eq!(due(1000), Some(Step::Click(pos2(1.0, 2.0))));
        assert_eq!(due(1100), None);
        // Late, but not lost.
        assert_eq!(due(9000), Some(Step::Click(pos2(3.0, 4.0))));
        assert_eq!(due(9000), None);
    }

    #[test]
    fn a_step_that_cannot_be_taken_yet_holds_up_only_its_own_lane() {
        let mut steps = Steps::new(&script("--rec"));
        let late = Duration::from_millis(5000);
        // No picture has come, so there is nothing to record or to stop.
        assert_eq!(steps.due(Lane::Recording, late, |step| *step != Step::Record), None);
        assert_eq!(steps.due(Lane::Window, late, |_| true), Some(Step::Picture));
        assert_eq!(steps.due(Lane::Recording, late, |_| true), Some(Step::Record));
        assert_eq!(steps.due(Lane::Recording, late, |_| true), Some(Step::Screenshot));
    }

    /// Split a command as the shell does, as far as the documentation needs.
    fn words(line: &str) -> Vec<String> {
        let (mut words, mut quote) = (vec![String::new()], None);
        for c in line.trim().chars() {
            match (c, quote) {
                (c, Some(q)) if c == q => quote = None,
                ('"' | '\'', None) => quote = Some(c),
                (' ', None) => words.push(String::new()),
                (c, _) => words.last_mut().unwrap().push(c),
            }
        }
        words.retain(|w| !w.is_empty());
        words
    }

    #[test]
    fn the_documented_commands_are_all_understood() {
        let doc = include_str!("../../docs/verifying.md").replace("\r\n", "\n").replace("\\\n", " ");
        let code = || doc.lines().filter(|l| l.starts_with("    ")).map(str::trim);
        let runs = code().filter(|l| l.contains("--ui-shot") && !l.contains("[flags]"));
        let runs = runs.map(|l| words(l).into_iter().skip_while(|w| w != "--ui-shot").collect::<Vec<_>>());
        // The examples of `--set`, each with a remark after it.
        let sets = code().filter(|l| l.starts_with("--set ")).map(|l| {
            let example = l.split("   ").next().unwrap();
            [words("--ui-shot x.png"), words(example)].concat()
        });
        let all: Vec<_> = runs.chain(sets).collect();
        assert_eq!(all.len(), 9);
        for args in all {
            assert!(matches!(Script::parse(&args, Settings::default), Ok(Some(_))), "{args:?}");
        }
    }
}
