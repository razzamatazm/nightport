//! The keyboard shortcuts panel: every shortcut, each one changed by
//! clicking it and pressing the new keys.

use egui::{vec2, Align2, Event, FontId, RichText, Sense, Stroke};
use egui_phosphor::regular as icon;

use super::settings_panel::section;
use super::{panel_frame, CORAL, FG, MUTED, TEAL};
use crate::shortcuts::{self, Action, Chord, Group, Heard, Shortcuts, ALL};

const COLUMN: f32 = 380.0;
const GAP: f32 = 28.0;
/// As many as fit in a row.
const MOST: usize = 3;

/// The shortcut the panel waits for: which action's, and the chord it
/// replaces, if it is not one more.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Listening {
    pub action: Action,
    pub old: Option<Chord>,
    /// The lost chord whose empty place the new one goes to.
    pub lost: Option<Chord>,
}

/// A chord given to another action while the panel is open. Its old place
/// stays, outlined in red, until it is filled or the panel closes.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Lost {
    action: Action,
    chord: Chord,
    /// Where it was in its row, counting the other lost ones.
    index: usize,
}

/// Changing a shortcut, from the click that asks for it to the keys that
/// answer. It lasts as long as the panel is open.
#[derive(Default)]
pub(super) struct Changing {
    /// Keys do nothing else while it waits.
    listening: Option<Listening>,
    /// The keys last pressed, when they cannot be used.
    refused: Option<Chord>,
    lost: Vec<Lost>,
}

impl Changing {
    pub fn listening(&self) -> bool {
        self.listening.is_some()
    }

    /// Wait for the keys of a shortcut.
    pub fn listen(&mut self, listening: Listening) {
        self.refused = None;
        self.listening = Some(listening);
    }

    /// Stop waiting for keys.
    fn cancel(&mut self) {
        self.refused = None;
        self.listening = None;
    }

    /// Take the keys pressed in `events` as the shortcut waited for, and take
    /// them out. Without one waited for, they are left alone.
    pub fn hear(&mut self, events: &mut Vec<Event>, shortcuts: &mut Shortcuts) {
        let Some(listening) = self.listening else {
            return;
        };
        match shortcuts::listen(events) {
            None => {}
            Some(Heard::Cancel) => self.cancel(),
            // Keeps waiting for another.
            Some(Heard::Refused(chord)) => self.refused = Some(chord),
            Some(Heard::Chord(chord)) => {
                self.cancel();
                give(shortcuts, &mut self.lost, listening, chord);
            }
        }
    }

    fn click(&mut self, click: Click, shortcuts: &mut Shortcuts) {
        self.cancel();
        match click {
            Click::Listen(listening) => self.listen(listening),
            Click::Remove(action, chord) => remove(shortcuts, &mut self.lost, action, chord),
            Click::Restore => {
                shortcuts.restore();
                self.lost.clear();
            }
        }
    }

    pub fn window(&mut self, ctx: &egui::Context, shortcuts: &mut Shortcuts) -> egui::Response {
        let area = ctx.content_rect();
        let max_height = (area.height() - 130.0).max(160.0);
        let wide = area.width() >= 2.0 * COLUMN + GAP + 60.0;
        let mut click = None;
        let panel = egui::Area::new(egui::Id::unique("shortcuts"))
            .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -84.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                panel_frame(1.0).inner_margin(egui::Margin::same(16)).show(ui, |ui| {
                    let scroll = egui::ScrollArea::vertical().max_height(max_height).min_scrolled_height(max_height);
                    scroll.show(ui, |ui| {
                        ui.spacing_mut().item_spacing = vec2(6.0, 2.0);
                        ui.set_width(if wide { 2.0 * COLUMN + GAP } else { COLUMN });
                        ui.label(RichText::new("Keyboard shortcuts").size(15.0).strong().color(FG));
                        let mut groups = |ui: &mut egui::Ui, groups: &[Group]| {
                            for &group in groups {
                                section(ui, group.title());
                                for spec in ALL.iter().filter(|s| s.group == group) {
                                    let waits = self.listening.filter(|l| l.action == spec.action);
                                    if let Some(c) =
                                        shortcut_row(ui, spec.action, shortcuts, &self.lost, waits, self.refused)
                                    {
                                        click = Some(c);
                                    }
                                }
                            }
                        };
                        let (left, right) =
                            ([Group::General, Group::Recording, Group::Sound], [Group::Picture, Group::Review]);
                        if wide {
                            ui.spacing_mut().item_spacing.x = GAP;
                            ui.columns_const(|[a, b]| {
                                for ui in [&mut *a, &mut *b] {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                }
                                groups(a, &left);
                                groups(b, &right);
                            });
                        } else {
                            groups(ui, &left);
                            groups(ui, &right);
                        }

                        ui.add_space(8.0);
                        let fixed = if cfg!(target_os = "macos") {
                            format!("Esc, {0}Q and {0}W cannot be changed.", icon::COMMAND)
                        } else {
                            "Esc, Ctrl+Q and Ctrl+W cannot be changed.".to_string()
                        };
                        ui.label(RichText::new(fixed).size(11.5).color(MUTED));
                        ui.add_space(2.0);
                        let restore = egui::Button::new("Restore defaults");
                        if ui.add_enabled(shortcuts.changed(), restore).clicked() {
                            click = Some(Click::Restore);
                        }
                    });
                });
            });
        match click {
            Some(click) => self.click(click, shortcuts),
            // A click anywhere else gives up waiting.
            None if ctx.input(|i| i.pointer.any_click()) => self.cancel(),
            None => {}
        }
        panel.response
    }
}

enum Click {
    Listen(Listening),
    Remove(Action, Chord),
    Restore,
}

/// The chords of `action` with the places of those it lost among them, which
/// are marked `true`.
fn row(shortcuts: &Shortcuts, lost: &[Lost], action: Action) -> Vec<(Chord, bool)> {
    let mut row: Vec<(Chord, bool)> = shortcuts.chords(action).into_iter().map(|c| (c, false)).collect();
    let mut lost: Vec<&Lost> = lost.iter().filter(|l| l.action == action).collect();
    lost.sort_by_key(|l| l.index);
    for l in lost {
        row.insert(l.index.min(row.len()), (l.chord, true));
    }
    row
}

/// Give `chord` to the action that waits, in the place that was clicked, and
/// mark the place it leaves in another action's row.
fn give(shortcuts: &mut Shortcuts, lost: &mut Vec<Lost>, listening: Listening, chord: Chord) {
    let Listening { action, old, lost: filled } = listening;
    let before = shortcuts.clone();
    let places = row(&before, lost, action);
    let place_of = |chord: Chord| places.iter().position(|(c, _)| *c == chord);
    let source = place_of(chord);
    let target = old.or(filled).and_then(place_of);

    for from in shortcuts.assign(action, old, chord) {
        let index = row(&before, lost, from).iter().position(|(c, _)| *c == chord).unwrap_or(0);
        lost.push(Lost { action: from, chord, index });
    }
    if let Some(place) = target.or(source).filter(|p| places[*p].1) {
        let index = places[..place].iter().filter(|(c, is_lost)| !is_lost && *c != chord).count();
        shortcuts.place(action, chord, index);
    }
    lost.retain(|l| l.action != action || (l.chord != chord && Some(l.chord) != filled));
    // Its own chord again: the row is one place shorter.
    if let (Some(source), Some(target)) = (source, target) {
        if source != target {
            let stays = old.is_some() && !places[source].1;
            close_gap(lost, action, if stays { target } else { source });
        }
    }
    drop_returned(shortcuts, lost);
}

fn remove(shortcuts: &mut Shortcuts, lost: &mut Vec<Lost>, action: Action, chord: Chord) {
    let place = row(shortcuts, lost, action).iter().position(|(c, _)| *c == chord);
    shortcuts.remove(action, chord);
    if let Some(place) = place {
        close_gap(lost, action, place);
    }
    drop_returned(shortcuts, lost);
}

fn close_gap(lost: &mut [Lost], action: Action, place: usize) {
    for l in lost.iter_mut().filter(|l| l.action == action && l.index > place) {
        l.index -= 1;
    }
}

/// A default chord goes back to its action when the other lets go of it.
fn drop_returned(shortcuts: &Shortcuts, lost: &mut Vec<Lost>) {
    lost.retain(|l| !shortcuts.chords(l.action).contains(&l.chord));
}

fn shortcut_row(
    ui: &mut egui::Ui,
    action: Action,
    shortcuts: &Shortcuts,
    lost: &[Lost],
    listening: Option<Listening>,
    refused: Option<Chord>,
) -> Option<Click> {
    let mut click = None;
    let places = row(shortcuts, lost, action);
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(160.0, 24.0), Sense::hover());
        let label = action.spec().label;
        ui.painter().text(rect.left_center(), Align2::LEFT_CENTER, label, FontId::proportional(13.0), FG);
        let waiting = |ui: &mut egui::Ui| {
            let (text, color) = match refused {
                Some(chord) => (format!("Can’t use {}", chord.label()), CORAL),
                None => ("Press keys…".to_string(), TEAL),
            };
            let text = RichText::new(text).size(12.5).color(color);
            ui.add(egui::Button::new(text).stroke(Stroke::new(1.0, color))).clicked()
        };
        // The row that waits shows nothing else: with all its chords it would
        // run into the next column.
        if let Some(this) = listening {
            if waiting(ui) {
                click = Some(Click::Listen(this));
            }
            if let Some(old) = this.old {
                if ui.button(RichText::new("Remove").size(12.5)).clicked() {
                    click = Some(Click::Remove(action, old));
                }
            }
            return;
        }
        for (chord, is_lost) in &places {
            let text = RichText::new(chord.label()).size(12.5);
            if *is_lost {
                let button = egui::Button::new(text.color(CORAL).strikethrough()).stroke(Stroke::new(1.0, CORAL));
                let now = shortcuts
                    .action(*chord, false)
                    .or_else(|| shortcuts.action(*chord, true))
                    .map_or("something else", |a| a.spec().label);
                let tip = format!("Now does “{now}”. Click to choose another.");
                if ui.add(button).on_hover_text(tip).clicked() {
                    click = Some(Click::Listen(Listening { action, old: None, lost: Some(*chord) }));
                }
            } else if ui.button(text).on_hover_text("Click to change").clicked() {
                click = Some(Click::Listen(Listening { action, old: Some(*chord), lost: None }));
            }
        }
        if places.len() < MOST {
            let plus = egui::Button::new(RichText::new(icon::PLUS).size(12.0).color(MUTED)).frame(false);
            if ui.add(plus).on_hover_text("Add a shortcut").clicked() {
                click = Some(Click::Listen(Listening { action, old: None, lost: None }));
            }
        }
    });
    click
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chord(name: &str) -> Chord {
        Chord::parse(name).unwrap()
    }

    fn add(action: Action) -> Listening {
        Listening { action, old: None, lost: None }
    }

    fn change(action: Action, old: &str) -> Listening {
        Listening { action, old: Some(chord(old)), lost: None }
    }

    fn fill(action: Action, lost: &str) -> Listening {
        Listening { action, old: None, lost: Some(chord(lost)) }
    }

    /// Recording's row, lost places in brackets. By default "R Space Mod+R".
    fn recording(s: &Shortcuts, lost: &[Lost]) -> String {
        let name = |c: Chord| ["R", "Space", "Mod+R", "J", "G", "H"].into_iter().find(|n| chord(n) == c).unwrap();
        let place = |(c, is_lost)| if is_lost { format!("[{}]", name(c)) } else { name(c).to_string() };
        row(s, lost, Action::Record).into_iter().map(place).collect::<Vec<_>>().join(" ")
    }

    /// Hand over key presses one frame at a time, as the window does. None
    /// may be left for the rest of the app.
    fn press(changing: &mut Changing, s: &mut Shortcuts, keys: &[&str]) {
        for name in keys {
            let mut events = vec![key(name, false)];
            changing.hear(&mut events, s);
            assert_eq!(events, [], "{name}");
        }
    }

    fn key(name: &str, repeat: bool) -> Event {
        let Chord { key, ctrl, alt, shift, cmd } = chord(name);
        let modifiers = egui::Modifiers { ctrl, alt, shift, mac_cmd: cmd, command: false };
        Event::Key { key, physical_key: None, pressed: true, repeat, modifiers }
    }

    #[test]
    fn replacing_a_shortcut() {
        let (mut s, mut changing) = (Shortcuts::default(), Changing::default());
        changing.listen(change(Action::Record, "R"));
        assert!(changing.listening());
        press(&mut changing, &mut s, &["J"]);
        assert!(!changing.listening());
        assert_eq!(recording(&s, &changing.lost), "J Space Mod+R");
        assert_eq!((s.action(chord("J"), false), s.action(chord("R"), false)), (Some(Action::Record), None));
        // By one the action has already: the old one goes all the same.
        changing.listen(change(Action::Record, "J"));
        press(&mut changing, &mut s, &["Space"]);
        assert_eq!(recording(&s, &changing.lost), "Space Mod+R");
        assert_eq!(s.action(chord("J"), false), Some(Action::Rewind));
        // By itself.
        changing.listen(change(Action::Record, "Space"));
        press(&mut changing, &mut s, &["Space"]);
        assert_eq!(recording(&s, &changing.lost), "Space Mod+R");
        // One more.
        changing.listen(add(Action::Record));
        press(&mut changing, &mut s, &["G"]);
        assert_eq!(recording(&s, &changing.lost), "Space Mod+R G");
        assert_eq!(changing.lost.len(), 0);
    }

    #[test]
    fn taking_a_shortcut_from_another_action() {
        let taken = || {
            let (mut s, mut changing) = (Shortcuts::default(), Changing::default());
            changing.listen(change(Action::Mute, "A"));
            press(&mut changing, &mut s, &["R"]);
            assert_eq!(s.chords(Action::Mute), [chord("R")]);
            assert_eq!(s.action(chord("A"), false), None);
            assert_eq!(recording(&s, &changing.lost), "[R] Space Mod+R");
            (s, changing)
        };
        // Other keys fill the place it left.
        let (mut s, mut changing) = taken();
        changing.listen(fill(Action::Record, "R"));
        press(&mut changing, &mut s, &["G"]);
        assert_eq!(recording(&s, &changing.lost), "G Space Mod+R");
        assert_eq!(s.action(chord("R"), false), Some(Action::Mute));
        // It is taken back.
        let (mut s, mut changing) = taken();
        changing.listen(fill(Action::Record, "R"));
        press(&mut changing, &mut s, &["R"]);
        assert_eq!(recording(&s, &changing.lost), "R Space Mod+R");
        assert_eq!(s.chords(Action::Mute), []);
        // The other action goes back to its own.
        let (mut s, mut changing) = taken();
        changing.listen(change(Action::Mute, "R"));
        press(&mut changing, &mut s, &["A"]);
        assert_eq!(recording(&s, &changing.lost), "R Space Mod+R");
        assert!(!s.changed());
        // The other action lets go of it.
        let (mut s, mut changing) = taken();
        changing.listen(change(Action::Mute, "R"));
        changing.click(Click::Remove(Action::Mute, chord("R")), &mut s);
        assert!(!changing.listening());
        assert_eq!(recording(&s, &changing.lost), "R Space Mod+R");
        // Everything goes back.
        let (mut s, mut changing) = taken();
        changing.click(Click::Restore, &mut s);
        assert_eq!(recording(&s, &changing.lost), "R Space Mod+R");
        assert_eq!(s.chords(Action::Mute), [chord("A")]);
    }

    #[test]
    fn keys_that_cannot_be_used_are_refused_and_others_awaited() {
        let (mut s, mut changing) = (Shortcuts::default(), Changing::default());
        changing.listen(change(Action::Record, "R"));
        for refused in ["Tab", "Mod+Q"] {
            press(&mut changing, &mut s, &[refused]);
            assert_eq!(changing.refused, Some(chord(refused)));
            assert!(changing.listening());
            assert_eq!(s, Shortcuts::default());
        }
        // A key still held from before is no answer, and does nothing else.
        let mut held = vec![key("J", true)];
        changing.hear(&mut held, &mut s);
        assert_eq!(held, []);
        assert_eq!(changing.refused, Some(chord("Mod+Q")));
        press(&mut changing, &mut s, &["J"]);
        assert_eq!((changing.refused, changing.listening()), (None, false));
        assert_eq!(recording(&s, &changing.lost), "J Space Mod+R");
    }

    #[test]
    fn escape_cancels_and_changes_nothing() {
        let (mut s, mut changing) = (Shortcuts::default(), Changing::default());
        changing.listen(change(Action::Record, "R"));
        press(&mut changing, &mut s, &["Escape"]);
        assert!(!changing.listening());
        assert_eq!(s, Shortcuts::default());
        // Keys are the app's again.
        let mut events = vec![key("J", false)];
        changing.hear(&mut events, &mut s);
        assert_eq!(events, [key("J", false)]);
        assert_eq!(s, Shortcuts::default());
        // After keys that were refused.
        changing.listen(change(Action::Record, "R"));
        press(&mut changing, &mut s, &["Tab", "Escape"]);
        assert_eq!((changing.refused, changing.listening()), (None, false));
        assert_eq!(s, Shortcuts::default());
        // A lost place stays lost.
        changing.listen(add(Action::Mute));
        press(&mut changing, &mut s, &["Space"]);
        changing.listen(fill(Action::Record, "Space"));
        press(&mut changing, &mut s, &["Escape"]);
        assert_eq!(recording(&s, &changing.lost), "R [Space] Mod+R");
        assert_eq!(s.action(chord("Space"), false), Some(Action::Mute));
    }

    #[test]
    fn lost_places_keep_their_order_and_fill_in_any() {
        for (first, second) in [("R", "Space"), ("Space", "R")] {
            let (mut s, mut lost) = (Shortcuts::default(), Vec::new());
            give(&mut s, &mut lost, add(Action::Mute), chord(first));
            give(&mut s, &mut lost, add(Action::Mirror), chord(second));
            assert_eq!(recording(&s, &lost), "[R] [Space] Mod+R");
            give(&mut s, &mut lost, fill(Action::Record, "Space"), chord("G"));
            assert_eq!(recording(&s, &lost), "[R] G Mod+R");
            give(&mut s, &mut lost, fill(Action::Record, "R"), chord("H"));
            assert_eq!(recording(&s, &lost), "H G Mod+R");
            // Space also left the review player's row.
            assert_eq!(lost.len(), 1);
            assert_eq!(lost[0].action, Action::Review(shortcuts::ReviewCommand::TogglePlay));
        }
    }

    #[test]
    fn a_chord_that_comes_back_leaves_no_lost_place() {
        for let_go in [true, false] {
            let (mut s, mut lost) = (Shortcuts::default(), Vec::new());
            give(&mut s, &mut lost, change(Action::Mute, "A"), chord("R"));
            assert_eq!(recording(&s, &lost), "[R] Space Mod+R");
            if let_go {
                remove(&mut s, &mut lost, Action::Mute, chord("R"));
            } else {
                give(&mut s, &mut lost, change(Action::Mute, "R"), chord("G"));
            }
            assert_eq!(recording(&s, &lost), "R Space Mod+R");
            give(&mut s, &mut lost, change(Action::Record, "R"), chord("J"));
            assert_eq!(recording(&s, &lost), "J Space Mod+R");
        }
    }

    #[test]
    fn a_row_that_gets_shorter_keeps_its_lost_places() {
        let taken = || {
            let (mut s, mut lost) = (Shortcuts::default(), Vec::new());
            give(&mut s, &mut lost, add(Action::Mute), chord("Space"));
            assert_eq!(recording(&s, &lost), "R [Space] Mod+R");
            (s, lost)
        };
        let (mut s, mut lost) = taken();
        remove(&mut s, &mut lost, Action::Record, chord("R"));
        assert_eq!(recording(&s, &lost), "[Space] Mod+R");
        // Replaced by one it has already.
        let (mut s, mut lost) = taken();
        give(&mut s, &mut lost, change(Action::Record, "R"), chord("Mod+R"));
        assert_eq!(recording(&s, &lost), "[Space] Mod+R");
        // Its own chord moved to the lost place.
        let (mut s, mut lost) = taken();
        give(&mut s, &mut lost, fill(Action::Record, "Space"), chord("R"));
        assert_eq!(recording(&s, &lost), "R Mod+R");
        // Taken back.
        let (mut s, mut lost) = taken();
        give(&mut s, &mut lost, fill(Action::Record, "Space"), chord("Space"));
        assert_eq!(recording(&s, &lost), "R Space Mod+R");
        assert_eq!(s.chords(Action::Mute), [chord("A")]);
    }
}
