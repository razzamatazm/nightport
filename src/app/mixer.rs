//! The mixer over the toolbar's speaker: a fader for the game in the speakers
//! and one for the microphone in recordings. The game's fader never reaches a
//! file: recordings take the card's sound as it comes.

use egui::{pos2, Layout};

use super::settings_panel::mic_picker;
use super::*;
use crate::audio::meter_position;

const STRIP: f32 = 132.0;
const TRACK: f32 = 130.0;

impl App {
    pub(super) fn toggle_mixer(&mut self) {
        self.close_shortcuts();
        self.mixer_open = !self.mixer_open;
        self.settings_open = false;
    }

    /// Why the chosen microphone cannot be heard, if it cannot. Asks for
    /// access the first time a microphone is chosen.
    pub(super) fn mic_problem(&mut self) -> Option<String> {
        self.settings.mic_device.as_ref()?;
        let access = self.mic_permission();
        if access == Permission::NotDetermined && !self.mic_asked {
            self.mic_asked = true;
            self.ask_for_audio();
        }
        match access {
            Permission::Denied => Some(format!(
                "Microphone access is off. Allow {} under\n{}.",
                capture::ACCESS_NAME,
                capture::MICROPHONE_SETTINGS
            )),
            Permission::NotDetermined => Some("Waiting for microphone access.".to_string()),
            Permission::Granted if self.choice().mic.is_none() => Some("The webcam has no microphone.".to_string()),
            Permission::Granted => self.mic.error().map(str::to_string),
        }
    }

    /// With `click_closes`, a click anywhere off the panel closes it.
    pub(super) fn mixer(&mut self, ctx: &egui::Context, click_closes: bool) {
        let problem = self.mic_problem();
        let recording = self.recorder.elapsed().is_some();
        let left_out = recording && !self.mic.mixed_in();
        let webcam = self.choice().webcam_mic.map(|d| d.name.clone());
        let inputs = self.devices.audio.inputs.clone();
        // The game's meter shows what the speakers get.
        let heard = if self.settings.audio_on { self.level * self.settings.volume } else { 0.0 };
        let spoken = self.mic_level;
        let mute_keys = self.keys(Action::Mute);
        let s = &mut self.settings;

        let panel = egui::Area::new(egui::Id::unique("mixer"))
            .pivot(Align2::CENTER_BOTTOM)
            .fixed_pos(pos2(self.mixer_x, ctx.content_rect().bottom() - 84.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                panel_frame(1.0).inner_margin(egui::Margin::same(14)).show(ui, |ui| {
                    ui.set_width(STRIP * 2.0);
                    ui.spacing_mut().item_spacing = vec2(0.0, 6.0);
                    let strips = ui.horizontal_top(|ui| {
                        strip(ui, "GAME", "In your speakers", |ui| {
                            if fader(ui, &mut s.volume, 1.0, heard, s.audio_on) {
                                s.audio_on = true;
                            }
                            let glyph = if s.audio_on { icon::SPEAKER_HIGH } else { icon::SPEAKER_SLASH };
                            let name = if s.audio_on { "Mute" } else { "Unmute" };
                            if tool(ui, glyph, Tip::new(name, mute_keys), !s.audio_on, CORAL).clicked() {
                                s.audio_on = !s.audio_on;
                            }
                        });
                        ui.add_enabled_ui(s.mic_device.is_some(), |ui| {
                            strip(ui, "MIC", "In recordings", |ui| {
                                if fader(ui, &mut s.mic_gain, 2.0, spoken, s.mic_on) {
                                    s.mic_on = true;
                                }
                                let glyph = if s.mic_on { icon::MICROPHONE } else { icon::MICROPHONE_SLASH };
                                let tip = Tip::new(if s.mic_on { "Mute" } else { "Unmute" }, Vec::new());
                                if tool(ui, glyph, tip.disabled("Choose a mic below"), !s.mic_on, CORAL).clicked() {
                                    s.mic_on = !s.mic_on;
                                }
                            });
                        });
                    });
                    let area = strips.response.rect;
                    ui.painter().vline(area.center().x, area.y_range(), Stroke::new(1.0, BORDER));
                    ui.add_space(4.0);
                    // A recording keeps the microphone it began with.
                    ui.add_enabled_ui(!recording, |ui| {
                        mic_picker(ui, "mixer-mic", STRIP * 2.0, &mut s.mic_device, &inputs, webcam.as_deref());
                    });
                    let (note, color) = match problem {
                        Some(problem) => (problem, CORAL),
                        None if s.mic_device.is_some() && left_out => {
                            ("This recording began without the mic.".to_string(), CORAL)
                        }
                        None if recording => ("The mic can be changed after the recording.".to_string(), MUTED),
                        None => return,
                    };
                    ui.label(RichText::new(note).size(11.5).color(color));
                });
            });
        if click_closes && panel.response.clicked_elsewhere() {
            self.mixer_open = false;
        }
    }
}

fn strip(ui: &mut egui::Ui, name: &str, place: &str, content: impl FnOnce(&mut egui::Ui)) {
    ui.allocate_ui_with_layout(vec2(STRIP, 0.0), Layout::top_down(egui::Align::Center), |ui| {
        ui.set_width(STRIP);
        ui.label(RichText::new(name).size(10.5).color(FG).extra_letter_spacing(1.5));
        ui.label(RichText::new(place).size(11.5).color(MUTED));
        ui.add_space(4.0);
        content(ui);
    });
}

/// A vertical fader from 0 to `max` with a meter for `peak` beside it, and its
/// value below. Double-click puts it back to 100%. Returns true when moved.
fn fader(ui: &mut egui::Ui, value: &mut f32, max: f32, peak: f32, on: bool) -> bool {
    let (rect, resp) = ui.allocate_exact_size(vec2(64.0, TRACK + 14.0), Sense::click_and_drag());
    let track = Rect::from_center_size(rect.center(), vec2(4.0, TRACK));
    let mut moved = false;
    if resp.is_pointer_button_down_on() {
        if let Some(at) = resp.interact_pointer_pos() {
            *value = fader_value((track.bottom() - at.y) / TRACK, max);
            moved = true;
        }
    }
    if resp.double_clicked() {
        *value = 1.0;
        moved = true;
    }
    if resp.hovered() || resp.dragged() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeVertical);
    }

    let painter = ui.painter();
    let y = track.bottom() - (*value / max).clamp(0.0, 1.0) * TRACK;
    painter.rect_filled(track, 2.0, PANEL_2);
    let below = Rect::from_min_max(pos2(track.left(), y), track.max);
    painter.rect_filled(below, 2.0, if on { TEAL } else { MUTED.gamma_multiply(0.5) });
    if max > 1.0 {
        // Where the sound is left as it comes.
        let unity = track.bottom() - TRACK / max;
        painter.hline(track.left() - 12.0..=track.left() - 6.0, unity, Stroke::new(1.0, MUTED));
    }
    let meter = Rect::from_min_size(pos2(track.right() + 18.0, track.top()), vec2(4.0, TRACK));
    painter.rect_filled(meter, 2.0, PANEL_2);
    let loud = Rect::from_min_max(pos2(meter.left(), meter.bottom() - meter_position(peak) * TRACK), meter.max);
    painter.rect_filled(loud, 2.0, if peak >= 0.99 { CORAL } else { TEAL });
    let cap = Rect::from_center_size(pos2(track.center().x, y), vec2(24.0, 12.0));
    painter.rect(cap, 4.0, FG, Stroke::new(1.0, BG), egui::StrokeKind::Outside);
    painter.hline(cap.x_range().shrink(6.0), y, Stroke::new(1.0, MUTED));

    let text = if on { format!("{:.0}%", *value * 100.0) } else { "Muted".to_string() };
    ui.label(RichText::new(text).size(12.5).color(if on { FG } else { CORAL }));
    moved
}

/// The value `up` the track (0..1), held at 100% when close to it.
fn fader_value(up: f32, max: f32) -> f32 {
    let value = up.clamp(0.0, 1.0) * max;
    if (value - 1.0).abs() < 0.03 * max {
        1.0
    } else {
        value
    }
}

#[cfg(test)]
mod tests {
    use super::fader_value;

    #[test]
    fn a_fader_covers_its_range_and_catches_at_full() {
        assert_eq!(fader_value(-0.2, 2.0), 0.0);
        assert_eq!(fader_value(1.4, 2.0), 2.0);
        assert_eq!(fader_value(0.51, 2.0), 1.0);
        assert_eq!(fader_value(0.25, 2.0), 0.5);
        assert_eq!(fader_value(0.98, 1.0), 1.0);
        assert_eq!(fader_value(0.5, 1.0), 0.5);
    }
}
