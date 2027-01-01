//! Everything the user can have the app do: whether it can be done now, what
//! it is called, the keys it starts with, and the user's changes to those.
//! The key handler, the menus, the toolbar and the shortcuts panel all read
//! them from here.

use std::collections::BTreeMap;

use egui::{Event, Key, Modifiers};
use egui_phosphor::regular as icon;
use serde::{Deserialize, Serialize};

const MAC: bool = cfg!(target_os = "macos");

/// Commands shared by the timeline buttons and review shortcuts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReviewCommand {
    Back,
    Forward,
    StepBack,
    StepForward,
    TogglePlay,
    MarkIn,
    MarkOut,
    Clear,
    Preview,
}

/// Everything a shortcut can do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Capture,
    Settings,
    Shortcuts,
    Record,
    Pause,
    Screenshot,
    Rewind,
    Review(ReviewCommand),
    LiveView,
    /// Save this many of the last seconds, or all the replay buffer holds.
    SaveReplay(Option<u32>),
    ShowRecordings,
    Fullscreen,
    Inset,
    Mirror,
    Sharpen,
    Crt,
    Stats,
    AlwaysOnTop,
    Mixer,
    Mute,
    VolumeUp,
    VolumeDown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    General,
    Recording,
    Picture,
    Sound,
    Review,
}

impl Group {
    pub fn title(self) -> &'static str {
        match self {
            Group::General => "General",
            Group::Recording => "Recording",
            Group::Picture => "Picture",
            Group::Sound => "Sound",
            Group::Review => "While reviewing",
        }
    }
}

pub struct Spec {
    pub action: Action,
    /// Its name in the settings file, which must not change.
    id: &'static str,
    pub label: &'static str,
    pub group: Group,
    /// The keys it starts with, separated by spaces. `Mod` is Cmd on the Mac
    /// and Ctrl on Windows.
    defaults: &'static str,
}

const fn spec(action: Action, id: &'static str, label: &'static str, group: Group, defaults: &'static str) -> Spec {
    Spec { action, id, label, group, defaults }
}

const FULLSCREEN: &str = if MAC { "F Ctrl+Cmd+F" } else { "F F11 Alt+Enter" };

/// Every action, in the order the panel lists them.
pub static ALL: [Spec; 34] = [
    spec(Action::Capture, "capture", "Start or stop capture", Group::General, "Enter"),
    spec(Action::Settings, "settings", "Settings", Group::General, "Comma Mod+Comma"),
    spec(Action::Shortcuts, "shortcuts", "Keyboard shortcuts", Group::General, "Questionmark Mod+Slash"),
    spec(Action::Record, "record", "Start or stop recording", Group::Recording, "R Space Mod+R"),
    spec(Action::Pause, "pause", "Pause or resume", Group::Recording, "K Mod+K"),
    spec(Action::Screenshot, "screenshot", "Take a screenshot", Group::Recording, "S Mod+S"),
    spec(Action::Rewind, "rewind", "Live rewind", Group::Recording, "Left J"),
    spec(Action::SaveReplay(None), "replay", "Save the whole replay", Group::Recording, "B"),
    spec(Action::SaveReplay(Some(15)), "replay-15", "Save the last 15 s", Group::Recording, "1"),
    spec(Action::SaveReplay(Some(30)), "replay-30", "Save the last 30 s", Group::Recording, "2"),
    spec(Action::SaveReplay(Some(60)), "replay-60", "Save the last 60 s", Group::Recording, "3"),
    spec(Action::SaveReplay(Some(120)), "replay-120", "Save the last 2 min", Group::Recording, "4"),
    spec(Action::ShowRecordings, "show-recordings", "Show recordings", Group::Recording, ""),
    spec(Action::Fullscreen, "fullscreen", "Full screen", Group::Picture, FULLSCREEN),
    spec(Action::Inset, "inset", "Webcam inset", Group::Picture, "P"),
    spec(Action::Mirror, "mirror", "Mirror", Group::Picture, "M"),
    spec(Action::Sharpen, "sharpen", "Sharpen", Group::Picture, "U"),
    spec(Action::Crt, "crt", "CRT effect", Group::Picture, "C"),
    spec(Action::Stats, "stats", "Stats", Group::Picture, "I Mod+I"),
    spec(Action::AlwaysOnTop, "always-on-top", "Always on top", Group::Picture, ""),
    spec(Action::Mixer, "mixer", "Mixer", Group::Sound, "V"),
    spec(Action::Mute, "mute", "Mute or unmute", Group::Sound, "A"),
    spec(Action::VolumeUp, "volume-up", "Volume up", Group::Sound, "Up"),
    spec(Action::VolumeDown, "volume-down", "Volume down", Group::Sound, "Down"),
    spec(Action::Review(ReviewCommand::Back), "back", "Back 10 seconds", Group::Review, "Left J"),
    spec(Action::Review(ReviewCommand::Forward), "forward", "Forward 10 seconds", Group::Review, "Right"),
    spec(Action::Review(ReviewCommand::StepBack), "step-back", "Back one frame", Group::Review, "Comma"),
    spec(Action::Review(ReviewCommand::StepForward), "step-forward", "Forward one frame", Group::Review, "Period"),
    spec(Action::Review(ReviewCommand::TogglePlay), "play", "Play or pause", Group::Review, "Space"),
    spec(Action::Review(ReviewCommand::MarkIn), "mark-in", "Mark In", Group::Review, "I"),
    spec(Action::Review(ReviewCommand::MarkOut), "mark-out", "Mark Out", Group::Review, "O"),
    spec(Action::Review(ReviewCommand::Clear), "clear", "Clear marks", Group::Review, "X"),
    spec(Action::Review(ReviewCommand::Preview), "preview", "Preview selection", Group::Review, "V"),
    spec(Action::LiveView, "live-view", "Show or hide live view", Group::Review, "L"),
];

/// The panels that open over the picture, one at a time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Panel {
    Settings,
    Mixer,
    Shortcuts,
}

/// What the app is doing, as far as its actions depend on it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct AppState {
    /// The user has asked for a picture, though it may not be there yet.
    pub capturing: bool,
    /// A capture session is running.
    pub session: bool,
    /// A frame has arrived.
    pub picture: bool,
    pub recording: bool,
    pub paused: bool,
    /// The last recording is still being written to its file.
    pub finishing: bool,
    pub replay_on: bool,
    pub replay_running: bool,
    pub reviewing: bool,
    pub replay_saving: bool,
    pub panel: Option<Panel>,
    pub fullscreen: bool,
    pub inset: bool,
    pub mirror: bool,
    pub sharpen: bool,
    pub crt: bool,
    pub stats: bool,
    pub always_on_top: bool,
    pub muted: bool,
}

impl AppState {
    pub fn rewind_notice(&self) -> Option<&'static str> {
        if !self.replay_on {
            Some("Instant replay is off. Turn it on in Settings, Recording.")
        } else if !self.session || !self.replay_running {
            Some("Instant replay is on. The replay buffer is not running yet.")
        } else if !self.picture {
            Some("Live rewind needs a picture.")
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Available {
    Yes,
    /// Not now, and choosing it says why. A menu greys it, as menus do. A
    /// key has nothing to grey, so it gets the notice, and so does a click
    /// in the toolbar.
    Explains,
    No,
}

/// An action as it stands now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Now {
    pub available: Available,
    pub on: bool,
    /// What choosing it does now, such as "Stop recording".
    pub name: &'static str,
}

impl Action {
    /// Whether this can be done now, whether it is on, and what it is called.
    /// The keys, both systems' menus and the toolbar all go by this.
    ///
    /// Where they differ, it is meant:
    /// - Record while the last file is being saved, saving a replay while the
    ///   buffer is off and Live rewind without a running buffer are greyed
    ///   in the menus. Keys and toolbar clicks give a notice. See `Available::Explains`.
    ///   On the Mac a chord with Cmd belongs to the menu, so while its item
    ///   is greyed it does nothing.
    /// - A screenshot before the first picture, and a replay while the last
    ///   one is being saved, count as available everywhere, though all they
    ///   do is say why not: both waits are over in a moment.
    /// - The toolbar leaves out Pause unless something is being recorded and
    ///   the replay button while the buffer is off, to stay short. A menu
    ///   keeps its items in place and greys them.
    /// - The menus check only Stats and Always on top, which are choices that
    ///   stay. Record, Pause and Full screen say it in their titles, and a
    ///   panel that is open can be seen. The toolbar lights up whatever is on.
    /// - The toolbar's speaker opens the mixer, and is also lit while the
    ///   game can be heard, with a meter under it.
    /// - The menus write names in capitals, add the dots to Settings, and say
    ///   where recordings are shown. The toolbar shortens the names of the
    ///   replay's parts to fit them in one line of a tooltip.
    /// - Double-clicking for full screen needs a session: it is done to the
    ///   picture, and the idle screen has none.
    /// - The mute in the mixer works without a session, as its faders do.
    pub fn now(self, app: &AppState) -> Now {
        use Available::*;
        let when = |can| if can { Yes } else { No };
        let available = match self {
            // Stopping needs no more than the session. Starting waits for a
            // picture and for the last file.
            Action::Record if !app.session => No,
            Action::Record if app.recording => Yes,
            Action::Record if !app.picture => No,
            Action::Record if app.finishing => Explains,
            Action::Record => Yes,
            Action::Pause => when(app.session && app.recording),
            Action::Rewind if app.reviewing => No,
            Action::Rewind if app.rewind_notice().is_some() => Explains,
            Action::Rewind => Yes,
            Action::Review(_) | Action::LiveView => when(app.reviewing),
            Action::SaveReplay(_) if app.session && !app.replay_on => Explains,
            Action::SaveReplay(_)
            | Action::Screenshot
            | Action::Inset
            | Action::Mirror
            | Action::Sharpen
            | Action::Crt
            | Action::Mute
            | Action::VolumeUp
            | Action::VolumeDown => when(app.session),
            Action::Capture
            | Action::Settings
            | Action::Shortcuts
            | Action::ShowRecordings
            | Action::Fullscreen
            | Action::Stats
            | Action::AlwaysOnTop
            | Action::Mixer => Yes,
        };
        let on = match self {
            Action::Capture => app.capturing,
            Action::Settings => app.panel == Some(Panel::Settings),
            Action::Shortcuts => app.panel == Some(Panel::Shortcuts),
            Action::Record => app.recording,
            Action::Pause => app.paused,
            Action::SaveReplay(_) => app.replay_saving,
            Action::Rewind => app.reviewing,
            Action::Review(_) | Action::LiveView => false,
            Action::Fullscreen => app.fullscreen,
            Action::Inset => app.inset,
            Action::Mirror => app.mirror,
            Action::Sharpen => app.sharpen,
            Action::Crt => app.crt,
            Action::Stats => app.stats,
            Action::AlwaysOnTop => app.always_on_top,
            Action::Mixer => app.panel == Some(Panel::Mixer),
            Action::Mute => app.muted,
            Action::Screenshot | Action::ShowRecordings | Action::VolumeUp | Action::VolumeDown => false,
        };
        let name = match (self, on) {
            (Action::Capture, false) => "Start capture",
            (Action::Capture, true) => "Stop capture",
            (Action::Record, false) => "Start recording",
            (Action::Record, true) => "Stop recording",
            (Action::Pause, false) => "Pause recording",
            (Action::Pause, true) => "Resume recording",
            (Action::Fullscreen, false) => "Enter full screen",
            (Action::Fullscreen, true) => "Exit full screen",
            (Action::Mute, false) => "Mute",
            (Action::Mute, true) => "Unmute",
            _ => self.spec().label,
        };
        Now { available, on, name }
    }

    pub fn spec(self) -> &'static Spec {
        ALL.iter().find(|s| s.action == self).expect("every action is listed")
    }

    /// Goes on while the key is held.
    pub fn repeats(self) -> bool {
        matches!(
            self,
            Action::VolumeUp
                | Action::VolumeDown
                | Action::Review(
                    ReviewCommand::Back | ReviewCommand::Forward | ReviewCommand::StepBack | ReviewCommand::StepForward
                )
        )
    }

    fn defaults(self) -> Vec<Chord> {
        self.spec().defaults.split_whitespace().filter_map(Chord::parse).collect()
    }
}

/// A key and what is held with it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chord {
    pub key: Key,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    /// The Mac's Command key.
    pub cmd: bool,
}

impl Chord {
    pub fn new(key: Key, m: Modifiers) -> Self {
        // Which punctuation needs Shift depends on the keyboard, so Shift
        // says nothing there: the character does.
        let plain = key.name().chars().count() == 1 || is_named(key);
        Self { key, ctrl: m.ctrl, alt: m.alt, shift: m.shift && plain, cmd: m.mac_cmd }
    }

    /// Read a chord as the settings file has it, such as `Ctrl+Shift+S`.
    pub fn parse(text: &str) -> Option<Self> {
        let mut parts: Vec<&str> = text.split('+').collect();
        let key = Key::from_name(parts.pop()?)?;
        let mut m = Modifiers::NONE;
        for part in parts {
            match part {
                "Mod" if MAC => m.mac_cmd = true,
                "Mod" | "Ctrl" => m.ctrl = true,
                "Alt" => m.alt = true,
                "Shift" => m.shift = true,
                "Cmd" => m.mac_cmd = true,
                _ => return None,
            }
        }
        Some(Self::new(key, m))
    }

    /// The chord as the settings file has it.
    fn store(self) -> String {
        self.write(["Ctrl+", "Alt+", "Shift+", "Cmd+"], self.key.name())
    }

    /// The chord as the user reads it. The text font has no arrows and none
    /// of the Mac's key symbols, so those come from the icon font.
    pub fn label(self) -> String {
        let key = match self.key {
            Key::ArrowUp => icon::ARROW_UP,
            Key::ArrowDown => icon::ARROW_DOWN,
            Key::ArrowLeft => icon::ARROW_LEFT,
            Key::ArrowRight => icon::ARROW_RIGHT,
            key => key.symbol_or_name(),
        };
        self.write(
            if MAC {
                [icon::CONTROL, icon::OPTION, icon::ARROW_FAT_UP, icon::COMMAND]
            } else {
                ["Ctrl+", "Alt+", "Shift+", "Win+"]
            },
            key,
        )
    }

    fn write(self, names: [&str; 4], key: &str) -> String {
        let held = [self.ctrl, self.alt, self.shift, self.cmd];
        let mut out: String = held.into_iter().zip(names).filter_map(|(on, name)| on.then_some(name)).collect();
        out += key;
        out
    }

    /// Held modifiers or a function key: never part of typing or of moving
    /// between controls, so it works while a control has the keyboard.
    pub fn is_command(self) -> bool {
        self.ctrl || self.alt || self.cmd || is_function(self.key)
    }

    /// Whether this chord is kept from the user: it belongs to the window,
    /// the system or the clipboard, closes panels or moves between controls.
    pub fn reserved(self) -> bool {
        let main = if MAC { self.cmd && !self.ctrl } else { self.ctrl };
        let plain = main && !self.alt && !self.shift;
        let system = if MAC {
            (plain && matches!(self.key, Key::Q | Key::W | Key::M)) || (main && !self.shift && self.key == Key::H)
        } else {
            (plain && matches!(self.key, Key::Q | Key::W)) || (self.alt && self.key == Key::F4)
        };
        let clipboard = matches!(self.key, Key::Copy | Key::Cut | Key::Paste)
            || (plain && matches!(self.key, Key::C | Key::X | Key::V));
        matches!(self.key, Key::Escape | Key::Tab) || system || clipboard
    }
}

fn is_function(key: Key) -> bool {
    (Key::F1..=Key::F35).contains(&key)
}

/// Keys called by a name on every keyboard, where Shift is a choice.
fn is_named(key: Key) -> bool {
    use Key::*;
    let editing = matches!(key, Backspace | Enter | Space | Insert | Delete | Home | End | PageUp | PageDown);
    editing || is_function(key) || matches!(key, ArrowUp | ArrowDown | ArrowLeft | ArrowRight | Escape | Tab)
}

/// Keys that do something only along with others, or change what others do.
fn is_modifier(key: Key) -> bool {
    use Key::*;
    matches!(
        key,
        ShiftLeft
            | ShiftRight
            | ControlLeft
            | ControlRight
            | AltLeft
            | AltRight
            | SuperLeft
            | SuperRight
            | CapsLock
            | NumLock
            | ScrollLock
            | Fn
    )
}

/// The user's changes, as the settings file has them: for each action
/// changed, all of its chords. The rest keep their defaults. Kept as text so
/// that a name this version does not know costs one shortcut and not the
/// whole settings file.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Shortcuts(BTreeMap<String, Vec<String>>);

impl Shortcuts {
    /// The chords for `action`. One the user gave to another action is no
    /// longer among the defaults here.
    pub fn chords(&self, action: Action) -> Vec<Chord> {
        match self.chosen(action.spec().id) {
            Some(chords) => chords,
            None => {
                // A shared default (e.g. Space for Record and Play) stays
                // shared when another key in either row is edited.
                let mut taken = Vec::new();
                for spec in &ALL {
                    if let Some(chosen) = self.chosen(spec.id) {
                        let defaults = spec.action.defaults();
                        taken.extend(chosen.into_iter().filter(|c| !defaults.contains(c)));
                    }
                }
                action.defaults().into_iter().filter(|c| !taken.contains(c)).collect()
            }
        }
    }

    /// Refuse what `chosen` passes over: names and keys this version does not know.
    pub fn check(&self) -> Result<(), String> {
        for (id, chords) in &self.0 {
            if !ALL.iter().any(|s| s.id == id) {
                return Err(format!("no action is called {id}"));
            }
            if let Some(bad) = chords.iter().find(|c| Chord::parse(c).is_none_or(Chord::reserved)) {
                return Err(format!("{bad} cannot be a shortcut"));
            }
        }
        Ok(())
    }

    fn chosen(&self, id: &str) -> Option<Vec<Chord>> {
        let stored = self.0.get(id)?;
        Some(stored.iter().filter_map(|c| Chord::parse(c)).filter(|c| !c.reserved()).collect())
    }

    /// Review takes precedence on shared defaults. An explicit Shift
    /// binding in either group still beats a bare key.
    pub fn action(&self, chord: Chord, reviewing: bool) -> Option<Action> {
        let find = |chord| {
            let in_group = |review| {
                ALL.iter()
                    .filter(|s| (s.group == Group::Review) == review)
                    .map(|s| s.action)
                    .find(|a| self.chords(*a).contains(&chord))
            };
            if reviewing {
                in_group(true).or_else(|| in_group(false))
            } else {
                in_group(false)
            }
        };
        find(chord).or_else(|| {
            let bare = chord.shift && !(chord.ctrl || chord.alt || chord.cmd);
            bare.then(|| find(Chord { shift: false, ..chord })).flatten()
        })
    }

    /// Give `chord` to `action`, in place of `old` or as one more. Returns
    /// every action displaced, including shared defaults in review.
    pub fn assign(&mut self, action: Action, old: Option<Chord>, chord: Chord) -> Vec<Action> {
        let mut chords = self.chords(action);
        if chords.contains(&chord) {
            // It is there already, so replacing `old` leaves one fewer.
            if let Some(old) = old.filter(|old| *old != chord) {
                self.remove(action, old);
            }
            return Vec::new();
        }
        let from: Vec<_> = ALL
            .iter()
            .map(|s| s.action)
            .filter(|a| self.chords(*a).contains(&chord))
            .filter(|a| !action.defaults().contains(&chord) || !a.defaults().contains(&chord))
            .collect();
        for previous in &from {
            if let Some(chosen) = self.0.get_mut(previous.spec().id) {
                chosen.retain(|c| Chord::parse(c) != Some(chord));
            }
        }
        match old.and_then(|old| chords.iter_mut().find(|c| **c == old)) {
            Some(place) => *place = chord,
            None => chords.push(chord),
        }
        self.set(action, &chords);
        from
    }

    /// Put one of `action`'s chords at `index` among them: the first ones
    /// are what tooltips and hints show.
    pub fn place(&mut self, action: Action, chord: Chord, index: usize) {
        let mut chords = self.chords(action);
        if let Some(from) = chords.iter().position(|c| *c == chord) {
            chords.remove(from);
            chords.insert(index.min(chords.len()), chord);
            self.set(action, &chords);
        }
    }

    pub fn remove(&mut self, action: Action, chord: Chord) {
        let mut chords = self.chords(action);
        chords.retain(|c| *c != chord);
        self.set(action, &chords);
    }

    fn set(&mut self, action: Action, chords: &[Chord]) {
        let id = action.spec().id;
        if chords == action.defaults() {
            self.0.remove(id);
        } else {
            self.0.insert(id.into(), chords.iter().map(|c| c.store()).collect());
        }
    }

    pub fn changed(&self) -> bool {
        !self.0.is_empty()
    }

    pub fn restore(&mut self) {
        self.0.clear();
    }

    /// The keys that save a part of the replay, and which part:
    /// "1 2 3 4 save the last 15, 30, 60, 120 s". `None` when none is set.
    pub fn replay_parts(&self) -> Option<String> {
        let parts: Vec<(String, String)> = crate::replay::LENGTHS
            .into_iter()
            .filter_map(|n| Some((self.chords(Action::SaveReplay(Some(n))).first()?.label(), n.to_string())))
            .collect();
        let (keys, lengths): (Vec<_>, Vec<_>) = parts.into_iter().unzip();
        let verb = if keys.len() == 1 { "saves" } else { "save" };
        (!keys.is_empty()).then(|| format!("{} {verb} the last {} s", keys.join(" "), lengths.join(", ")))
    }
}

/// The chords pressed in `events`, and whether each is a held key repeating.
pub fn pressed(events: &[Event]) -> Vec<(Chord, bool)> {
    let chord = |event: &Event| match event {
        Event::Key { key, pressed: true, repeat, modifiers, .. } if !is_modifier(*key) => {
            Some((Chord::new(*key, *modifiers), *repeat))
        }
        _ => None,
    };
    events.iter().filter_map(chord).collect()
}

/// What the user pressed while the panel waits for a new shortcut.
#[derive(Debug, PartialEq)]
pub enum Heard {
    Cancel,
    Chord(Chord),
    Refused(Chord),
}

/// The first press in `events` that answers the panel, with every key press
/// taken out so that nothing else acts on it.
pub fn listen(events: &mut Vec<Event>) -> Option<Heard> {
    let heard = events.iter().find_map(|event| {
        // These arrive in place of the key presses.
        let chord = match event {
            Event::Copy => Chord::new(Key::Copy, Modifiers::NONE),
            Event::Cut => Chord::new(Key::Cut, Modifiers::NONE),
            Event::Paste(_) => Chord::new(Key::Paste, Modifiers::NONE),
            event => pressed(std::slice::from_ref(event)).into_iter().find(|(_, repeat)| !repeat)?.0,
        };
        Some(match chord {
            _ if chord == Chord::new(Key::Escape, Modifiers::NONE) => Heard::Cancel,
            _ if chord.reserved() => Heard::Refused(chord),
            _ => Heard::Chord(chord),
        })
    });
    events.retain(|e| {
        !matches!(e, Event::Key { pressed: true, .. } | Event::Text(_) | Event::Copy | Event::Cut | Event::Paste(_))
    });
    heard
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chord(text: &str) -> Chord {
        Chord::parse(text).unwrap_or_else(|| panic!("{text}"))
    }

    fn press(key: Key, modifiers: Modifiers, repeat: bool) -> Event {
        Event::Key { key, physical_key: None, pressed: true, repeat, modifiers }
    }

    #[test]
    fn the_defaults_are_sound() {
        let none = Shortcuts::default();
        for spec in &ALL {
            assert_eq!(spec.action.defaults().len(), spec.defaults.split_whitespace().count(), "{}", spec.id);
            assert_eq!(ALL.iter().filter(|s| s.id == spec.id).count(), 1, "{}", spec.id);
            for chord in spec.action.defaults() {
                assert_eq!(
                    none.action(chord, spec.group == Group::Review),
                    Some(spec.action),
                    "{chord:?} is given out twice"
                );
                assert!(!chord.reserved());
            }
        }
        for seconds in crate::replay::LENGTHS {
            assert_eq!(none.chords(Action::SaveReplay(Some(seconds))).len(), 1);
        }
        assert_eq!(none.replay_parts().unwrap(), "1 2 3 4 save the last 15, 30, 60, 120 s");
    }

    /// The actions that `state` greys out, those that only say why not, and
    /// those that are on.
    fn stand(state: AppState) -> [Vec<Action>; 3] {
        // Rewind and its review-only actions have their own state table below.
        let which = |test: fn(Now) -> bool| {
            ALL.iter()
                .filter(|s| s.action != Action::Rewind && s.group != Group::Review)
                .map(|s| s.action)
                .filter(|a| test(a.now(&state)))
                .collect()
        };
        [which(|n| n.available == Available::No), which(|n| n.available == Available::Explains), which(|n| n.on)]
    }

    const REPLAYS: [Action; 5] = [
        Action::SaveReplay(None),
        Action::SaveReplay(Some(15)),
        Action::SaveReplay(Some(30)),
        Action::SaveReplay(Some(60)),
        Action::SaveReplay(Some(120)),
    ];

    #[test]
    fn what_is_available_follows_the_state() {
        use Action::*;
        let idle = AppState::default();
        let starting = AppState { capturing: true, session: true, ..idle };
        let live = AppState { picture: true, ..starting };
        let recording = AppState { recording: true, ..live };
        let needs_session =
            [&[Record, Pause, Screenshot][..], &REPLAYS, &[Inset, Mirror, Sharpen, Crt, Mute, VolumeUp, VolumeDown]]
                .concat();
        // The state, what is greyed out, and what only says why not.
        let table = [
            ("idle", idle, needs_session.clone(), vec![]),
            ("idle, replay on", AppState { replay_on: true, ..idle }, needs_session.clone(), vec![]),
            ("waiting for a card", AppState { capturing: true, ..idle }, needs_session.clone(), vec![]),
            ("session gone, still recording", AppState { recording: true, ..idle }, needs_session, vec![]),
            ("no picture yet", starting, vec![Record, Pause], REPLAYS.to_vec()),
            ("live", live, vec![Pause], REPLAYS.to_vec()),
            ("live, replay on", AppState { replay_on: true, ..live }, vec![Pause], vec![]),
            ("recording", recording, vec![], REPLAYS.to_vec()),
            ("paused", AppState { paused: true, ..recording }, vec![], REPLAYS.to_vec()),
            ("recording, picture lost", AppState { picture: false, ..recording }, vec![], REPLAYS.to_vec()),
            (
                "last file finishing",
                AppState { finishing: true, ..live },
                vec![Pause],
                [&[Record], &REPLAYS[..]].concat(),
            ),
            ("finishing, no picture", AppState { finishing: true, ..starting }, vec![Record, Pause], REPLAYS.to_vec()),
            ("recording, last file finishing", AppState { finishing: true, ..recording }, vec![], REPLAYS.to_vec()),
        ];
        for (name, state, greyed, explains) in table {
            let [no, why, _] = stand(state);
            assert_eq!((no, why), (greyed, explains), "{name}");
        }
    }

    #[test]
    fn rewind_needs_a_running_buffer_and_review_commands_need_a_snapshot() {
        use Available::*;
        let off = AppState::default();
        let idle = AppState { replay_on: true, ..off };
        let debounce = AppState { capturing: true, session: true, picture: true, ..idle };
        let live = AppState { replay_running: true, ..debounce };
        let reviewing = AppState { reviewing: true, ..live };
        let disabled = Some("Instant replay is off. Turn it on in Settings, Recording.");
        let waiting = Some("Instant replay is on. The replay buffer is not running yet.");
        for (app, available, notice) in [
            (off, Explains, disabled),
            (AppState { replay_on: false, ..debounce }, Explains, disabled),
            (idle, Explains, waiting),
            (debounce, Explains, waiting),
            (AppState { picture: false, ..live }, Explains, Some("Live rewind needs a picture.")),
            (live, Yes, None),
            (reviewing, No, None),
        ] {
            assert_eq!(Action::Rewind.now(&app), Now { available, on: app.reviewing, name: "Live rewind" });
            assert_eq!(app.rewind_notice(), notice);
            for spec in ALL.iter().filter(|s| s.group == Group::Review) {
                assert_eq!(spec.action.now(&app).available, if app.reviewing { Yes } else { No });
            }
        }
    }

    #[test]
    fn review_defaults_only_take_over_during_review() {
        use Action::{Mixer, Record, Review, Rewind, Settings, Stats};
        use ReviewCommand::*;
        let s = Shortcuts::default();
        for (key, live, review) in [
            ("Left", Rewind, Review(Back)),
            ("J", Rewind, Review(Back)),
            ("Space", Record, Review(TogglePlay)),
            ("I", Stats, Review(MarkIn)),
            ("Comma", Settings, Review(StepBack)),
            ("V", Mixer, Review(Preview)),
        ] {
            assert_eq!(s.action(chord(key), false), Some(live));
            assert_eq!(s.action(chord(key), true), Some(review));
        }
        for key in ["Right", "Period", "O", "X", "L"] {
            assert_eq!(s.action(chord(key), false), None);
        }
        for key in ["R", "S", "B", "1", "2", "3", "4"] {
            assert_eq!(s.action(chord(key), true), s.action(chord(key), false));
        }
    }

    #[test]
    fn moving_a_shared_key_reports_both_conflicts_and_honours_the_new_owner() {
        use Action::{Record, Review, Rewind};
        let mut s = Shortcuts::default();
        let back = Review(ReviewCommand::Back);
        assert_eq!(s.assign(Record, Some(chord("R")), chord("J")), [Rewind, back]);
        assert_eq!(s.chords(Rewind), [chord("Left")]);
        assert_eq!(s.chords(back), [chord("Left")]);
        assert_eq!(s.action(chord("J"), true), Some(Record));
        assert_eq!(s.action(chord("Space"), true), Some(Review(ReviewCommand::TogglePlay)));
        s.remove(Record, chord("J"));
        assert_eq!(s.action(chord("J"), false), Some(Rewind));
        assert_eq!(s.action(chord("J"), true), Some(back));
    }

    #[test]
    fn existing_live_bindings_are_kept_in_review() {
        let s: Shortcuts =
            serde_json::from_str(r#"{"record":["J"],"screenshot":["X"],"replay":["O"],"replay-15":["Period"]}"#)
                .unwrap();
        for (key, action) in [
            ("J", Action::Record),
            ("X", Action::Screenshot),
            ("O", Action::SaveReplay(None)),
            ("Period", Action::SaveReplay(Some(15))),
        ] {
            assert_eq!(s.action(chord(key), false), Some(action));
            assert_eq!(s.action(chord(key), true), Some(action));
        }
    }

    #[test]
    fn rewind_and_review_bindings_move_independently_and_survive_reload() {
        use Action::{Review, Rewind};
        let mut s = Shortcuts::default();
        let clear = Review(ReviewCommand::Clear);
        assert_eq!(s.assign(Rewind, Some(chord("Left")), chord("X")), [clear]);
        assert_eq!(s.assign(clear, None, chord("Shift+J")), []);
        let s: Shortcuts = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(s.chords(Rewind), [chord("X"), chord("J")]);
        assert_eq!(s.action(chord("X"), false), Some(Rewind));
        assert_eq!(s.action(chord("Left"), false), None);
        assert_eq!(s.action(chord("Left"), true), Some(Review(ReviewCommand::Back)));
        assert_eq!(s.action(chord("J"), true), Some(Review(ReviewCommand::Back)));
        assert_eq!(s.action(chord("Shift+J"), true), Some(clear));
        assert_eq!(s.action(chord("Shift+J"), false), Some(Rewind));
    }

    #[test]
    fn what_is_on_follows_the_state() {
        use Action::*;
        let off = AppState::default();
        let table = [
            (off, vec![]),
            // The session and the picture are not themselves something turned on.
            (AppState { session: true, picture: true, finishing: true, replay_on: true, ..off }, vec![]),
            (AppState { capturing: true, ..off }, vec![Capture]),
            (AppState { panel: Some(Panel::Settings), ..off }, vec![Settings]),
            (AppState { panel: Some(Panel::Shortcuts), ..off }, vec![Shortcuts]),
            (AppState { recording: true, ..off }, vec![Record]),
            (AppState { recording: true, paused: true, ..off }, vec![Record, Pause]),
            (AppState { replay_saving: true, ..off }, REPLAYS.to_vec()),
            (AppState { fullscreen: true, ..off }, vec![Fullscreen]),
            (AppState { inset: true, ..off }, vec![Inset]),
            (AppState { mirror: true, ..off }, vec![Mirror]),
            (AppState { sharpen: true, ..off }, vec![Sharpen]),
            (AppState { crt: true, ..off }, vec![Crt]),
            (AppState { stats: true, ..off }, vec![Stats]),
            (AppState { always_on_top: true, ..off }, vec![AlwaysOnTop]),
            (AppState { panel: Some(Panel::Mixer), ..off }, vec![Mixer]),
            (AppState { muted: true, ..off }, vec![Mute]),
        ];
        for (state, on) in table {
            assert_eq!(stand(state)[2], on, "{state:?}");
        }
    }

    #[test]
    fn names_say_what_choosing_does_now() {
        let off = AppState::default();
        let on = AppState { capturing: true, recording: true, paused: true, fullscreen: true, muted: true, ..off };
        for (action, when_off, when_on) in [
            (Action::Capture, "Start capture", "Stop capture"),
            (Action::Record, "Start recording", "Stop recording"),
            (Action::Pause, "Pause recording", "Resume recording"),
            (Action::Fullscreen, "Enter full screen", "Exit full screen"),
            (Action::Mute, "Mute", "Unmute"),
            (Action::Stats, "Stats", "Stats"),
            (Action::Screenshot, "Take a screenshot", "Take a screenshot"),
            (Action::SaveReplay(None), "Save the whole replay", "Save the whole replay"),
        ] {
            assert_eq!((action.now(&off).name, action.now(&on).name), (when_off, when_on));
        }
    }

    #[test]
    fn every_chord_survives_the_settings_file() {
        let all = Modifiers { alt: true, ctrl: true, shift: true, mac_cmd: true, command: true };
        for key in Key::ALL {
            for modifiers in [Modifiers::NONE, all] {
                let chord = Chord::new(*key, modifiers);
                assert_eq!(Chord::parse(&chord.store()), Some(chord), "{}", chord.store());
            }
        }
    }

    #[test]
    fn a_chord_given_away_leaves_its_old_action() {
        let mut s = Shortcuts::default();
        assert_eq!(s.assign(Action::Mute, Some(chord("A")), chord("R")), [Action::Record]);
        assert_eq!(s.action(chord("R"), false), Some(Action::Mute));
        assert_eq!(s.action(chord("A"), false), None);
        assert_eq!(s.chords(Action::Record), [chord("Space"), chord("Mod+R")]);
        // From an action that was changed itself.
        assert_eq!(s.assign(Action::Crt, None, chord("R")), [Action::Mute]);
        assert_eq!(s.chords(Action::Mute), []);
        assert_eq!(s.chords(Action::Crt), [chord("C"), chord("R")]);
        // Letting go of it gives the default back.
        s.remove(Action::Crt, chord("R"));
        assert_eq!(s.action(chord("R"), false), Some(Action::Record));
        s.restore();
        assert_eq!((s.changed(), s), (false, Shortcuts::default()));
    }

    #[test]
    fn replacing_a_shortcut_with_another_of_the_same_action_drops_the_old_one() {
        let mut s = Shortcuts::default();
        assert_eq!(s.assign(Action::Record, Some(chord("R")), chord("Space")), []);
        assert_eq!(s.chords(Action::Record), [chord("Space"), chord("Mod+R")]);
        assert_eq!(s.action(chord("R"), false), None);
        // Pressing the same keys again, or adding ones it has, changes nothing.
        s.assign(Action::Record, Some(chord("Space")), chord("Space"));
        s.assign(Action::Record, None, chord("Space"));
        assert_eq!(s.chords(Action::Record), [chord("Space"), chord("Mod+R")]);
    }

    #[test]
    fn a_new_shortcut_can_take_the_place_of_a_lost_one() {
        let mut s = Shortcuts::default();
        s.assign(Action::Mute, None, chord("R"));
        s.assign(Action::Record, None, chord("J"));
        s.place(Action::Record, chord("J"), 0);
        assert_eq!(s.chords(Action::Record), [chord("J"), chord("Space"), chord("Mod+R")]);
        s.place(Action::Record, chord("J"), 9);
        assert_eq!(s.chords(Action::Record), [chord("Space"), chord("Mod+R"), chord("J")]);
        // Not one of its own: nothing happens.
        s.place(Action::Record, chord("R"), 0);
        assert_eq!(s.action(chord("R"), false), Some(Action::Mute));
    }

    #[test]
    fn a_shortcut_can_be_removed_and_stays_removed() {
        let mut s = Shortcuts::default();
        s.remove(Action::Mirror, chord("M"));
        let back: Shortcuts = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back.chords(Action::Mirror), []);
        assert_eq!(back.action(chord("M"), false), None);
    }

    #[test]
    fn a_settings_file_with_strange_shortcuts_still_loads() {
        let json = r#"{"volume": 0.5, "shortcuts": {"mute": ["Hyper+J", "J", "Escape"], "dance": ["D"]}}"#;
        let s: crate::settings::Settings = serde_json::from_str(json).unwrap();
        assert_eq!(s.volume, 0.5);
        assert_eq!(s.shortcuts.chords(Action::Mute), [chord("J")]);
        assert_eq!(s.shortcuts.action(chord("D"), false), None);
    }

    #[test]
    fn shift_matters_only_where_it_is_a_choice() {
        let mut s = Shortcuts::default();
        // A bare key works with Shift, until that is given to something else.
        assert_eq!(s.action(chord("Shift+S"), false), Some(Action::Screenshot));
        s.assign(Action::Crt, None, chord("Shift+S"));
        assert_eq!(s.action(chord("Shift+S"), false), Some(Action::Crt));
        assert_eq!(s.action(chord("S"), false), Some(Action::Screenshot));
        // The question mark is typed with Shift on most keyboards.
        assert_eq!(s.action(Chord::new(Key::Questionmark, Modifiers::SHIFT), false), Some(Action::Shortcuts));
        // With Cmd or Ctrl held it is another shortcut altogether.
        assert_eq!(s.action(chord("Shift+Mod+S"), false), None);
    }

    #[test]
    fn listening_takes_the_first_press_and_hides_it() {
        let mut held = vec![press(Key::ShiftLeft, Modifiers::SHIFT, false), press(Key::T, Modifiers::NONE, true)];
        assert_eq!(listen(&mut held), None);
        let mut events = vec![press(Key::T, Modifiers::SHIFT, false), Event::Text("T".into())];
        assert_eq!(listen(&mut events), Some(Heard::Chord(chord("Shift+T"))));
        assert!(events.is_empty());
        assert_eq!(listen(&mut vec![press(Key::Escape, Modifiers::NONE, false)]), Some(Heard::Cancel));
        for event in [Event::Copy, press(Key::Tab, Modifiers::NONE, false)] {
            assert!(matches!(listen(&mut vec![event]), Some(Heard::Refused(_))));
        }
    }
}
