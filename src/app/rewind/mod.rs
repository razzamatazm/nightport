//! Review a snapshot while capture, recording and the rolling buffer continue.
use super::*;
mod media;
use media::{Movie, Pictures};

#[derive(Default)]
pub(super) struct Rewind {
    pending: Option<Receiver<Result<Arc<Movie>, String>>>,
    player: Option<Player>,
    hidden: bool,
    corner: Option<Vec2>,
    export: Option<std::thread::JoinHandle<()>>,
    audio_jobs: Vec<std::thread::JoinHandle<()>>,
}
impl Rewind {
    pub fn active(&self) -> bool {
        self.pending.is_some() || self.player.is_some()
    }
    pub fn saving(&self) -> bool {
        self.export.as_ref().is_some_and(|h| !h.is_finished())
    }
    pub fn finish(&mut self) {
        for job in self.audio_jobs.drain(..) {
            let _ = job.join();
        }
        if let Some(h) = self.export.take() {
            let _ = h.join();
        }
    }
}

struct Player {
    movie: Arc<Movie>,
    pictures: Pictures,
    texture: Option<egui::TextureHandle>,
    sound: Receiver<Vec<u8>>,
    timeline: Timeline,
    last: Instant,
    drag: Option<Key>,
}
struct Timeline {
    length: f64,
    frame: f64,
    pos: f64,
    start: Option<f64>,
    end: Option<f64>,
    playing: bool,
    preview: bool,
    rate: f64,
}
impl Timeline {
    fn new(length: f64, fps: f64) -> Self {
        Self {
            length,
            frame: 1. / fps,
            pos: (length - 10.).max(0.),
            start: None,
            end: None,
            playing: false,
            preview: false,
            rate: 1.,
        }
    }
    fn range(&self) -> (f64, f64) {
        let end = self.end.unwrap_or(self.pos);
        let start = self.start.unwrap_or((end - 15.).max(0.));
        (start, end.max(start))
    }
    fn seek(&mut self, t: f64) {
        self.pos = t.clamp(0., self.length);
        self.playing = false;
        self.preview = false;
    }
    fn advance(&mut self, dt: f64) {
        if self.playing {
            let limit = if self.preview { self.range().1 } else { self.length };
            self.pos += dt * self.rate;
            if self.pos >= limit {
                self.seek(limit)
            }
        }
    }
    fn key(&mut self, key: Key) {
        use Key::*;
        match key {
            ArrowLeft | J => self.seek(self.pos - 10.),
            ArrowRight => self.seek(self.pos + 10.),
            Comma => self.seek(self.pos - self.frame),
            Period => self.seek(self.pos + self.frame),
            Space => {
                if self.pos >= self.length {
                    self.seek(0.)
                }
                self.playing = !self.playing;
            }
            I => {
                self.seek(self.pos);
                self.start = Some(self.pos);
                if self.end.is_some_and(|e| e <= self.pos) {
                    self.end = None
                }
            }
            O if self.pos > self.range().0 => {
                self.seek(self.pos);
                self.start = Some(self.range().0);
                self.end = Some(self.pos);
            }
            X => {
                self.start = None;
                self.end = None;
                self.preview = false;
            }
            V => {
                let (a, b) = self.range();
                if self.preview {
                    self.seek(self.pos)
                } else if b - a >= self.frame - 1e-6 {
                    self.start = Some(a);
                    self.end = Some(b);
                    self.pos = a;
                    self.playing = true;
                    self.preview = true;
                }
            }
            _ => {}
        }
    }
}
impl App {
    pub(super) fn open_rewind(&mut self, ctx: &egui::Context) {
        if self.rewind.active() {
            return;
        }
        let Some(opts) = self.replay_set.as_ref() else {
            self.notify("Turn on Instant replay in Settings → Recording first.", None, false);
            return;
        };
        let Some((w, h)) = self.main_src.size() else { return };
        let aspect = opts.display_aspect.unwrap_or(w as f64 / h as f64);
        let width = w.min(1280) as usize;
        let size = [width, ((width as f64 / aspect).round() as usize).clamp(1, 1440)];
        let fps = opts.fps.clamp(1., 240.);
        let dir = match tempfile::Builder::new().prefix("nightport-rewind-").tempdir() {
            Ok(d) => d,
            Err(e) => {
                self.notify(e.to_string(), None, true);
                return;
            }
        };
        let executable = match media::executable(&dir) {
            Ok(path) => path,
            Err(e) => {
                self.notify(e, None, true);
                return;
            }
        };
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        match self.recorder.save_replay(None, dir.path().join("buffer.mp4"), move |result| {
            let _ = tx.send(result.map(|(_, seconds)| Arc::new(Movie { dir, seconds, fps, size, executable })));
            ctx.request_repaint();
        }) {
            Ok(()) => self.rewind.pending = Some(rx),
            Err(e) => self.notify(e, None, false),
        }
    }
    pub(super) fn leave_rewind(&mut self) {
        if self.rewind.active() {
            self.rewind.pending = None;
            *self.audio_shared.playback.lock() = None;
            self.rewind.player = None;
        }
    }
    pub(super) fn poll_rewind(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.rewind.pending else { return };
        let Ok(result) = rx.try_recv() else { return };
        self.rewind.pending = None;
        match result {
            Err(e) => self.notify(e, None, true),
            Ok(movie) => {
                let (tx, sound) = channel();
                let source = movie.clone();
                self.rewind.audio_jobs.retain(|job| !job.is_finished());
                self.rewind.audio_jobs.push(std::thread::spawn(move || {
                    let _ = tx.send(source.sound());
                }));
                *self.audio_shared.playback.lock() = Some(Default::default());
                self.rewind.player = Some(Player {
                    timeline: Timeline::new(movie.seconds, movie.fps),
                    pictures: Pictures::new(movie.clone(), ctx.clone()),
                    movie,
                    sound,
                    texture: None,
                    last: Instant::now(),
                    drag: None,
                })
            }
        }
    }
    pub(super) fn rewind_key(&mut self, ctx: &egui::Context, key: Key, repeat: bool) -> bool {
        use Key::*;
        if !self.rewind.active() {
            if matches!(key, ArrowLeft | J)
                && self.settings.shortcuts.action(Chord::new(key, egui::Modifiers::NONE)).is_none()
            {
                if !repeat {
                    self.open_rewind(ctx)
                }
                return true;
            }
            return false;
        }
        if !matches!(key, Escape | Space | ArrowLeft | ArrowRight | J | I | O | X | V | L | Comma | Period) {
            return false;
        }
        if repeat && !matches!(key, Comma | Period | ArrowLeft | ArrowRight) {
            return true;
        }
        match key {
            Escape => self.leave_rewind(),
            L => self.rewind.hidden = !self.rewind.hidden,
            _ => {
                if let Some(p) = &mut self.rewind.player {
                    p.timeline.key(key)
                }
            }
        }
        true
    }
    fn export_clip(&mut self, ctx: &egui::Context) {
        if self.rewind.saving() {
            return;
        }
        let Some(p) = &self.rewind.player else { return };
        let (a, b) = p.timeline.range();
        let movie = p.movie.clone();
        let settings::SaveDir { path: dir, unavailable: instead_of } =
            settings::movies_dir(self.settings.recordings_dir.as_deref());
        let (path, claim) = match saving::movie(&dir, &format!("Nightport Clip {}", settings::stamp())) {
            Ok(output) => output,
            Err(e) => {
                self.notify(e.to_string(), None, true);
                return;
            }
        };
        let tx = self.events_tx.clone();
        let ctx = ctx.clone();
        self.rewind.export = Some(std::thread::spawn(move || {
            let event = match movie.export(a, b, &path) {
                Ok(()) => Event::Saved { path, instead_of },
                Err(e) => Event::Failed(format!("Clip failed: {e}")),
            };
            drop(claim);
            let _ = tx.send(event);
            ctx.request_repaint();
        }));
    }
}

const GOLD: Color32 = Color32::from_rgb(255, 207, 132);
fn chip(ui: &egui::Ui, id: &str, rect: Rect, text: &str, color: Color32) -> bool {
    let r = ui.interact(rect, ui.scope_id().with(id), Sense::click());
    let primary = id == "save" && color == TEAL;
    let color = if primary { PANEL } else { color };
    ui.painter().rect_filled(
        rect,
        9.,
        if primary {
            TEAL
        } else if r.hovered() {
            BORDER
        } else {
            PANEL_2
        },
    );
    ui.painter().text(rect.center(), Align2::CENTER_CENTER, text, FontId::proportional(14.), color);
    r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked()
}
fn clock(seconds: f64) -> String {
    let s = seconds.max(0.) as u32;
    format!("{}:{:02}", s / 60, s % 60)
}

impl Player {
    fn track(&mut self, ui: &egui::Ui, r: Rect) {
        let t = &mut self.timeline;
        let (a, b) = t.range();
        let x = |v: f64| r.left() + r.width() * (v / t.length) as f32;
        let (left, right, head) = (x(a), x(b), x(t.pos));
        let y = r.center().y;
        let painter = ui.painter();
        painter.rect_filled(r.shrink2(vec2(0., 10.)), 3., BORDER);
        painter.rect_filled(
            Rect::from_min_max(r.left_top() + vec2(0., 10.), egui::pos2(head, r.bottom() - 10.)),
            3.,
            TEAL,
        );
        painter.rect_filled(
            Rect::from_min_max(egui::pos2(left, y - 8.), egui::pos2(right, y + 8.)),
            0.,
            GOLD.gamma_multiply(0.45),
        );
        for edge in [left - 3., right + 3.] {
            painter.rect_filled(Rect::from_center_size(egui::pos2(edge, y), vec2(6., 22.)), 2., GOLD);
        }
        painter.circle_filled(egui::pos2(head, y), 4., FG);
        let response = ui
            .interact(r.expand(9.), ui.scope_id().with("timeline"), Sense::click_and_drag())
            .on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
        if response.drag_started() {
            let origin = ui.input(|i| i.pointer.press_origin()).unwrap_or_default().x;
            self.drag = if (origin - left + 4.).abs() < 7. && origin < left + 1. {
                Some(Key::I)
            } else if (origin - right - 4.).abs() < 7. {
                Some(Key::O)
            } else {
                None
            };
            if self.drag.is_some() {
                t.start = Some(a);
                t.end = Some(b)
            }
        }
        if let Some(point) = response.interact_pointer_pos().filter(|_| response.clicked() || response.dragged()) {
            let v = ((point.x - r.left()) / r.width()).clamp(0., 1.) as f64 * t.length;
            match self.drag {
                Some(Key::I) => {
                    t.seek(v.min(b - t.frame));
                    t.start = Some(t.pos);
                }
                Some(Key::O) => {
                    t.seek(v.max(a + t.frame));
                    t.end = Some(t.pos);
                }
                _ => t.seek(v),
            }
        }
        if !response.dragged() {
            self.drag = None;
        }
    }
    fn deck(&mut self, ui: &egui::Ui, r: Rect, saving: bool) -> bool {
        let paint = ui.painter();
        paint.rect_filled(r, 14., Color32::from_black_alpha(229));
        let line = Rect::from_min_max(r.min + vec2(66., 9.), r.right_top() + vec2(-58., 34.));
        paint.text(
            line.left_center() - vec2(15., 0.),
            Align2::RIGHT_CENTER,
            format!("−{}", clock(self.timeline.length)),
            FontId::proportional(13.),
            MUTED,
        );
        paint.text(line.right_center() + vec2(15., 0.), Align2::LEFT_CENTER, "End", FontId::proportional(13.), MUTED);
        self.track(ui, line);
        let t = &mut self.timeline;
        let mut x = r.left() + 12.;
        let mut button = |id: &str, text: &str, w: f32, color: Color32| {
            let rect = Rect::from_min_size(egui::pos2(x, r.bottom() - 42.), vec2(w, 31.));
            x += w + 6.;
            chip(ui, id, rect, text, color)
        };
        if button("back", "−10", 44., FG) {
            t.key(Key::ArrowLeft)
        }
        if button("play", if t.playing { "Pause" } else { "Play" }, 52., FG) {
            t.key(Key::Space)
        }
        if button("next", "+10", 44., FG) {
            t.key(Key::ArrowRight)
        }
        if button("rate", &format!("{}×", t.rate), 52., FG) {
            t.rate = if t.rate >= 2. { 0.25 } else { t.rate * 2. }
        }
        if button("in", "Mark In", 65., if t.start.is_some() { GOLD } else { FG }) {
            t.key(Key::I)
        }
        if button("out", "Mark Out", 74., if t.end.is_some() { GOLD } else { FG }) {
            t.key(Key::O)
        }
        let (a, b) = t.range();
        let valid = b - a >= t.frame - 1e-6;
        if button("preview", if t.preview { "Stop" } else { "Preview" }, 68., if valid { FG } else { MUTED }) {
            t.key(Key::V)
        }
        if button("clear", "Clear", 48., MUTED) {
            t.key(Key::X)
        }
        let label = if saving { "Saving…".to_owned() } else { format!("Save {:.2}s", b - a) };
        button("save", &label, 96., if valid && !saving { TEAL } else { MUTED }) && valid && !saving
    }
}

impl App {
    pub(super) fn rewind_ui(&mut self, ui: &egui::Ui, full: Rect, ppp: f32) {
        let ctx = ui.ctx();
        let back = Rect::from_min_size(full.right_top() + vec2(-135., 14.), vec2(120., 32.));
        if ui
            .interact(back, ui.scope_id().with("return"), Sense::click())
            .on_hover_cursor(egui::CursorIcon::PointingHand)
            .clicked()
        {
            self.leave_rewind();
            return;
        }
        let draw_return = || {
            ui.painter().rect_filled(back, 9., PANEL_2);
            ui.painter().text(back.center(), Align2::CENTER_CENTER, "Go live   Esc", FontId::proportional(14.), TEAL);
        };
        let saving = self.rewind.saving();
        let Some(p) = &mut self.rewind.player else {
            if let Some(cb) = self.main_src.paint(self.video_rect, ppp, &self.look()) {
                ui.painter().add(cb);
            }
            draw_return();
            let wait = Rect::from_center_size(full.center_bottom() - vec2(0., 48.), vec2(200., 44.));
            ui.painter().rect_filled(wait, 12., PANEL);
            ui.painter().text(wait.center(), Align2::CENTER_CENTER, "Preparing replay…", FontId::proportional(18.), FG);
            return;
        };
        let dt = p.last.elapsed().as_secs_f64();
        p.last = Instant::now();
        let t = &mut p.timeline;
        if p.texture.is_some() {
            t.advance(dt);
        }
        let frame = (t.pos.min((t.length - t.frame).max(0.)) * p.movie.fps).round() as u64;
        if let Some(result) = p.pictures.picture(frame) {
            match result {
                Ok(image) => {
                    if let Some(texture) = &mut p.texture {
                        texture.set(image, egui::TextureOptions::LINEAR)
                    } else {
                        p.texture = Some(ctx.load_texture("rewind", image, egui::TextureOptions::LINEAR))
                    }
                }
                Err(e) => {
                    self.leave_rewind();
                    self.notify(e, None, true);
                    return;
                }
            }
        }
        let aspect = p.movie.size[0] as f32 / p.movie.size[1] as f32;
        if let Some(texture) = &p.texture {
            ui.painter().image(
                texture.id(),
                fit(full, aspect),
                Rect::from_min_max(egui::Pos2::ZERO, egui::pos2(1., 1.)),
                Color32::WHITE,
            );
        }
        if let Some(sound) = self.audio_shared.playback.lock().as_mut() {
            if let Ok(pcm) = p.sound.try_recv() {
                sound.pcm = pcm
            }
            if (sound.seconds - t.pos).abs() > 0.065 || !t.playing {
                sound.seconds = t.pos
            }
            sound.speed = if t.playing && p.texture.is_some() { t.rate } else { 0. };
        }
        if t.playing {
            ctx.request_repaint();
        }
        if self.recorder.elapsed().is_some() {
            let status = if self.recorder.paused() { "REC PAUSED" } else { "REC LIVE" };
            let badge = Rect::from_min_size(full.min + vec2(170., 14.), vec2(110., 32.));
            ui.painter().rect_filled(badge, 12., PANEL);
            ui.painter().text(badge.center(), Align2::CENTER_CENTER, status, FontId::proportional(14.), CORAL);
        }
        let label = Rect::from_min_size(full.min + vec2(15., 14.), vec2(148., 32.));
        ui.painter().rect_filled(label, 12., PANEL);
        ui.painter().text(
            label.center(),
            Align2::CENTER_CENTER,
            format!("REPLAY    −{}", clock(t.length - t.pos)),
            FontId::proportional(14.),
            TEAL,
        );
        let deck = Rect::from_center_size(full.center_bottom() - vec2(0., 55.), vec2(614., 86.));
        let save = p.deck(ui, deck, saving);
        if self.rewind.hidden {
            if chip(ui, "restore", back.translate(vec2(0., 40.)), "Show live view", TEAL) {
                self.rewind.hidden = false
            }
        } else {
            let bounds = Rect::from_min_max(
                full.min + vec2(14., 56.),
                full.right_top() + vec2(-14., deck.top() - full.top() - 12.),
            );
            let size = fit(
                Rect::from_min_size(bounds.min, vec2((full.width() * 0.23).clamp(140., 360.), bounds.height() * 0.8)),
                aspect,
            )
            .size();
            let span = (bounds.size() - size).max(Vec2::splat(1.));
            let corner = self.rewind.corner.get_or_insert(vec2(1., 0.));
            let rect = snap(Rect::from_min_size(bounds.min + span * *corner, size), ppp);
            let drag = ui
                .interact(rect, ui.scope_id().with("live monitor"), Sense::drag())
                .on_hover_cursor(egui::CursorIcon::Grab);
            *corner = (*corner + drag.drag_delta() / span).clamp(Vec2::ZERO, Vec2::splat(1.));
            ui.painter().rect_filled(rect.expand(3.), 4., PANEL);
            if let Some(cb) = self.main_src.paint(rect, ppp, &self.look()) {
                ui.painter().add(cb);
            }
            let tag = Rect::from_min_size(rect.min + vec2(5., 5.), vec2(54., 22.));
            ui.painter().rect_filled(tag, 8., PANEL);
            ui.painter().circle_filled(tag.left_center() + vec2(10., 0.), 3., TEAL);
            ui.painter().text(
                tag.center() + vec2(5., 0.),
                Align2::CENTER_CENTER,
                "LIVE",
                FontId::proportional(12.),
                TEAL,
            );
            if chip(ui, "hide", Rect::from_min_size(rect.right_top() + vec2(-29., 5.), Vec2::splat(24.)), icon::X, FG) {
                self.rewind.hidden = true
            }
        }
        // Drawn last so the full-size replay cannot cover the control.
        draw_return();
        if save {
            self.export_clip(ctx)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preview_holds_both_ends_after_a_seek_and_stops_at_out() {
        let mut t = Timeline::new(120., 60.);
        t.seek(23.);
        t.key(Key::I);
        t.seek(87.);
        t.key(Key::O);
        t.seek(104.);
        assert_eq!(t.range(), (23., 87.));
        t.key(Key::V);
        assert_eq!(t.pos, 23.);
        t.rate = 0.5;
        t.advance(64.);
        assert_eq!(t.pos, 55.);
        t.advance(66.);
        assert_eq!(t.pos, 87.);
        assert!(!t.playing);
        t.key(Key::X);
        assert_eq!(t.range(), (72., 87.));
    }

    #[test]
    fn stepping_stays_in_bounds_and_replacing_in_clears_an_earlier_out() {
        let mut t = Timeline::new(6., 30.);
        t.key(Key::Comma);
        assert_eq!(t.pos, 0.);
        t.key(Key::Period);
        assert_eq!(t.pos, 1. / 30.);
        t.key(Key::O);
        t.key(Key::ArrowRight);
        assert_eq!(t.pos, 6.);
        t.key(Key::I);
        assert_eq!(t.end, None);
        t.key(Key::V);
        assert!(!t.playing);
    }
}
