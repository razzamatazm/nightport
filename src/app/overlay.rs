//! Everything drawn over the picture: idle screen, inset, bars, stats, toasts.

use super::*;

impl App {
    pub(super) fn idle_screen(&mut self, ui: &mut egui::Ui, full: Rect, state: &CaptureState) {
        ui.painter().rect_filled(full, 0.0, BG);
        let picture = self.choice().picture;
        let permission = self.camera_permission();
        let mut start = false;
        let mut area =
            ui.new_child(egui::UiBuilder::new().max_rect(Rect::from_center_size(full.center(), vec2(520.0, 300.0))));
        area.vertical_centered(|ui| {
            // The panels sit over this and are not quite opaque: what is
            // under them would show through their rows.
            if self.panel.is(Panel::Shortcuts) {
                return;
            }
            ui.label(RichText::new("NIGHTPORT").size(13.0).color(MUTED).extra_letter_spacing(3.0));
            ui.add_space(10.0);
            let (headline, detail) = match (&picture, state, permission) {
                (_, _, Permission::Denied) => (
                    "Camera access is off".to_string(),
                    format!("Allow {} under {}, then relaunch.", capture::ACCESS_NAME, capture::CAMERA_SETTINGS),
                ),
                (_, CaptureState::Failed(e), _) => ("Could not start capture".to_string(), e.clone()),
                (Some(_), CaptureState::Starting, _) => ("Starting…".to_string(), String::new()),
                (None, _, _) if self.settings.video_device.is_some() => (
                    "Waiting for your capture card".to_string(),
                    "Plug it back in, or pick another device in Settings.".to_string(),
                ),
                (None, _, _) if !self.devices.video.is_empty() => (
                    "No capture card found".to_string(),
                    "Plug one in, or pick another device in Settings.".to_string(),
                ),
                (None, _, _) => ("No capture device found".to_string(), "Plug in a capture card to begin.".to_string()),
                (Some(p), _, _) if self.want_running => (format!("Connecting to {}…", p.device.name), String::new()),
                (Some(p), _, _) => (
                    p.device.name.clone(),
                    format!("Ready at {} · {} fps", short_res(p.width, p.height), fps_label(p.fps)),
                ),
            };
            // Settings and the mixer leave room for the name above them.
            if self.panel.which().is_some() {
                return;
            }
            ui.label(RichText::new(headline).size(30.0).strong().color(FG));
            if !detail.is_empty() {
                ui.add_space(6.0);
                ui.label(RichText::new(detail).size(14.0).color(MUTED));
            }
            ui.add_space(22.0);
            if picture.is_some() && !self.want_running && permission != Permission::Denied {
                let button = egui::Button::new(
                    RichText::new(format!("{}  Start", icon::PLAY)).size(16.0).color(Color32::BLACK).strong(),
                )
                .fill(TEAL)
                .corner_radius(CornerRadius::same(12))
                .min_size(vec2(150.0, 44.0));
                start = ui.add(button).clicked();
                ui.add_space(14.0);
                let hints = [
                    (Action::Capture, "to start"),
                    (Action::Settings, "for settings"),
                    (Action::Fullscreen, "for full screen"),
                    (Action::Shortcuts, "for all shortcuts"),
                ];
                let hint = |(action, what)| {
                    let chord = self.settings.shortcuts.chords(action).first()?.label();
                    Some(format!("{chord} {what}"))
                };
                let text = hints.into_iter().filter_map(hint).collect::<Vec<_>>().join(" · ");
                ui.label(RichText::new(text).size(12.0).color(MUTED));
            }
        });
        if start {
            self.start_session();
        }
    }

    pub(super) fn paint_pip(
        &self,
        painter: &egui::Painter,
        picture: Rect,
        ppp: f32,
        [fx, fy, fw, fh]: [f32; 4],
    ) -> (Rect, Look) {
        let rect = snap(
            Rect::from_min_size(
                picture.min + vec2(fx * picture.width(), fy * picture.height()),
                vec2(fw * picture.width(), fh * picture.height()),
            ),
            ppp,
        );
        let look = self.pip_look(rect.width() / rect.height());
        let outline = Stroke::new(1.0, Color32::from_white_alpha(60));
        let painted = self.pip_src.paint(rect, ppp, &look);
        if look.round {
            let radius = rect.width().min(rect.height()) * 0.5;
            match painted {
                Some(cb) => drop(painter.add(cb)),
                None => drop(painter.circle_filled(rect.center(), radius, PANEL)),
            }
            painter.circle_stroke(rect.center(), radius + 0.5, outline);
        } else {
            match painted {
                Some(cb) => drop(painter.add(cb)),
                None => drop(painter.rect_filled(rect, 0.0, PANEL)),
            }
            painter.rect_stroke(rect, 0.0, outline, egui::StrokeKind::Outside);
        }
        (rect, look)
    }

    pub(super) fn draw_pip(&mut self, ui: &mut egui::Ui, picture: Rect, ppp: f32) {
        let fractions = self.pip_fractions();
        let (rect, look) = self.paint_pip(ui.painter(), picture, ppp, fractions);
        let [fx, fy, fw, fh] = fractions;
        let body = ui.interact(rect, ui.scope_id().with("pip"), Sense::click_and_drag());
        // Scroll or pinch over the inset to zoom into the camera's picture.
        if body.hovered() {
            let (scroll, pinch) = ui.input(|i| (i.smooth_scroll_delta.y, i.zoom_delta()));
            if scroll != 0.0 || pinch != 1.0 {
                let zoom = self.settings.pip_zoom * (scroll * 0.004).exp() * pinch;
                self.settings.pip_zoom = zoom.clamp(1.0, MAX_INSET_ZOOM);
            }
        }
        if body.double_clicked() {
            (self.settings.pip_zoom, self.settings.pip_pan_x, self.settings.pip_pan_y) = (1.0, 0.0, 0.0);
        }
        let reframing = ui.input(|i| i.modifiers.shift);
        if body.dragged() && reframing {
            // Shift-drag slides the camera's picture under the frame.
            if let Some((sw, sh)) = self.pip_src.size() {
                let [sx, sy, _, _] = video::crop_window(sw as f32 / sh as f32, look.cover, look.zoom, look.pan);
                let d = body.drag_delta();
                let flip = if look.mirror { 1.0 } else { -1.0 };
                if 1.0 - sx > 1e-3 {
                    let step = flip * d.x / rect.width() * sx * 2.0 / (1.0 - sx);
                    self.settings.pip_pan_x = (self.settings.pip_pan_x + step).clamp(-1.0, 1.0);
                }
                if 1.0 - sy > 1e-3 {
                    let step = -d.y / rect.height() * sy * 2.0 / (1.0 - sy);
                    self.settings.pip_pan_y = (self.settings.pip_pan_y + step).clamp(-1.0, 1.0);
                }
            }
        } else if body.dragged() {
            let d = body.drag_delta();
            self.settings.pip_x = (fx + d.x / picture.width()).clamp(0.0, 1.0 - fw);
            self.settings.pip_y = (fy + d.y / picture.height()).clamp(0.0, 1.0 - fh);
        }
        let grip = Rect::from_min_max(rect.max - Vec2::splat(18.0), rect.max);
        let handle = ui.interact(grip, ui.scope_id().with("pip-size"), Sense::drag());
        if handle.dragged() {
            if self.settings.pip_x < 0.0 {
                self.settings.pip_x = fx;
                self.settings.pip_y = fy;
            }
            let w = fw + handle.drag_delta().x / picture.width();
            self.settings.pip_w = w.min((1.0 - fx).min(0.6)).max(0.08);
        }
        if body.hovered() || handle.hovered() || handle.dragged() {
            ui.painter().text(
                grip.center(),
                Align2::CENTER_CENTER,
                icon::ARROWS_OUT_SIMPLE,
                FontId::proportional(14.0),
                Color32::from_white_alpha(200),
            );
        }
        if handle.hovered() || handle.dragged() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::ResizeNwSe);
        } else if body.hovered() {
            ui.ctx().set_cursor_icon(egui::CursorIcon::Grab);
        }
    }

    pub(super) fn top_bar(&mut self, ctx: &egui::Context, state: &CaptureState, alpha: f32) {
        egui::Area::new(egui::Id::unique("status"))
            .anchor(Align2::LEFT_TOP, vec2(14.0, 14.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                ui.set_opacity(alpha);
                panel_frame(alpha).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        #[cfg(windows)]
                        self.menu.button(ui);
                        let recording = self.recorder.elapsed();
                        let paused = self.recorder.paused();
                        let (dot, label) = match (state, recording) {
                            (_, Some(t)) => {
                                let word = if paused { "PAUSED" } else { "REC" };
                                (CORAL, format!("{word} {:02}:{:02}", t.as_secs() / 60, t.as_secs() % 60))
                            }
                            (CaptureState::Running(_), _) => (TEAL, "LIVE".into()),
                            (CaptureState::Starting, _) => (MUTED, "STARTING".into()),
                            _ => (MUTED, "IDLE".into()),
                        };
                        let (r, _) = ui.allocate_exact_size(Vec2::splat(8.0), Sense::hover());
                        if paused {
                            // Two bars in place of the dot.
                            for x in [-2.5, 2.5] {
                                let bar = Rect::from_center_size(r.center() + vec2(x, 0.0), vec2(2.5, 8.0));
                                ui.painter().rect_filled(bar, 0.5, dot);
                            }
                        } else {
                            ui.painter().circle_filled(r.center(), 4.0, dot);
                        }
                        ui.label(RichText::new(label).size(12.0).strong().color(FG));
                        if let CaptureState::Running(n) = state {
                            let name = self.choice().picture.map(|p| p.device.name.clone()).unwrap_or_default();
                            let measured = self.main.slot.measured_fps();
                            let fps = if measured > 1.0 { measured } else { n.fps };
                            ui.label(
                                RichText::new(format!("{name} · {} · {:.0} fps", short_res(n.width, n.height), fps))
                                    .size(12.0)
                                    .color(MUTED),
                            );
                        }
                    });
                });
            });

        egui::Area::new(egui::Id::unique("session"))
            .anchor(Align2::RIGHT_TOP, vec2(-14.0, 14.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                ui.set_opacity(alpha);
                if self.want_running {
                    let end = egui::Button::new(RichText::new(format!("{}  End", icon::X)).size(13.0).color(CORAL))
                        .fill(PANEL.gamma_multiply(0.94))
                        .stroke(Stroke::new(1.0, CORAL.gamma_multiply(0.6)))
                        .corner_radius(CornerRadius::same(12))
                        .min_size(vec2(74.0, 34.0));
                    if ui.add(end).clicked() {
                        self.end_session();
                    }
                }
            });
    }

    /// One of the dock's buttons: lit or greyed as its action stands, which a
    /// click runs.
    fn dock_button(
        &mut self,
        ui: &mut egui::Ui,
        app: &AppState,
        action: Action,
        glyph: &str,
        tint: Color32,
        tip: Tip,
    ) -> egui::Response {
        let now = action.now(app);
        let enabled = now.available != Available::No;
        let resp = ui.add_enabled_ui(enabled, |ui| tool(ui, glyph, tip, now.on, tint)).inner;
        if resp.clicked() {
            self.run(action, ui.ctx());
        }
        resp
    }

    pub(super) fn dock(&mut self, ctx: &egui::Context, live: bool, alpha: f32) {
        let app = self.action_state();
        egui::Area::new(egui::Id::unique("dock"))
            .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -16.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                ui.set_opacity(alpha);
                panel_frame(alpha).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        let tip = self.tip(Action::Settings, &app).unless(app.panel == Some(Panel::Settings));
                        let gear = self.dock_button(ui, &app, Action::Settings, icon::GEAR_SIX, TEAL, tip);
                        // The notice itself is in Settings.
                        if matches!(self.update_status(), Some(crate::updates::Status::Available(_))) {
                            ui.painter().circle_filled(gear.rect.right_top() + vec2(-9.0, 9.0), 3.5, TEAL);
                        }
                        // Open to use without a picture too: a microphone is best checked before the game.
                        let heard = live && !app.muted;
                        let glyph = if app.muted { icon::SPEAKER_SLASH } else { icon::SPEAKER_HIGH };
                        let sound = [Action::Mute, Action::VolumeUp, Action::VolumeDown].map(|a| (a, a.now(&app)));
                        let usable = sound.iter().filter(|(_, now)| now.available == Available::Yes);
                        let keys: Vec<_> = usable.map(|(action, now)| (*action, now.name)).collect();
                        let mixing = app.panel == Some(Panel::Mixer);
                        let tip = self.tip(Action::Mixer, &app).unless(mixing).more(self.tip_keys(&keys));
                        let resp = tool(ui, glyph, tip, mixing || heard, TEAL);
                        if heard {
                            // Thin level meter under the icon: proof that sound is arriving.
                            let r = resp.rect;
                            let track = Rect::from_min_size(
                                egui::pos2(r.left() + 8.0, r.bottom() - 5.0),
                                vec2(r.width() - 16.0, 2.0),
                            );
                            level_bar(ui.painter(), track, self.level);
                        }
                        if resp.clicked() {
                            self.run(Action::Mixer, ctx);
                        }

                        let tip = self.tip(Action::Mirror, &app).note("Flip image horizontally");
                        self.dock_button(ui, &app, Action::Mirror, icon::FLIP_HORIZONTAL, TEAL, tip);
                        let tip = self.tip(Action::Sharpen, &app);
                        self.dock_button(ui, &app, Action::Sharpen, icon::SPARKLE, TEAL, tip);
                        let tip = self.tip(Action::Crt, &app);
                        self.dock_button(ui, &app, Action::Crt, icon::TELEVISION_SIMPLE, TEAL, tip);
                        ui.add_space(6.0);

                        let tip = self.tip(Action::Screenshot, &app);
                        self.dock_button(ui, &app, Action::Screenshot, icon::CAMERA, TEAL, tip);
                        let glyph = if app.recording { icon::STOP_CIRCLE } else { icon::RECORD };
                        let tip = self.tip(Action::Record, &app);
                        self.dock_button(ui, &app, Action::Record, glyph, CORAL, tip);
                        let tip = self.tip(Action::Rewind, &app);
                        self.dock_button(ui, &app, Action::Rewind, icon::REWIND, TEAL, tip);
                        if app.replay_on {
                            let tip = self.tip(Action::SaveReplay(None), &app).more(self.tip_keys(&[
                                (Action::SaveReplay(Some(15)), "Last 15 s"),
                                (Action::SaveReplay(Some(30)), "30 s"),
                                (Action::SaveReplay(Some(60)), "60 s"),
                                (Action::SaveReplay(Some(120)), "120 s"),
                            ]));
                            let glyph = icon::CLOCK_COUNTER_CLOCKWISE;
                            self.dock_button(ui, &app, Action::SaveReplay(None), glyph, TEAL, tip);
                        }
                        if app.recording {
                            let glyph = if app.paused { icon::PLAY } else { icon::PAUSE };
                            let tip = self.tip(Action::Pause, &app);
                            self.dock_button(ui, &app, Action::Pause, glyph, CORAL, tip);
                        }
                        ui.add_space(6.0);

                        let tip = self.tip(Action::Inset, &app);
                        self.dock_button(ui, &app, Action::Inset, icon::PICTURE_IN_PICTURE, TEAL, tip);
                        let tip = self.tip(Action::Stats, &app);
                        self.dock_button(ui, &app, Action::Stats, icon::CHART_LINE, TEAL, tip);
                        let glyph = if app.fullscreen { icon::CORNERS_IN } else { icon::CORNERS_OUT };
                        let tip = self.tip(Action::Fullscreen, &app);
                        self.dock_button(ui, &app, Action::Fullscreen, glyph, TEAL, tip);
                        let tip = self.tip(Action::Shortcuts, &app);
                        self.dock_button(ui, &app, Action::Shortcuts, icon::KEYBOARD, TEAL, tip);
                    });
                });
            });
    }

    /// Asks once whether to look for a newer version every day. It sits above
    /// the dock and hides with it, so it never stays over the game, and makes
    /// way for the settings panel. Leaving it alone keeps the check off.
    pub(super) fn update_question(&mut self, ctx: &egui::Context, alpha: f32) {
        let can_update = self.updater.is_some() || self.test.as_ref().is_some_and(|test| test.script.update_ask);
        if !can_update || self.panel.which().is_some() || !self.settings.ask_about_updates() {
            return;
        }
        let mut answer = None;
        egui::Area::new(egui::Id::unique("update-question"))
            .anchor(Align2::CENTER_BOTTOM, vec2(0.0, -84.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                ui.set_opacity(alpha);
                panel_frame(alpha).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.set_min_height(26.0);
                        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                        ui.label(RichText::new("Check for new versions once a day?").size(13.0).color(FG));
                        ui.add_space(6.0);
                        if ui.button("Yes").clicked() {
                            answer = Some(true);
                        }
                        if ui.button("No thanks").clicked() {
                            answer = Some(false);
                        }
                    });
                });
            });
        if let Some(auto) = answer {
            self.settings.answer_updates(auto);
        }
    }

    pub(super) fn stats(&self, ctx: &egui::Context, state: &CaptureState) {
        let CaptureState::Running(n) = state else {
            return;
        };
        let slot = &self.main.slot;
        let mut lines =
            vec![format!("{}×{}  {:.2} fps  (asked {})", n.width, n.height, slot.measured_fps(), fps_label(n.fps))];
        if let Some(signal) = n.signal {
            lines.push(signal.label());
        }
        if let Some((matrix, levels, decoded)) = self.frame_info {
            let matrix = match matrix {
                ColorMatrix::Bt601 => "BT.601",
                ColorMatrix::Bt709 => "BT.709",
                ColorMatrix::Bt2020 => "BT.2020",
            };
            let levels = match levels {
                Levels::Full => "full range",
                Levels::Limited => "limited range",
                Levels::LimitedTwice => "limited range, decoder squeeze undone",
            };
            lines.push(format!("{matrix}  {levels}{}", if decoded { "  (system-decoded)" } else { "" }));
        }
        lines.push(format!(
            "frames {}  dropped {}  wait {:.1} ms  upload {:.1} ms",
            slot.stats.frames.load(std::sync::atomic::Ordering::Relaxed),
            slot.stats.dropped.load(std::sync::atomic::Ordering::Relaxed),
            self.render_delay_ms,
            self.upload_ms
        ));
        if let Some(held) = self.recorder.replay_held() {
            let count = |c: &std::sync::atomic::AtomicU32| c.load(std::sync::atomic::Ordering::Relaxed);
            lines.push(format!(
                "replay {:.0} s held  {:.0} MB  skipped {}",
                held.seconds,
                held.bytes as f64 / 1e6,
                count(&self.recorder.replay_skipped)
            ));
        }
        match &self.monitor {
            monitor::Monitoring::Playing(_, m) => lines.push(format!(
                "audio buffer {:.1} ms  path ≈ {:.0} ms  underruns {}",
                self.audio_shared.buffered_ms(),
                m.nominal_latency_ms,
                self.audio_shared.underruns.load(std::sync::atomic::Ordering::Relaxed)
            )),
            monitor::Monitoring::Retry { error, .. } => lines.push(format!("audio: {error}")),
            monitor::Monitoring::Off => lines.push("audio: no input for this device".into()),
        }
        egui::Area::new(egui::Id::unique("stats"))
            .anchor(Align2::LEFT_TOP, vec2(14.0, 62.0))
            .order(egui::Order::Foreground)
            .interactable(false)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(Color32::from_black_alpha(170))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(egui::Margin::symmetric(10, 8))
                    .show(ui, |ui| {
                        ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                        for line in lines {
                            ui.label(RichText::new(line).font(FontId::monospace(11.5)).color(FG));
                        }
                    });
            });
    }

    pub(super) fn toast_ui(&mut self, ctx: &egui::Context) {
        let Some(toast) = &self.toast else {
            return;
        };
        if toast.at.elapsed() > Duration::from_secs(5) {
            self.toast = None;
            return;
        }
        let mut reveal = None;
        egui::Area::new(egui::Id::unique("toast"))
            .anchor(Align2::RIGHT_TOP, vec2(-14.0, 60.0))
            .order(egui::Order::Tooltip)
            .show(ctx, |ui| {
                panel_frame(1.0).show(ui, |ui| {
                    ui.horizontal(|ui| {
                        let color = if toast.error { CORAL } else { FG };
                        ui.label(RichText::new(&toast.text).size(12.5).color(color));
                        if let Some(path) = &toast.path {
                            if ui.link(RichText::new("Show").size(12.5)).clicked() {
                                reveal = Some(path.clone());
                            }
                        }
                    });
                });
            });
        if let Some(path) = reveal {
            crate::folder::reveal(&path);
        }
    }
}
