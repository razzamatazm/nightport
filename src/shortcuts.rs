//! Keyboard shortcuts: what can have one, the keys each starts with, and the
//! user's changes. The key handler, the menus, the tooltips and the shortcuts
//! panel all read them from here.

use std::collections::BTreeMap;

use egui::{Event, Key, Modifiers};
use egui_phosphor::regular as icon;
use serde::{Deserialize, Serialize};

const MAC: bool = cfg!(target_os = "macos");

/// Everything a shortcut can do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Capture,
    Settings,
    Shortcuts,
    Record,
    Pause,
    Screenshot,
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
}

impl Group {
    pub fn title(self) -> &'static str {
        match self {
            Group::General => "General",
            Group::Recording => "Recording",
            Group::Picture => "Picture",
            Group::Sound => "Sound",
        }
    }
}

pub struct Spec {
    pub action: Action,
    /// Its name in the settings file, which must not change.
    id: &'static str,
    pub label: &'static str,
    pub group: Group,
    /// Does nothing unless a session is live.
    pub live: bool,
    /// The keys it starts with, separated by spaces. `Mod` is Cmd on the Mac
    /// and Ctrl on Windows.
    defaults: &'static str,
}

const fn spec(
    action: Action,
    id: &'static str,
    label: &'static str,
    group: Group,
    live: bool,
    defaults: &'static str,
) -> Spec {
    Spec { action, id, label, group, live, defaults }
}

const FULLSCREEN: &str = if MAC { "F Ctrl+Cmd+F" } else { "F F11 Alt+Enter" };

/// Every action, in the order the panel lists them.
pub static ALL: [Spec; 23] = [
    spec(Action::Capture, "capture", "Start or stop capture", Group::General, false, "Enter"),
    spec(Action::Settings, "settings", "Settings", Group::General, false, "Comma Mod+Comma"),
    spec(Action::Shortcuts, "shortcuts", "Keyboard shortcuts", Group::General, false, "Questionmark Mod+Slash"),
    spec(Action::Record, "record", "Start or stop recording", Group::Recording, true, "R Space Mod+R"),
    spec(Action::Pause, "pause", "Pause or resume", Group::Recording, true, "K Mod+K"),
    spec(Action::Screenshot, "screenshot", "Take a screenshot", Group::Recording, true, "S Mod+S"),
    spec(Action::SaveReplay(None), "replay", "Save the whole replay", Group::Recording, true, "B"),
    spec(Action::SaveReplay(Some(15)), "replay-15", "Save the last 15 s", Group::Recording, true, "1"),
    spec(Action::SaveReplay(Some(30)), "replay-30", "Save the last 30 s", Group::Recording, true, "2"),
    spec(Action::SaveReplay(Some(60)), "replay-60", "Save the last 60 s", Group::Recording, true, "3"),
    spec(Action::SaveReplay(Some(120)), "replay-120", "Save the last 2 min", Group::Recording, true, "4"),
    spec(Action::ShowRecordings, "show-recordings", "Show recordings", Group::Recording, false, ""),
    spec(Action::Fullscreen, "fullscreen", "Full screen", Group::Picture, false, FULLSCREEN),
    spec(Action::Inset, "inset", "Webcam inset", Group::Picture, true, "P"),
    spec(Action::Mirror, "mirror", "Mirror", Group::Picture, true, "M"),
    spec(Action::Sharpen, "sharpen", "Sharpen", Group::Picture, true, "U"),
    spec(Action::Crt, "crt", "CRT effect", Group::Picture, true, "C"),
    spec(Action::Stats, "stats", "Stats", Group::Picture, false, "I Mod+I"),
    spec(Action::AlwaysOnTop, "always-on-top", "Always on top", Group::Picture, false, ""),
    spec(Action::Mixer, "mixer", "Mixer", Group::Sound, false, "V"),
    spec(Action::Mute, "mute", "Mute or unmute", Group::Sound, true, "A"),
    spec(Action::VolumeUp, "volume-up", "Volume up", Group::Sound, true, "Up"),
    spec(Action::VolumeDown, "volume-down", "Volume down", Group::Sound, true, "Down"),
];

impl Action {
    pub fn spec(self) -> &'static Spec {
        ALL.iter().find(|s| s.action == self).expect("every action is listed")
    }

    /// Goes on while the key is held.
    pub fn repeats(self) -> bool {
        matches!(self, Action::VolumeUp | Action::VolumeDown)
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
                let taken: Vec<Chord> = ALL.iter().filter_map(|s| self.chosen(s.id)).flatten().collect();
                action.defaults().into_iter().filter(|c| !taken.contains(c)).collect()
            }
        }
    }

    fn chosen(&self, id: &str) -> Option<Vec<Chord>> {
        let stored = self.0.get(id)?;
        Some(stored.iter().filter_map(|c| Chord::parse(c)).filter(|c| !c.reserved()).collect())
    }

    /// What pressing `chord` does. A bare key works with Shift held too,
    /// unless that has an action of its own.
    pub fn action(&self, chord: Chord) -> Option<Action> {
        let find = |chord| ALL.iter().map(|s| s.action).find(|a| self.chords(*a).contains(&chord));
        find(chord).or_else(|| {
            let bare = chord.shift && !(chord.ctrl || chord.alt || chord.cmd);
            bare.then(|| find(Chord { shift: false, ..chord })).flatten()
        })
    }

    /// Give `chord` to `action`, in place of `old` or as one more. Returns
    /// the action that had it.
    pub fn assign(&mut self, action: Action, old: Option<Chord>, chord: Chord) -> Option<Action> {
        let mut chords = self.chords(action);
        if chords.contains(&chord) {
            // It is there already, so replacing `old` leaves one fewer.
            if let Some(old) = old.filter(|old| *old != chord) {
                self.remove(action, old);
            }
            return None;
        }
        let from = ALL.iter().map(|s| s.action).find(|a| self.chords(*a).contains(&chord));
        if let Some(chosen) = from.and_then(|from| self.0.get_mut(from.spec().id)) {
            chosen.retain(|c| Chord::parse(c) != Some(chord));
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
                assert_eq!(none.action(chord), Some(spec.action), "{chord:?} is given out twice");
                assert!(!chord.reserved());
            }
        }
        for seconds in crate::replay::LENGTHS {
            assert_eq!(none.chords(Action::SaveReplay(Some(seconds))).len(), 1);
        }
        assert_eq!(none.replay_parts().unwrap(), "1 2 3 4 save the last 15, 30, 60, 120 s");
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
        assert_eq!(s.assign(Action::Mute, Some(chord("A")), chord("R")), Some(Action::Record));
        assert_eq!(s.action(chord("R")), Some(Action::Mute));
        assert_eq!(s.action(chord("A")), None);
        assert_eq!(s.chords(Action::Record), [chord("Space"), chord("Mod+R")]);
        // From an action that was changed itself.
        assert_eq!(s.assign(Action::Crt, None, chord("R")), Some(Action::Mute));
        assert_eq!(s.chords(Action::Mute), []);
        assert_eq!(s.chords(Action::Crt), [chord("C"), chord("R")]);
        // Letting go of it gives the default back.
        s.remove(Action::Crt, chord("R"));
        assert_eq!(s.action(chord("R")), Some(Action::Record));
        s.restore();
        assert_eq!((s.changed(), s), (false, Shortcuts::default()));
    }

    #[test]
    fn replacing_a_shortcut_with_another_of_the_same_action_drops_the_old_one() {
        let mut s = Shortcuts::default();
        assert_eq!(s.assign(Action::Record, Some(chord("R")), chord("Space")), None);
        assert_eq!(s.chords(Action::Record), [chord("Space"), chord("Mod+R")]);
        assert_eq!(s.action(chord("R")), None);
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
        assert_eq!(s.action(chord("R")), Some(Action::Mute));
    }

    #[test]
    fn a_shortcut_can_be_removed_and_stays_removed() {
        let mut s = Shortcuts::default();
        s.remove(Action::Mirror, chord("M"));
        let back: Shortcuts = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert_eq!(back.chords(Action::Mirror), []);
        assert_eq!(back.action(chord("M")), None);
    }

    #[test]
    fn a_settings_file_with_strange_shortcuts_still_loads() {
        let json = r#"{"volume": 0.5, "shortcuts": {"mute": ["Hyper+J", "J", "Escape"], "dance": ["D"]}}"#;
        let s: crate::settings::Settings = serde_json::from_str(json).unwrap();
        assert_eq!(s.volume, 0.5);
        assert_eq!(s.shortcuts.chords(Action::Mute), [chord("J")]);
        assert_eq!(s.shortcuts.action(chord("D")), None);
    }

    #[test]
    fn shift_matters_only_where_it_is_a_choice() {
        let mut s = Shortcuts::default();
        // A bare key works with Shift, until that is given to something else.
        assert_eq!(s.action(chord("Shift+S")), Some(Action::Screenshot));
        s.assign(Action::Crt, None, chord("Shift+S"));
        assert_eq!(s.action(chord("Shift+S")), Some(Action::Crt));
        assert_eq!(s.action(chord("S")), Some(Action::Screenshot));
        // The question mark is typed with Shift on most keyboards.
        assert_eq!(s.action(Chord::new(Key::Questionmark, Modifiers::SHIFT)), Some(Action::Shortcuts));
        // With Cmd or Ctrl held it is another shortcut altogether.
        assert_eq!(s.action(chord("Shift+Mod+S")), None);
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
