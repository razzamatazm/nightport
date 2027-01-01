//! Review a snapshot while capture, recording and the rolling buffer continue.
use super::*;
use crate::shortcuts::ReviewCommand;
mod media;
use media::{Movie, Pictures};

#[derive(Default)]
pub(super) struct Rewind {
    pending: Option<Receiver<Result<Arc<Movie>, String>>>,
    player: Option<Player>,
    monitor_hidden: bool,
    monitor_position_fraction: Option<Vec2>,
    export: Option<Export>,
    sound_jobs: Vec<SoundJob>,
    helper: Arc<media::Helper>,
}

struct Export {
    quit: Sender<Instant>,
    worker: std::thread::JoinHandle<()>,
}

/// One review's sound being decoded. It can outlast the review.
struct SoundJob {
    process: Arc<Mutex<media::Process>>,
    worker: std::thread::JoinHandle<()>,
}

impl SoundJob {
    fn start(movie: Arc<Movie>) -> (Self, Receiver<audio::Pcm>) {
        let (tx, sound) = channel();
        let process = Arc::new(Mutex::new(media::Process::default()));
        let decoding = process.clone();
        let worker = std::thread::spawn(move || {
            let _ = tx.send(movie.sound(&decoding));
        });
        (Self { process, worker }, sound)
    }
}

impl Export {
    fn start(run: impl FnOnce(Receiver<Instant>) + Send + 'static) -> Self {
        let (quit, rx) = channel();
        let worker = std::thread::spawn(move || run(rx));
        Self { quit, worker }
    }
}

impl Rewind {
    pub fn active(&self) -> bool {
        self.pending.is_some() || self.player.is_some()
    }
    pub fn saving(&self) -> bool {
        self.export.as_ref().is_some_and(|export| !export.worker.is_finished())
    }
    fn leave(&mut self, audio: &audio::Shared) {
        if self.active() {
            self.pending = None;
            audio.playback().stop();
            self.player = None;
        }
    }

    /// Start a review of a copy of the buffer. `write` is the replay
    /// writer: it fills the path it is given and then calls back, on its
    /// own thread, where the helper is made ready too.
    fn prepare(
        &mut self,
        fps: f64,
        size: [usize; 2],
        ctx: egui::Context,
        write: impl FnOnce(PathBuf, Copied) -> Result<(), &'static str>,
    ) -> Result<(), Refused> {
        let dir = media::temporary("nightport-rewind-").map_err(Refused::NoFolder)?;
        let source = dir.path().join(media::SOURCE);
        let helper = self.helper.clone();
        let (tx, rx) = channel();
        let copied: Copied = Box::new(move |result| {
            let _ = tx.send(result.and_then(|(_, seconds)| {
                let executable = helper.executable()?;
                Ok(Arc::new(Movie { dir, duration_secs: seconds, fps, size, executable }))
            }));
            ctx.request_repaint();
        });
        write(source, copied).map_err(Refused::Writer)?;
        self.pending = Some(rx);
        Ok(())
    }

    pub fn finish(mut self, stop_recording: impl FnOnce(), audio: &audio::Shared, limit: Duration) {
        stop_recording();
        if let Some(export) = &self.export {
            let _ = export.quit.send(Instant::now() + limit);
        }
        self.leave(audio);
        // Each worker can hold the last reference to the temporary movie.
        if let Some(export) = self.export {
            let _ = export.worker.join();
        }
        // Nothing will play the sound now, so its decode is not waited for.
        for job in self.sound_jobs {
            job.process.lock().stop();
            let _ = job.worker.join();
        }
    }
}

/// What the replay writer calls with the copy's path and length.
type Copied = Box<dyn FnOnce(Result<(PathBuf, f64), String>) + Send>;

/// Why a review did not start.
#[derive(Debug)]
enum Refused {
    /// The temporary folder could not be made.
    NoFolder(std::io::Error),
    /// The replay writer is busy or has nothing yet.
    Writer(&'static str),
}

#[derive(Clone, Copy)]
enum Handle {
    In,
    Out,
}

struct Player {
    movie: Arc<Movie>,
    pictures: Pictures,
    texture: Option<egui::TextureHandle>,
    sound: Receiver<audio::Pcm>,
    timeline: Timeline,
    /// Where playback last left the playhead. Anywhere else is a jump.
    played_to: f64,
    last_tick: Instant,
    drag: Option<Handle>,
}
/// The playback speeds and their labels, in the order the speed button
/// steps through them.
const RATES: [(f64, &str); 4] = [(1., "1×"), (2., "2×"), (0.25, "¼×"), (0.5, "½×")];

/// One of `RATES`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Rate(usize);

impl Rate {
    fn factor(self) -> f64 {
        RATES[self.0].0
    }
    fn label(self) -> &'static str {
        RATES[self.0].1
    }
    fn next(self) -> Self {
        Self((self.0 + 1) % RATES.len())
    }
}

struct Timeline {
    length: f64,
    frame_secs: f64,
    pos: f64,
    start: Option<f64>,
    end: Option<f64>,
    playing: bool,
    /// Where the preview stops, while one plays. It holds Out there
    /// without marking it.
    preview_until: Option<f64>,
    rate: Rate,
}
impl Timeline {
    fn new(length: f64, fps: f64) -> Self {
        Self {
            length,
            frame_secs: 1. / fps,
            pos: (length - 10.).max(0.),
            start: None,
            end: None,
            playing: false,
            preview_until: None,
            rate: Rate::default(),
        }
    }
    fn range(&self) -> (f64, f64) {
        let end = self.end.or(self.preview_until).unwrap_or(self.pos);
        let start = self.start.unwrap_or((end - 15.).max(0.));
        (start, end.max(start))
    }
    fn selection_valid(&self) -> bool {
        let (start, end) = self.range();
        end - start >= self.frame_secs - 1e-6
    }
    fn drag_handle(&mut self, handle: Handle, time: f64) {
        match handle {
            Handle::In => {
                let end = self.range().1;
                self.seek(time.min(end - self.frame_secs));
                self.start = Some(self.pos);
                self.end = Some(end);
            }
            Handle::Out => {
                self.seek(time.max(self.start.unwrap_or(0.) + self.frame_secs));
                self.end = Some(self.pos);
            }
        }
    }
    fn seek(&mut self, t: f64) {
        self.pos = t.clamp(0., self.length);
        self.playing = false;
        self.preview_until = None;
    }
    fn advance(&mut self, dt: f64) {
        if self.playing {
            let limit = self.preview_until.unwrap_or(self.length);
            self.pos += dt * self.rate.factor();
            if self.pos >= limit {
                self.seek(limit)
            }
        }
    }
    fn apply(&mut self, command: ReviewCommand) {
        use ReviewCommand::*;
        match command {
            Back => self.seek(self.pos - 10.),
            Forward => self.seek(self.pos + 10.),
            StepBack => self.seek(self.pos - self.frame_secs),
            StepForward => self.seek(self.pos + self.frame_secs),
            TogglePlay => {
                if self.pos >= self.length {
                    self.seek(0.)
                }
                self.playing = !self.playing;
            }
            MarkIn => {
                self.seek(self.pos);
                self.start = Some(self.pos);
                if self.end.is_some_and(|e| e <= self.pos) {
                    self.end = None
                }
            }
            MarkOut if self.pos > self.start.unwrap_or(0.) => {
                self.seek(self.pos);
                self.end = Some(self.pos);
            }
            Clear => {
                self.start = None;
                self.end = None;
                self.preview_until = None;
            }
            Preview => {
                if self.preview_until.is_some() {
                    self.seek(self.pos)
                } else if self.selection_valid() {
                    // Hold Out while the playhead moves. An unmarked In still follows Out.
                    let (start, end) = self.range();
                    self.pos = start;
                    self.playing = true;
                    self.preview_until = Some(end);
                }
            }
            MarkOut => {}
        }
    }
}
impl App {
    pub(super) fn open_rewind(&mut self, ctx: &egui::Context) {
        let (Some(opts), Some((w, h))) = (&self.replay_set, self.main_src.size()) else { return };
        let aspect = opts.display_aspect.unwrap_or(w as f64 / h as f64);
        let width = w.min(1280) as usize;
        let size = [width, ((width as f64 / aspect).round() as usize).clamp(1, 1440)];
        let fps = opts.fps.clamp(1., 240.);
        let prepared =
            self.rewind.prepare(fps, size, ctx.clone(), |path, done| self.recorder.save_replay(None, path, done));
        match prepared {
            Ok(()) => {}
            Err(Refused::NoFolder(e)) => self.notify(e.to_string(), None, true),
            Err(Refused::Writer(e)) => self.notify(e, None, false),
        }
    }
    pub(super) fn leave_rewind(&mut self) {
        self.rewind.leave(&self.audio_shared);
    }
    pub(super) fn poll_rewind(&mut self, ctx: &egui::Context) {
        self.audio_shared.playback().reclaim();
        let Some(rx) = &self.rewind.pending else { return };
        let Ok(result) = rx.try_recv() else { return };
        self.rewind.pending = None;
        match result {
            Err(e) => self.notify(e, None, true),
            Ok(movie) => {
                let (job, sound) = SoundJob::start(movie.clone());
                self.rewind.sound_jobs.retain(|job| !job.worker.is_finished());
                self.rewind.sound_jobs.push(job);
                let playback = self.audio_shared.playback();
                playback.follow(0., 0.);
                playback.load(Vec::new());
                let timeline = Timeline::new(movie.duration_secs, movie.fps);
                self.rewind.player = Some(Player {
                    played_to: timeline.pos,
                    timeline,
                    pictures: Pictures::new(movie.clone(), ctx.clone()),
                    movie,
                    sound,
                    texture: None,
                    last_tick: Instant::now(),
                    drag: None,
                })
            }
        }
    }
    pub(super) fn review(&mut self, command: ReviewCommand) {
        if let Some(player) = &mut self.rewind.player {
            player.timeline.apply(command);
        }
    }

    pub(super) fn toggle_live_view(&mut self) {
        self.rewind.monitor_hidden = !self.rewind.monitor_hidden;
    }

    fn export_clip(&mut self, ctx: &egui::Context) {
        if self.rewind.saving() {
            return;
        }
        let Some(p) = &self.rewind.player else { return };
        let (a, b) = p.timeline.range();
        let movie = p.movie.clone();
        let Some(saving::Reserved { path, claim, instead_of }) = self.reserve_movie(saving::MovieKind::Clip) else {
            return;
        };
        let tx = self.events_tx.clone();
        let ctx = ctx.clone();
        self.rewind.export = Some(Export::start(move |quit| {
            let event = match movie.export(a, b, &path, &quit) {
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

fn badge(painter: &egui::Painter, rect: Rect, text: &str, color: Color32) {
    painter.rect_filled(rect, 12., PANEL);
    painter.text(rect.center(), Align2::CENTER_CENTER, text, FontId::proportional(14.), color);
}

enum ButtonStyle {
    Standard(Color32),
    Primary,
}
use ButtonStyle::{Primary, Standard};

fn chip(ui: &egui::Ui, id: &str, rect: Rect, text: &str, style: ButtonStyle) -> bool {
    let r = ui.interact(rect, ui.scope_id().with(id), Sense::click());
    let (color, fill) = match style {
        Primary => (PANEL, TEAL),
        Standard(color) => (color, if r.hovered() { BORDER } else { PANEL_2 }),
    };
    ui.painter().rect_filled(rect, 9., fill);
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
                Some(Handle::In)
            } else if (origin - right - 4.).abs() < 7. {
                Some(Handle::Out)
            } else {
                None
            };
        }
        if let Some(point) = response.interact_pointer_pos().filter(|_| response.clicked() || response.dragged()) {
            let v = ((point.x - r.left()) / r.width()).clamp(0., 1.) as f64 * t.length;
            match self.drag {
                Some(handle) => t.drag_handle(handle, v),
                None => t.seek(v),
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
        let mut button = |id: &str, text: &str, w: f32, style: ButtonStyle| {
            let rect = Rect::from_min_size(egui::pos2(x, r.bottom() - 42.), vec2(w, 31.));
            x += w + 6.;
            chip(ui, id, rect, text, style)
        };
        if button("back", "−10", 44., Standard(FG)) {
            t.apply(ReviewCommand::Back)
        }
        if button("play", if t.playing { "Pause" } else { "Play" }, 52., Standard(FG)) {
            t.apply(ReviewCommand::TogglePlay)
        }
        if button("next", "+10", 44., Standard(FG)) {
            t.apply(ReviewCommand::Forward)
        }
        if button("rate", t.rate.label(), 52., Standard(FG)) {
            t.rate = t.rate.next();
        }
        if button("in", "Mark In", 65., Standard(if t.start.is_some() { GOLD } else { FG })) {
            t.apply(ReviewCommand::MarkIn)
        }
        if button("out", "Mark Out", 74., Standard(if t.end.is_some() { GOLD } else { FG })) {
            t.apply(ReviewCommand::MarkOut)
        }
        let (a, b) = t.range();
        let valid = t.selection_valid();
        let preview = if t.preview_until.is_some() { "Stop" } else { "Preview" };
        if button("preview", preview, 68., Standard(if valid { FG } else { MUTED })) {
            t.apply(ReviewCommand::Preview)
        }
        if button("clear", "Clear", 48., Standard(MUTED)) {
            t.apply(ReviewCommand::Clear)
        }
        let label = if saving { "Saving…".to_owned() } else { format!("Save {:.2}s", b - a) };
        let can_save = valid && !saving;
        button("save", &label, 96., if can_save { Primary } else { Standard(MUTED) }) && can_save
    }
}

impl App {
    fn paint_live(&self, painter: &egui::Painter, rect: Rect, ppp: f32) {
        if let Some(cb) = self.main_src.paint(rect, ppp, &self.look()) {
            painter.add(cb);
        }
        if self.settings.pip_on && self.pip_active.is_some() {
            self.paint_pip(painter, rect, ppp, self.pip_fractions());
        }
    }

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
        let draw_return = || badge(ui.painter(), back, "Go live   Esc", TEAL);
        let saving = self.rewind.saving();
        let Some(p) = &mut self.rewind.player else {
            self.paint_live(ui.painter(), self.video_rect, ppp);
            draw_return();
            let wait = Rect::from_center_size(full.center_bottom() - vec2(0., 48.), vec2(200., 44.));
            ui.painter().rect_filled(wait, 12., PANEL);
            ui.painter().text(wait.center(), Align2::CENTER_CENTER, "Preparing replay…", FontId::proportional(18.), FG);
            return;
        };
        let dt = p.last_tick.elapsed().as_secs_f64();
        p.last_tick = Instant::now();
        let t = &mut p.timeline;
        let jumped = t.pos != p.played_to;
        if p.texture.is_some() {
            t.advance(dt);
        }
        p.played_to = t.pos;
        let frame = (t.pos.min((t.length - t.frame_secs).max(0.)) * p.movie.fps).round() as u64;
        if let Some(result) = p.pictures.picture(frame, jumped) {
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
        let playback = self.audio_shared.playback();
        playback.follow(t.pos, if t.playing && p.texture.is_some() { t.rate.factor() } else { 0. });
        if let Ok(pcm) = p.sound.try_recv() {
            playback.load(pcm);
        }
        if t.playing {
            ctx.request_repaint();
        }
        if self.recorder.elapsed().is_some() {
            let status = if self.recorder.paused() { "REC PAUSED" } else { "REC LIVE" };
            let rect = Rect::from_min_size(full.min + vec2(170., 14.), vec2(110., 32.));
            badge(ui.painter(), rect, status, CORAL);
        }
        let label = Rect::from_min_size(full.min + vec2(15., 14.), vec2(148., 32.));
        badge(ui.painter(), label, &format!("REPLAY    −{}", clock(t.length - t.pos)), TEAL);
        let deck = Rect::from_center_size(full.center_bottom() - vec2(0., 55.), vec2(614., 86.));
        let save = p.deck(ui, deck, saving);
        if self.rewind.monitor_hidden {
            if chip(ui, "restore", back.translate(vec2(0., 40.)), "Show live view", Standard(TEAL)) {
                self.rewind.monitor_hidden = false
            }
        } else {
            let bounds = Rect::from_min_max(
                full.min + vec2(14., 56.),
                full.right_top() + vec2(-14., deck.top() - full.top() - 12.),
            );
            let size = fit(
                Rect::from_min_size(bounds.min, vec2((full.width() * 0.23).clamp(140., 360.), bounds.height() * 0.8)),
                self.video_rect.aspect_ratio(),
            )
            .size();
            let span = (bounds.size() - size).max(Vec2::splat(1.));
            let position = self.rewind.monitor_position_fraction.get_or_insert(vec2(1., 0.));
            let rect = snap(Rect::from_min_size(bounds.min + span * *position, size), ppp);
            let drag = ui
                .interact(rect, ui.scope_id().with("live monitor"), Sense::drag())
                .on_hover_cursor(egui::CursorIcon::Grab);
            *position = (*position + drag.drag_delta() / span).clamp(Vec2::ZERO, Vec2::splat(1.));
            ui.painter().rect_filled(rect.expand(3.), 4., PANEL);
            self.paint_live(ui.painter(), rect, ppp);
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
            let hide = Rect::from_min_size(rect.right_top() + vec2(-29., 5.), Vec2::splat(24.));
            if chip(ui, "hide", hide, icon::X, Standard(FG)) {
                self.rewind.monitor_hidden = true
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
    fn moving_out_keeps_the_default_start_relative_to_out() {
        let mut t = Timeline::new(120., 60.);
        t.seek(25.);
        t.apply(ReviewCommand::MarkOut);
        assert_eq!(t.start, None);
        assert_eq!(t.range(), (10., 25.));
        t.seek(90.);
        t.apply(ReviewCommand::MarkOut);
        assert_eq!(t.range(), (75., 90.));
        t.apply(ReviewCommand::Preview);
        assert_eq!(t.pos, 75.);
        t.advance(16.);
        assert_eq!(t.pos, 90.);
        assert_eq!(t.start, None);
        t.seek(7.);
        t.apply(ReviewCommand::MarkOut);
        assert_eq!(t.range(), (0., 7.));
        assert_eq!(t.start, None);
    }

    #[test]
    fn dragging_out_after_preview_only_respects_an_explicit_in() {
        let mut t = Timeline::new(120., 60.);
        t.apply(ReviewCommand::Preview);
        t.drag_handle(Handle::Out, 20.);
        assert_eq!(t.start, None);
        assert_eq!(t.range(), (5., 20.));
        t.drag_handle(Handle::Out, 60.);
        assert_eq!(t.range(), (45., 60.));
        t.drag_handle(Handle::In, 15.);
        t.drag_handle(Handle::Out, 90.);
        assert_eq!(t.range(), (15., 90.));
    }

    #[test]
    fn preview_with_nothing_marked_holds_out_without_marking_it() {
        let mut t = Timeline::new(120., 60.);
        t.seek(40.);
        t.apply(ReviewCommand::Preview);
        assert_eq!((t.pos, t.end), (25., None));
        t.advance(5.);
        assert_eq!(t.range(), (25., 40.));
        // Stopped part way, Out follows the playhead again.
        t.apply(ReviewCommand::Preview);
        assert_eq!((t.end, t.range()), (None, (15., 30.)));
        t.apply(ReviewCommand::Preview);
        t.advance(20.);
        assert_eq!((t.pos, t.end, t.range()), (30., None, (15., 30.)));
    }

    #[test]
    fn the_speed_button_steps_through_every_rate_and_back() {
        let rates: Vec<_> = std::iter::successors(Some(Rate::default()), |r| Some(r.next())).take(5).collect();
        assert_eq!(rates.iter().map(|r| r.label()).collect::<Vec<_>>(), ["1×", "2×", "¼×", "½×", "1×"]);
        assert_eq!(rates.iter().map(|r| r.factor()).collect::<Vec<_>>(), [1., 2., 0.25, 0.5, 1.]);
    }

    #[test]
    fn selection_must_cover_at_least_one_frame() {
        let mut t = Timeline::new(120., 60.);
        t.apply(ReviewCommand::MarkIn);
        let start = t.pos;
        for (frames, valid) in [(0.99, false), (1., true), (1.01, true)] {
            t.seek(start + frames * t.frame_secs);
            t.apply(ReviewCommand::MarkOut);
            assert_eq!(t.selection_valid(), valid, "{frames} frames");
        }
    }

    #[test]
    fn preview_holds_both_ends_after_a_seek_and_stops_at_out() {
        let mut t = Timeline::new(120., 60.);
        t.seek(23.);
        t.apply(ReviewCommand::MarkIn);
        t.seek(87.);
        t.apply(ReviewCommand::MarkOut);
        t.seek(104.);
        assert_eq!(t.range(), (23., 87.));
        t.apply(ReviewCommand::Preview);
        assert_eq!(t.pos, 23.);
        t.rate = Rate(3);
        assert_eq!(t.rate.factor(), 0.5);
        t.advance(64.);
        assert_eq!(t.pos, 55.);
        t.advance(66.);
        assert_eq!(t.pos, 87.);
        assert!(!t.playing);
        t.apply(ReviewCommand::Clear);
        assert_eq!(t.range(), (72., 87.));
    }

    #[test]
    fn stepping_stays_in_bounds_and_replacing_in_clears_an_earlier_out() {
        let mut t = Timeline::new(6., 30.);
        t.apply(ReviewCommand::StepBack);
        assert_eq!(t.pos, 0.);
        t.apply(ReviewCommand::StepForward);
        assert_eq!(t.pos, 1. / 30.);
        t.apply(ReviewCommand::MarkOut);
        t.apply(ReviewCommand::Forward);
        assert_eq!(t.pos, 6.);
        t.apply(ReviewCommand::MarkIn);
        assert_eq!(t.end, None);
        t.apply(ReviewCommand::Preview);
        assert!(!t.playing);
    }
}
