//! The menu on Windows: a button in the app's own bar, so that it hides with
//! the rest of the chrome and never takes room from the picture. What it
//! holds is worked out from the state alone; drawing it comes after.

use std::cell::Cell;
use std::sync::mpsc::{channel, Receiver, Sender};

use egui::RichText;
use egui_phosphor::regular as icon;

use super::{Command, State};
use crate::app::displays::{self, Display};
use crate::app::tip::Tip;
use crate::app::{panel_frame, FG, MUTED};
use crate::shortcuts::{Action as Do, Chord, Shortcuts};

const APP_NAME: &str = "Nightport";

/// What choosing an item does.
#[derive(Clone, Debug, PartialEq)]
enum Action {
    Send(Command),
    About,
}

#[derive(Clone, Debug, PartialEq)]
enum Entry {
    Separator,
    Item { title: String, action: Action, enabled: bool, checked: bool },
    Submenu { title: String, entries: Vec<Entry> },
}

/// The keys shown beside an item. Those that need no typing come first, as
/// Windows menus have them.
fn shortcut(action: &Action, shortcuts: &Shortcuts) -> Option<String> {
    match action {
        Action::Send(Command::Do(action)) => {
            let chords = shortcuts.chords(*action);
            chords.iter().find(|c| c.is_command()).or(chords.first()).map(|c| c.label())
        }
        Action::Send(Command::Quit) => Some("Ctrl+Q".into()),
        _ => None,
    }
}

/// The app runs every shortcut itself: the menu only shows them.
pub fn handles(_: &Shortcuts, _: Do, _: Chord) -> bool {
    false
}

fn item(title: &str, command: Command, enabled: bool, checked: bool) -> Entry {
    Entry::Item { title: title.into(), action: Action::Send(command), enabled, checked }
}

/// The menus and what is in them, for this state and these displays.
fn menus(state: &State, displays: &[Display]) -> Vec<(&'static str, Vec<Entry>)> {
    let plain = |title: &str, command: Command| item(title, command, true, false);
    let file = vec![
        item("Take Screenshot", Command::Do(Do::Screenshot), state.session, false),
        item(
            if state.recording { "Stop Recording" } else { "Start Recording" },
            Command::Do(Do::Record),
            state.can_record,
            false,
        ),
        item(
            if state.paused { "Resume Recording" } else { "Pause Recording" },
            Command::Do(Do::Pause),
            state.recording,
            false,
        ),
        item("Save Replay", Command::Do(Do::SaveReplay(None)), state.can_replay, false),
        plain("Show Recordings in File Explorer", Command::Do(Do::ShowRecordings)),
        Entry::Separator,
        plain("Settings…", Command::Do(Do::Settings)),
        plain("Exit", Command::Quit),
    ];

    let chosen = state.fullscreen_display.as_deref();
    let mut on =
        vec![item("Display with the Window", Command::FullscreenOn(None), true, chosen.is_none()), Entry::Separator];
    on.extend(
        displays
            .iter()
            .map(|d| item(&d.name, Command::FullscreenOn(Some(d.id.clone())), true, chosen == Some(d.id.as_str()))),
    );
    // The choice is kept while its display is away. Show that it is.
    if let Some(id) = chosen.filter(|id| !displays.iter().any(|d| d.id == *id)) {
        on.push(item("Chosen Display (Not Connected)", Command::FullscreenOn(Some(id.into())), false, true));
    }
    let view = vec![
        plain(if state.fullscreen { "Exit Full Screen" } else { "Enter Full Screen" }, Command::Do(Do::Fullscreen)),
        Entry::Submenu { title: "Full Screen On".into(), entries: on },
        Entry::Separator,
        item("Stats Overlay", Command::Do(Do::Stats), true, state.stats),
        item("Always on Top", Command::Do(Do::AlwaysOnTop), true, state.always_on_top),
    ];
    let help = vec![
        plain("Keyboard Shortcuts", Command::Do(Do::Shortcuts)),
        Entry::Item { title: format!("About {APP_NAME}"), action: Action::About, enabled: true, checked: false },
    ];
    vec![("File", file), ("View", view), ("Help", help)]
}

/// Find an item by its path, such as "View>Stats Overlay".
fn find(menus: Vec<(&'static str, Vec<Entry>)>, path: &str) -> Result<Action, String> {
    let mut parts = path.split('>').peekable();
    let first = parts.next().unwrap_or_default();
    let (_, mut entries) = menus.into_iter().find(|(t, _)| *t == first).ok_or(format!("no menu named {first}"))?;
    while let Some(part) = parts.next() {
        let named = |e: &Entry| matches!(e, Entry::Item { title, .. } | Entry::Submenu { title, .. } if title == part);
        match (entries.into_iter().find(named), parts.peek()) {
            (None | Some(Entry::Separator), _) => return Err(format!("no item named {part}")),
            (Some(Entry::Submenu { entries: inside, .. }), Some(_)) => entries = inside,
            (Some(Entry::Submenu { .. }), None) => return Err(format!("{part} is a submenu")),
            (Some(Entry::Item { .. }), Some(_)) => return Err(format!("{part} is not a submenu")),
            (Some(Entry::Item { enabled: false, .. }), None) => return Err(format!("{part} is disabled")),
            (Some(Entry::Item { action, .. }), None) => return Ok(action),
        }
    }
    Err("no item named".into())
}

pub struct MenuBar {
    tx: Sender<Command>,
    rx: Receiver<Command>,
    /// Asks the app for a frame, so a command runs without waiting for input.
    wake: Box<dyn Fn()>,
    state: State,
    /// The displays, read as the menu opens and kept while it is open.
    displays: Option<Vec<Display>>,
    about: Cell<bool>,
}

impl MenuBar {
    /// `wake` is called when an item is chosen.
    pub fn install(wake: impl Fn() + 'static) -> Self {
        let (tx, rx) = channel();
        Self { tx, rx, wake: Box::new(wake), state: State::default(), displays: None, about: Cell::new(false) }
    }

    /// The next item chosen since the last call, if any.
    pub fn poll(&self) -> Option<Command> {
        self.rx.try_recv().ok()
    }

    /// Make the items show `state`.
    pub fn sync(&mut self, state: &State) {
        if self.state != *state {
            self.state = state.clone();
        }
    }

    /// The menus as they would open now, one item a line, for `--menu-dump`.
    pub fn dump(&self) -> String {
        let mut out = String::new();
        for (title, entries) in menus(&self.state, &displays::list()) {
            out += &format!("{title}\n");
            describe(&entries, 1, &self.state.shortcuts, &mut out);
        }
        out
    }

    /// Choose an item as a click would, by path ("View>Stats Overlay").
    /// For `--menu-click`.
    pub fn click(&self, path: &str) -> Result<(), String> {
        find(menus(&self.state, &displays::list()), path).map(|action| self.run(action))
    }

    fn run(&self, action: Action) {
        match action {
            Action::Send(command) => {
                let _ = self.tx.send(command);
            }
            Action::About => self.about.set(true),
        }
        (self.wake)();
    }

    /// The menu's button, and the menu while it is open.
    pub fn button(&mut self, ui: &mut egui::Ui) {
        let mut chosen = None;
        let glyph = RichText::new(icon::LIST).size(16.0).color(FG);
        let shown = ui.menu_button(glyph, |ui| {
            ui.set_min_width(250.0);
            let displays = self.displays.get_or_insert_with(displays::list);
            for (i, (title, entries)) in menus(&self.state, displays).iter().enumerate() {
                if i > 0 {
                    ui.separator();
                }
                ui.label(RichText::new(*title).size(11.0).color(MUTED));
                draw(ui, entries, &self.state.shortcuts, &mut chosen);
            }
        });
        Tip::new("Menu", Vec::new()).show(&shown.response, ui.opacity());
        if shown.inner.is_none() {
            self.displays = None;
        }
        if let Some(action) = chosen {
            self.run(action);
        }
    }

    /// The About box, while it is open.
    pub fn about(&self, ctx: &egui::Context) {
        if !self.about.get() {
            return;
        }
        let shown =
            egui::Modal::new(egui::Id::unique("about")).frame(panel_frame(1.0).inner_margin(28)).show(ctx, |ui| {
                ui.vertical_centered(|ui| {
                    ui.label(RichText::new(APP_NAME).size(22.0).strong());
                    ui.label(RichText::new(format!("Version {}", env!("CARGO_PKG_VERSION"))).color(MUTED));
                    ui.add_space(14.0);
                    ui.button("Close").clicked()
                })
                .inner
            });
        if shown.inner || shown.should_close() {
            self.about.set(false);
        }
    }
}

fn draw(ui: &mut egui::Ui, entries: &[Entry], shortcuts: &Shortcuts, chosen: &mut Option<Action>) {
    for entry in entries {
        match entry {
            Entry::Separator => drop(ui.separator()),
            Entry::Submenu { title, entries } => {
                ui.menu_button(format!("      {title}"), |ui| draw(ui, entries, shortcuts, chosen));
            }
            Entry::Item { title, action, enabled, checked } => {
                let mark = if *checked { icon::CHECK } else { "  " };
                let button = egui::Button::new(format!("{mark}  {title}"))
                    .shortcut_text(shortcut(action, shortcuts).unwrap_or_default());
                if ui.add_enabled(*enabled, button).clicked() {
                    *chosen = Some(action.clone());
                    ui.close();
                }
            }
        }
    }
}

fn describe(entries: &[Entry], depth: usize, shortcuts: &Shortcuts, out: &mut String) {
    let pad = "  ".repeat(depth);
    for entry in entries {
        match entry {
            Entry::Separator => *out += &format!("{pad}----\n"),
            Entry::Submenu { title, entries } => {
                *out += &format!("{pad}[ ] {title}\n");
                describe(entries, depth + 1, shortcuts, out);
            }
            Entry::Item { title, action, enabled, checked } => {
                let mark = if *checked { "[x]" } else { "[ ]" };
                let keys = shortcut(action, shortcuts).map_or(String::new(), |s| format!("   {s}"));
                let off = if *enabled { "" } else { "   (disabled)" };
                *out += &format!("{pad}{mark} {title}{keys}{off}\n");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choose(state: &State, path: &str) -> Result<Action, String> {
        find(menus(state, &[]), path)
    }

    #[test]
    fn items_follow_the_state() {
        let idle = State::default();
        assert_eq!(choose(&idle, "File>Start Recording"), Err("Start Recording is disabled".into()));
        assert_eq!(choose(&idle, "File>Take Screenshot"), Err("Take Screenshot is disabled".into()));
        assert_eq!(choose(&idle, "File>Settings…"), Ok(Action::Send(Command::Do(Do::Settings))));
        let recording = State { session: true, recording: true, can_record: true, paused: true, ..State::default() };
        assert_eq!(choose(&recording, "File>Stop Recording"), Ok(Action::Send(Command::Do(Do::Record))));
        assert_eq!(choose(&recording, "File>Resume Recording"), Ok(Action::Send(Command::Do(Do::Pause))));
        assert!(choose(&recording, "File>Start Recording").is_err());
    }

    #[test]
    fn a_chosen_display_that_is_away_is_shown_and_cannot_be_chosen() {
        let state = State { fullscreen_display: Some("gone".into()), ..State::default() };
        let path = "View>Full Screen On>Chosen Display (Not Connected)";
        assert!(choose(&state, path).unwrap_err().ends_with("is disabled"));
        let own = "View>Full Screen On>Display with the Window";
        assert_eq!(choose(&state, own), Ok(Action::Send(Command::FullscreenOn(None))));
        assert!(choose(&State::default(), path).unwrap_err().starts_with("no item"));
    }

    #[test]
    fn paths_that_lead_nowhere_say_so() {
        let state = State::default();
        for path in ["", "Edit>Undo", "File", "File>Nothing", "View>Full Screen On", "File>Exit>More"] {
            assert!(choose(&state, path).is_err(), "{path}");
        }
    }

    #[test]
    fn shortcuts_are_named_as_windows_names_them() {
        let mut shortcuts = Shortcuts::default();
        let named = |s: &Shortcuts, action| shortcut(&Action::Send(Command::Do(action)), s).unwrap_or_default();
        assert_eq!(named(&shortcuts, Do::Settings), "Ctrl+,");
        assert_eq!(named(&shortcuts, Do::Record), "Ctrl+R");
        assert_eq!(named(&shortcuts, Do::Fullscreen), "F11");
        assert_eq!(named(&shortcuts, Do::SaveReplay(None)), "B");
        assert_eq!(named(&shortcuts, Do::AlwaysOnTop), "");
        assert_eq!(shortcut(&Action::Send(Command::Quit), &shortcuts).unwrap(), "Ctrl+Q");
        shortcuts.assign(Do::AlwaysOnTop, None, Chord::parse("Ctrl+Shift+T").unwrap());
        assert_eq!(named(&shortcuts, Do::AlwaysOnTop), "Ctrl+Shift+T");
    }
}
