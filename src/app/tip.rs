//! The tooltips on the toolbar's icons: what the icon does, its keys drawn as
//! keycaps, and a quieter second line when there is more to say.

use egui::containers::Tooltip;

use super::*;

/// From the icon to its tooltip: past the dock's edge, with some air.
const GAP: f32 = 18.0;

pub(super) struct Tip<'a> {
    name: &'a str,
    keys: &'a [&'a str],
    /// Second line, in words.
    note: Option<&'a str>,
    /// Or as further keys, each with what it does.
    more: &'a [(&'a str, &'a str)],
    /// Second line on a greyed-out icon: what it waits for.
    disabled: &'a str,
    hidden: bool,
}

impl<'a> Tip<'a> {
    pub fn new(name: &'a str, keys: &'a [&'a str]) -> Self {
        Self { name, keys, note: None, more: &[], disabled: "Needs a live picture", hidden: false }
    }

    pub fn disabled(mut self, disabled: &'a str) -> Self {
        self.disabled = disabled;
        self
    }

    /// No tooltip while the panel it would cover is open.
    pub fn unless(mut self, hidden: bool) -> Self {
        self.hidden = hidden;
        self
    }

    pub fn note(mut self, note: &'a str) -> Self {
        self.note = Some(note);
        self
    }

    pub fn more(mut self, more: &'a [(&'a str, &'a str)]) -> Self {
        self.more = more;
        self
    }

    /// Shows the tooltip while the pointer rests on `resp`. `opacity` is that
    /// of the bar the icon sits in, so the two fade out together.
    pub fn show(&self, resp: &egui::Response, opacity: f32) {
        if self.hidden {
            return;
        }
        let enabled = resp.enabled();
        // A greyed-out icon is faded further than its bar. Its tooltip is not.
        let faded = if enabled { 1.0 } else { resp.ctx.global_style().visuals.disabled_alpha() };
        let opacity = (opacity / faded).min(1.0);
        let mut tip = if enabled { Tooltip::for_enabled(resp) } else { Tooltip::for_disabled(resp) };
        tip.popup = tip.popup.align(egui::RectAlign::TOP).gap(GAP).frame(egui::Frame::NONE);
        tip.show(|ui| {
            ui.multiply_opacity(opacity);
            ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
            frame().show(ui, |ui| {
                ui.spacing_mut().item_spacing = vec2(5.0, 7.0);
                ui.horizontal(|ui| {
                    ui.label(RichText::new(self.name).size(13.0).color(FG));
                    if !self.keys.is_empty() {
                        ui.add_space(5.0);
                    }
                    for key in self.keys {
                        keycap(ui, key);
                    }
                });
                let note = if enabled { self.note } else { Some(self.disabled) };
                if let Some(note) = note {
                    ui.label(RichText::new(note).size(11.5).color(MUTED));
                } else if !self.more.is_empty() {
                    ui.horizontal(|ui| {
                        for (i, (key, what)) in self.more.iter().enumerate() {
                            if i > 0 {
                                ui.add_space(6.0);
                            }
                            keycap(ui, key);
                            ui.label(RichText::new(*what).size(11.5).color(MUTED));
                        }
                    });
                }
            });
        });
    }
}

fn frame() -> egui::Frame {
    egui::Frame::new()
        .fill(PANEL.gamma_multiply(0.96))
        .stroke(Stroke::new(1.0, Color32::from_white_alpha(24)))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(egui::Margin::symmetric(12, 8))
        .shadow(egui::Shadow { offset: [0, 6], blur: 20, spread: 0, color: Color32::from_black_alpha(130) })
}

fn keycap(ui: &mut egui::Ui, key: &str) {
    let text = ui.painter().layout_no_wrap(key.to_owned(), FontId::proportional(11.0), FG.gamma_multiply(0.8));
    let size = vec2((text.size().x + 10.0).max(18.0), 18.0);
    let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
    let edge = Stroke::new(1.0, Color32::from_white_alpha(28));
    ui.painter().rect(rect, 5.0, Color32::from_white_alpha(14), edge, egui::StrokeKind::Inside);
    ui.painter().galley(rect.center() - text.size() / 2.0, text, FG);
}
