//! The keyboard shortcuts panel: every shortcut, each one changed by
//! clicking it and pressing the new keys.

use egui::{vec2, Align2, FontId, RichText, Sense, Stroke};
use egui_phosphor::regular as icon;

use super::settings_panel::section;
use super::{panel_frame, App, FG, MUTED, TEAL};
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
}

enum Click {
    Listen(Listening),
    Remove(Action, Chord),
    Restore,
}

impl App {
    pub(super) fn toggle_shortcuts(&mut self) {
        let open = !self.shortcuts_open;
        (self.settings_open, self.mixer_open) = (false, false);
        self.close_shortcuts();
        self.shortcuts_open = open;
    }

    pub(super) fn close_shortcuts(&mut self) {
        self.shortcuts_open = false;
        self.listening = None;
        self.shortcut_note = None;
    }

    /// Take the keys pressed as the shortcut the panel is waiting for.
    pub(super) fn hear_shortcut(&mut self, ctx: &egui::Context, listening: Listening) {
        // Keys move the focus between controls before they get here.
        ctx.memory_mut(|m| {
            m.move_focus(egui::FocusDirection::None);
            if let Some(id) = m.focused() {
                m.surrender_focus(id);
            }
        });
        let Some(heard) = ctx.input_mut(|i| shortcuts::listen(&mut i.events)) else {
            return;
        };
        self.shortcut_note = None;
        match heard {
            Heard::Cancel => self.listening = None,
            // Keeps waiting for another.
            Heard::Refused(why) => self.shortcut_note = Some(why),
            Heard::Chord(chord) => {
                self.listening = None;
                if let Some(from) = self.settings.shortcuts.assign(listening.action, listening.old, chord) {
                    self.shortcut_note = Some(format!("{} was taken from “{}”.", chord.label(), from.spec().label));
                }
            }
        }
    }

    pub(super) fn shortcuts_window(&mut self, ctx: &egui::Context) {
        let area = ctx.content_rect();
        let max_height = (area.height() - 130.0).max(160.0);
        let wide = area.width() >= 2.0 * COLUMN + GAP + 60.0;
        let shortcuts = &self.settings.shortcuts;
        let listening = self.listening;
        let mut click = None;
        egui::Area::new(egui::Id::unique("shortcuts"))
            .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -84.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                panel_frame(1.0).inner_margin(egui::Margin::same(16)).show(ui, |ui| {
                    let scroll = egui::ScrollArea::vertical().max_height(max_height).min_scrolled_height(max_height);
                    scroll.show(ui, |ui| {
                        ui.spacing_mut().item_spacing = vec2(6.0, 4.0);
                        ui.set_width(if wide { 2.0 * COLUMN + GAP } else { COLUMN });
                        ui.label(RichText::new("Keyboard shortcuts").size(15.0).strong().color(FG));
                        let (note, color) = match (&self.shortcut_note, listening) {
                            (Some(note), _) => (note.as_str(), TEAL),
                            (None, Some(_)) => ("Press the new keys, or Esc to leave it as it was.", MUTED),
                            (None, None) => ("Click a shortcut to change it, or + to add one.", MUTED),
                        };
                        ui.label(RichText::new(note).size(12.0).color(color));

                        let mut groups = |ui: &mut egui::Ui, groups: [Group; 2]| {
                            for group in groups {
                                section(ui, group.title());
                                for spec in ALL.iter().filter(|s| s.group == group) {
                                    let waits = listening.filter(|l| l.action == spec.action);
                                    if let Some(c) = shortcut_row(ui, spec.action, shortcuts, waits) {
                                        click = Some(c);
                                    }
                                }
                            }
                        };
                        let (left, right) = ([Group::General, Group::Recording], [Group::Picture, Group::Sound]);
                        if wide {
                            ui.spacing_mut().item_spacing.x = GAP;
                            ui.columns_const(|[a, b]| {
                                for ui in [&mut *a, &mut *b] {
                                    ui.spacing_mut().item_spacing.x = 6.0;
                                }
                                groups(a, left);
                                groups(b, right);
                            });
                        } else {
                            groups(ui, left);
                            groups(ui, right);
                        }

                        ui.add_space(8.0);
                        let quit = if cfg!(target_os = "macos") {
                            format!("{0}Q and {0}W", icon::COMMAND)
                        } else {
                            "Ctrl+Q and Ctrl+W".to_string()
                        };
                        let fixed = format!("Always the same: Esc closes a panel or leaves full screen, {quit} quit.");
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
            Some(click) => {
                self.shortcut_note = None;
                self.listening = None;
                match click {
                    Click::Listen(listening) => self.listening = Some(listening),
                    Click::Remove(action, chord) => self.settings.shortcuts.remove(action, chord),
                    Click::Restore => self.settings.shortcuts.restore(),
                }
            }
            // A click anywhere else gives up waiting.
            None if ctx.input(|i| i.pointer.any_click()) => self.listening = None,
            None => {}
        }
    }
}

fn shortcut_row(
    ui: &mut egui::Ui,
    action: Action,
    shortcuts: &Shortcuts,
    listening: Option<Listening>,
) -> Option<Click> {
    let mut click = None;
    let chords = shortcuts.chords(action);
    ui.horizontal(|ui| {
        let (rect, _) = ui.allocate_exact_size(vec2(160.0, 24.0), Sense::hover());
        let label = action.spec().label;
        ui.painter().text(rect.left_center(), Align2::LEFT_CENTER, label, FontId::proportional(13.0), FG);
        let waiting = |ui: &mut egui::Ui| {
            let text = RichText::new("Press keys…").size(12.5).color(TEAL);
            ui.add(egui::Button::new(text).stroke(Stroke::new(1.0, TEAL))).clicked()
        };
        // The row that waits shows nothing else: with all its chords it would
        // run into the next column.
        for chord in chords.iter().filter(|c| listening.is_none_or(|l| l.old == Some(**c))) {
            let this = Listening { action, old: Some(*chord) };
            if listening == Some(this) {
                if waiting(ui) {
                    click = Some(Click::Listen(this));
                }
                if ui.button(RichText::new("Remove").size(12.5)).clicked() {
                    click = Some(Click::Remove(action, *chord));
                }
            } else if ui.button(RichText::new(chord.label()).size(12.5)).on_hover_text("Click to change").clicked() {
                click = Some(Click::Listen(this));
            }
        }
        let more = Listening { action, old: None };
        if listening == Some(more) {
            if waiting(ui) {
                click = Some(Click::Listen(more));
            }
        } else if listening.is_none() && chords.len() < MOST {
            let plus = egui::Button::new(RichText::new(icon::PLUS).size(12.0).color(MUTED)).frame(false);
            if ui.add(plus).on_hover_text("Add a shortcut").clicked() {
                click = Some(Click::Listen(more));
            }
        }
    });
    click
}
