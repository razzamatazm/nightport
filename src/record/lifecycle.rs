//! What a recording does when it is started, paused, stopped or cut short,
//! checked on a platform made up here: no encoder, no files, and the same
//! run on either system.

use std::sync::mpsc::channel;

use super::*;
use crate::inset::Want;

/// Thousandths of a second.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Millis(i64);

impl Time for Millis {
    const ZERO: Self = Self(0);
    fn seconds(self) -> f64 {
        self.0 as f64 / 1e3
    }
    fn plus(self, other: Self) -> Self {
        Self(self.0 + other.0)
    }
    fn minus(self, other: Self) -> Self {
        Self(self.0 - other.0)
    }
    fn is_zero(self) -> bool {
        self.0 == 0
    }
}

type Size = (u32, u32);

/// A platform that keeps what it is given, and does as the test says.
#[derive(Default)]
struct Fake {
    /// The last sound takes its time.
    sound_late: Arc<AtomicBool>,
    /// Why the encoder has stopped, or would not open.
    broken: Arc<Mutex<Option<String>>>,
    /// Where each frame of the finished files went, in thousandths.
    files: Arc<Mutex<Vec<Vec<i64>>>>,
    /// What the files were told besides their frames, in order.
    told: Arc<Mutex<Vec<&'static str>>>,
}

struct File {
    path: PathBuf,
    size: Size,
    timeline: Timeline<Millis>,
    broken: Arc<Mutex<Option<String>>>,
    frames: Vec<i64>,
    sound_late: Arc<AtomicBool>,
    files: Arc<Mutex<Vec<Vec<i64>>>>,
    told: Arc<Mutex<Vec<&'static str>>>,
}

struct Memory {
    tape: Arc<Mutex<u32>>,
    seen: f64,
}

impl Platform for Fake {
    type Time = Millis;
    type Shape = Size;
    type Recording = File;
    type Opening = ();
    type Buffer = Memory;
    type BufferOpening = ();
    type Tape = Mutex<u32>;
    const CLOSE_BEFORE_EXIT: bool = true;

    fn shape(file: &File) -> Size {
        file.size
    }
    fn timeline(file: &mut File) -> &mut Timeline<Millis> {
        &mut file.timeline
    }
    fn failure(file: &File) -> Option<String> {
        file.broken.lock().clone()
    }
    fn resumed(file: &mut File) {
        file.told.lock().push("resumed");
    }
    fn end(file: &mut File) {
        file.told.lock().push("ended");
    }
    fn settled(file: &File) -> bool {
        !file.sound_late.load(Ordering::SeqCst)
    }
    fn finish(file: File, done: Done) {
        file.files.lock().push(file.frames);
        done(Ok(file.path));
    }

    fn tape(memory: &Memory) -> &Arc<Mutex<u32>> {
        &memory.tape
    }
    fn seen(memory: &Memory) -> f64 {
        memory.seen
    }
    fn close(_: Memory) {}

    fn set_keep(tape: &Mutex<u32>, seconds: u32) {
        *tape.lock() = seconds;
    }
    fn held(tape: &Mutex<u32>) -> Held {
        Held { seconds: f64::from(*tape.lock()), bytes: 0 }
    }
    fn oldest(_: &Mutex<u32>) -> f64 {
        0.0
    }
    fn save(_: &Mutex<u32>, _: f64, last: f64, _: f64, _: &Path) -> Result<f64, String> {
        Ok(last)
    }
}

const HD: Size = (1920, 1080);
const UHD: Size = (3840, 2160);

impl RecorderOn<Fake> {
    /// The frame path as a platform has it: open what waits for a frame,
    /// then hand the frame to whoever takes it.
    fn video(&self, size: Size, at: i64) {
        let mut state = self.state.lock();
        let mut replay = self.replay.lock();
        self.check_shape(&mut state, &replay, size);
        let broken = self.system.broken.lock().clone();
        if let State::Armed { path, .. } = &*state {
            let file = File {
                path: path.clone(),
                size,
                timeline: Timeline::new(Millis(at)),
                broken: self.system.broken.clone(),
                frames: Vec::new(),
                sound_late: self.system.sound_late.clone(),
                files: self.system.files.clone(),
                told: self.system.told.clone(),
            };
            *state = State::Idle;
            match broken.clone() {
                Some(reason) => self.cut_short(&mut state, &replay, reason),
                None => *state = State::Writing(file),
            }
        }
        if let (Some(want), None, false) = (&replay.want, &replay.buffer, replay.broken) {
            let tape = Arc::new(Mutex::new(want.seconds));
            *self.tape.lock() = Some(tape.clone());
            replay.buffer = Some(Memory { tape, seen: 0.0 });
        }
        let recording = self.follow(&mut state, Millis(at)).filter(|(_, keeps)| *keeps);
        if self.inset.lock().is_some() && (recording.is_some() || replay.buffer.is_some()) {
            self.feed.request(Some(WANT));
        }
        if let Some((file, _)) = recording {
            file.frames.push(file.timeline.place(Millis(at)).0);
        }
        if let Some(memory) = &mut replay.buffer {
            memory.seen = Millis(at).seconds();
        }
        if let (Some(reason), true) = (broken, replay.buffer.is_some()) {
            self.lose_replay(&mut replay, reason);
        }
    }

    /// Stop, and wait to hear how the file came out.
    fn stopped(&self) -> Result<PathBuf, String> {
        let (tx, rx) = channel();
        self.stop(move |result| drop(tx.send(result)));
        rx.recv_timeout(Duration::from_secs(5)).expect("an answer")
    }
}

const WANT: Want = Want {
    w: 320,
    h: 180,
    aspect: 1.0,
    mirror: false,
    zoom: 1.0,
    pan: [0.0; 2],
    round: false,
    matrix: crate::capture::ColorMatrix::Bt709,
    full_range: false,
};

const SPEC: InsetSpec =
    InsetSpec { rect: [0.0; 4], aspect: 1.0, mirror: false, zoom: 1.0, pan: [0.0; 2], round: false };

fn recorder() -> Arc<RecorderOn<Fake>> {
    RecorderOn::with(Fake::default())
}

fn buffer_of(seconds: u32, fps: f64) -> Option<ReplayOptions> {
    Some(ReplayOptions {
        seconds,
        with_audio: true,
        fps,
        display_aspect: None,
        codec: Codec::Auto,
        quality: Quality::Standard,
    })
}

#[test]
fn a_recording_runs_from_the_first_frame_after_start_to_the_stop() {
    let r = recorder();
    r.video(HD, 0);
    r.start("a.mp4".into(), Options::default());
    assert!(r.elapsed().is_some() && !r.busy());
    r.video(HD, 20);
    r.video(HD, 40);
    // Pressing record again changes nothing.
    r.start("b.mp4".into(), Options::default());
    r.video(HD, 60);
    assert_eq!(r.stopped(), Ok("a.mp4".into()));
    assert!(r.elapsed().is_none() && !r.busy());
    r.video(HD, 80);
    assert_eq!(*r.system.files.lock(), [vec![20, 40, 60]]);
}

#[test]
fn a_recording_stopped_before_any_frame_says_so() {
    let r = recorder();
    r.start("a.mp4".into(), Options::default());
    assert_eq!(r.stopped(), Err("No frames arrived".into()));
    assert!(r.elapsed().is_none() && !r.busy());
    assert!(r.system.files.lock().is_empty());
}

#[test]
fn a_stopped_recording_waits_for_its_last_sound() {
    let r = recorder();
    r.start("a.mp4".into(), Options::default());
    r.video(HD, 0);
    r.system.sound_late.store(true, Ordering::SeqCst);
    let (tx, rx) = channel();
    r.stop(move |result| drop(tx.send(result)));
    // Over on screen, and still being written.
    assert!(r.elapsed().is_none() && r.busy());
    assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
    r.video(HD, 20);
    r.system.sound_late.store(false, Ordering::SeqCst);
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(Ok("a.mp4".into())));
    assert_eq!(*r.system.files.lock(), [vec![0]]);
}

#[test]
fn a_file_is_closed_though_nobody_keeps_the_recorder() {
    let r = recorder();
    r.start("a.mp4".into(), Options::default());
    r.video(HD, 0);
    let sound_late = r.system.sound_late.clone();
    sound_late.store(true, Ordering::SeqCst);
    let (tx, rx) = channel();
    r.stop(move |result| drop(tx.send(result)));
    drop(r);
    std::thread::sleep(Duration::from_millis(50));
    sound_late.store(false, Ordering::SeqCst);
    assert_eq!(rx.recv_timeout(Duration::from_secs(5)), Ok(Ok("a.mp4".into())));
}

#[test]
fn sound_that_never_comes_does_not_hold_the_file_open() {
    let r = recorder();
    r.start("a.mp4".into(), Options::default());
    r.video(HD, 0);
    r.system.sound_late.store(true, Ordering::SeqCst);
    r.stop(|_| {});
    r.wait_until_finished(Duration::from_secs(5));
    assert_eq!(*r.system.files.lock(), [vec![0]]);
}

#[test]
fn the_timer_stands_still_while_paused() {
    let r = recorder();
    r.pause();
    assert!(!r.paused(), "nothing to pause");
    r.start("a.mp4".into(), Options::default());
    r.pause();
    assert!(r.paused());
    let at = r.elapsed();
    std::thread::sleep(Duration::from_millis(20));
    assert_eq!(r.elapsed(), at);
    r.resume();
    assert!(!r.paused());
    // A new recording does not begin paused because the last one ended so.
    r.pause();
    let _ = r.stopped();
    r.start("b.mp4".into(), Options::default());
    assert!(!r.paused());
}

#[test]
fn stopping_lets_go_of_the_webcam() {
    let r = recorder();
    r.set_inset(Some(SPEC));
    r.start("a.mp4".into(), Options::default());
    r.video(HD, 0);
    assert!(r.feed.wanted());
    r.stop(|_| {});
    assert!(!r.feed.wanted());
}

#[test]
fn the_replay_buffer_keeps_the_webcam_when_a_recording_stops() {
    let r = recorder();
    r.set_inset(Some(SPEC));
    r.set_replay(buffer_of(30, 60.0));
    r.start("a.mp4".into(), Options::default());
    r.video(HD, 0);
    let _ = r.stopped();
    assert!(r.feed.wanted());
    // It is let go once the buffer is off too.
    r.set_replay(None);
    assert!(!r.feed.wanted());
}

#[test]
fn only_a_change_of_length_keeps_what_the_buffer_held() {
    let r = recorder();
    let held = || r.replay_held().map(|held| held.seconds);
    r.set_replay(buffer_of(30, 60.0));
    assert_eq!(held(), None);
    r.video(HD, 0);
    assert_eq!(held(), Some(30.0));
    r.set_replay(buffer_of(60, 60.0));
    assert_eq!(held(), Some(60.0));
    r.set_replay(buffer_of(60, 120.0));
    assert_eq!(held(), None);
}

#[test]
fn a_replay_is_saved_once_there_is_a_second_of_it() {
    let r = recorder();
    let save = |last| {
        let (tx, rx) = channel();
        r.save_replay(last, "r.mp4".into(), move |result| drop(tx.send(result)))?;
        Ok(rx.recv_timeout(Duration::from_secs(5)).expect("an answer"))
    };
    assert_eq!(save(None), Err("The replay buffer is not running"));
    r.set_replay(buffer_of(30, 60.0));
    r.video(HD, 500);
    assert_eq!(save(None), Err("Less than a second of replay so far"));
    r.video(HD, 1000);
    assert_eq!(save(Some(15)), Ok(Ok(("r.mp4".into(), 15.0))));
    // Never more than the buffer keeps.
    assert_eq!(save(Some(120)), Ok(Ok(("r.mp4".into(), 30.0))));
}

#[test]
fn frames_during_a_pause_are_left_out_and_later_ones_close_the_gap() {
    let r = recorder();
    r.start("a.mp4".into(), Options::default());
    for at in [0, 20] {
        r.video(HD, at);
    }
    r.pause();
    for at in [40, 60] {
        r.video(HD, at);
    }
    r.resume();
    for at in [80, 100] {
        r.video(HD, at);
    }
    let _ = r.stopped();
    assert_eq!(*r.system.files.lock(), [vec![0, 20, 40, 60]]);
    // The Mac's encoder and the sound on Windows go by these.
    assert_eq!(*r.system.told.lock(), ["resumed", "ended"]);
}

#[test]
fn a_change_of_resolution_ends_the_file_and_says_why() {
    let r = recorder();
    r.set_inset(Some(SPEC));
    r.start("a.mp4".into(), Options::default());
    r.video(HD, 0);
    r.video(HD, 20);
    r.video(UHD, 40);
    // It has ended by itself, before anybody asks.
    assert!(r.elapsed().is_none() && !r.feed.wanted());
    r.video(UHD, 60);
    // Changing back does not bring it back.
    r.video(HD, 80);
    assert_eq!(r.take_failure().as_deref(), Some("the resolution changed"));
    assert_eq!(r.take_failure(), None);
    r.wait_until_finished(Duration::from_secs(5));
    assert_eq!(*r.system.files.lock(), [vec![0, 20]]);
    // The next recording is of the new size.
    r.start("b.mp4".into(), Options::default());
    r.video(UHD, 100);
    r.video(UHD, 120);
    assert_eq!(r.stopped(), Ok("b.mp4".into()));
    assert_eq!(r.system.files.lock()[1], [100, 120]);
}

#[test]
fn a_change_of_resolution_ends_a_paused_recording_too() {
    let r = recorder();
    r.start("a.mp4".into(), Options::default());
    r.video(HD, 0);
    r.pause();
    r.video(HD, 20);
    r.video(UHD, 40);
    assert_eq!(r.take_failure().as_deref(), Some("the resolution changed"));
    assert!(!r.paused());
    r.wait_until_finished(Duration::from_secs(5));
    assert_eq!(*r.system.files.lock(), [vec![0]]);
}

#[test]
fn an_encoder_that_stops_leaves_a_file_of_what_it_made() {
    let r = recorder();
    r.set_inset(Some(SPEC));
    r.start("a.mp4".into(), Options::default());
    r.video(HD, 0);
    r.video(HD, 20);
    assert_eq!(r.take_failure(), None);
    *r.system.broken.lock() = Some("out of order".into());
    assert_eq!(r.take_failure().as_deref(), Some("out of order"));
    assert_eq!(r.take_failure(), None);
    assert!(r.elapsed().is_none() && !r.feed.wanted());
    r.wait_until_finished(Duration::from_secs(5));
    assert_eq!(*r.system.files.lock(), [vec![0, 20]]);
}

#[test]
fn a_recording_cut_short_leaves_the_webcam_to_the_replay_buffer() {
    let r = recorder();
    r.set_inset(Some(SPEC));
    r.set_replay(buffer_of(30, 60.0));
    r.start("a.mp4".into(), Options::default());
    r.video(HD, 0);
    *r.system.broken.lock() = Some("out of order".into());
    assert!(r.take_failure().is_some());
    assert!(r.feed.wanted());
}

#[test]
fn a_file_that_will_not_open_is_reported() {
    let r = recorder();
    *r.system.broken.lock() = Some("no such folder".into());
    r.start("a.mp4".into(), Options::default());
    r.video(HD, 0);
    assert!(r.elapsed().is_none() && !r.busy());
    assert_eq!(r.take_failure().as_deref(), Some("no such folder"));
    assert!(r.system.files.lock().is_empty());
}

#[test]
fn a_replay_buffer_that_stops_is_reported_once_and_not_tried_again() {
    let r = recorder();
    r.set_inset(Some(SPEC));
    r.set_replay(buffer_of(30, 60.0));
    r.video(HD, 0);
    *r.system.broken.lock() = Some("out of order".into());
    r.video(HD, 20);
    assert_eq!(r.take_replay_failure().as_deref(), Some("out of order"));
    assert!(r.replay_held().is_none() && !r.feed.wanted());
    r.video(HD, 40);
    assert_eq!(r.take_replay_failure(), None);
    // New options are worth another try.
    *r.system.broken.lock() = None;
    r.set_replay(buffer_of(60, 60.0));
    r.video(HD, 60);
    assert!(r.replay_held().is_some());
}
