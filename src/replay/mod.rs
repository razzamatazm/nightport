//! Instant replay: the last stretch of a session, kept encoded in memory
//! and written to a file when asked.
//!
//! While the buffer is on, the recorder keeps the newest of the encoded
//! picture and sound, a second at a time, as fragments that each begin on a
//! keyframe. The `Ring` here holds them on both systems, and what a fragment
//! is made of is each platform's own. On the Mac the sound comes in fragments
//! too, in a lane beside the picture's. On Windows it comes by the packet and
//! is kept outside the ring (`Tape` in `windows.rs`).
//!
//! A save copies the compressed pictures that cover the stretch asked for
//! into an ordinary MP4, stopping at the frame that was on screen at the
//! press. How it does so is each platform's own.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use parking_lot::Mutex;

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::*;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

/// The buffer lengths on offer, in seconds. The keys 1 to 4 save a tail of
/// each length.
pub const LENGTHS: [u32; 4] = [15, 30, 60, 120];

/// How long each fragment is, and so how far apart the keyframes are. A
/// clip starts on one, so it can be this much shorter than asked for.
pub const FRAGMENT_SECONDS: i64 = 1;

/// Fragments kept beyond the buffer's length. A clip of the full length
/// starts on the first keyframe inside it, and that fragment has to
/// outlast the wait for the one in progress at the press.
const SLACK_SECONDS: f64 = 2.5;

/// One fragment: a keyframe and everything up to the next.
struct Fragment<P> {
    /// Where its picture begins and ends on the capture clock, in seconds.
    from: f64,
    to: f64,
    data: Arc<P>,
}

impl<P> Clone for Fragment<P> {
    fn clone(&self) -> Self {
        Self { from: self.from, to: self.to, data: self.data.clone() }
    }
}

/// What a fragment holds: the encoder's output, in the form the platform
/// hands it over.
pub trait Payload {
    /// Memory it takes, near enough.
    fn bytes(&self) -> usize;
}

impl Payload for Vec<u8> {
    fn bytes(&self) -> usize {
        self.len()
    }
}

/// Which of the ring's two lanes a fragment belongs to.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Kind {
    Picture,
    /// Not used on Windows, where the sound is kept outside the ring.
    #[cfg_attr(windows, allow(dead_code))]
    Sound,
}

/// The newest fragments of the replay encoder's output: a lane of picture,
/// and one of sound that stays empty when the sound is kept elsewhere or
/// there is none.
pub struct Ring<P = Vec<u8>> {
    inner: Mutex<Inner<P>>,
    /// Set when what feeds this ring is gone: nothing more will come.
    closed: AtomicBool,
}

/// The picture's fragments, or the sound's.
struct Lane<P> {
    /// What describes the track to a decoder. Every clip starts with it.
    header: Option<Arc<Vec<u8>>>,
    fragments: VecDeque<Fragment<P>>,
    /// What to add to the lane's fragment times to get capture clock times.
    offset: Option<f64>,
    bytes: usize,
}

struct Inner<P> {
    picture: Lane<P>,
    sound: Lane<P>,
    /// Seconds a clip may hold at most: the Length setting.
    keep: f64,
    /// When the buffer began, on the capture clock.
    start: f64,
}

/// How much the ring holds.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Held {
    pub seconds: f64,
    pub bytes: usize,
}

/// What a clip takes from a lane: its header and some of its fragments.
type Cut<P> = (Arc<Vec<u8>>, Vec<Fragment<P>>);

/// What a save writes: fragments in order, and the instant to stop at.
pub struct Clip<P> {
    header: Arc<Vec<u8>>,
    fragments: Vec<Fragment<P>>,
    /// The sound's header and the fragments of it that overlap the picture's.
    #[cfg_attr(windows, allow(dead_code))]
    sound: Option<Cut<P>>,
    upto: f64,
}

impl<P: Payload> Ring<P> {
    pub fn new(start: f64, keep: u32) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(Inner { picture: Lane::new(), sound: Lane::new(), keep: f64::from(keep), start }),
            closed: AtomicBool::new(false),
        })
    }

    /// Change how much is kept. Shortening lets go of the oldest at once.
    pub fn set_keep(&self, keep: u32) {
        let mut inner = self.inner.lock();
        inner.keep = f64::from(keep);
        inner.trim();
    }

    /// Say when the buffer's first picture was taken, for a ring made before
    /// that was known. On Windows it is known from the start.
    #[cfg_attr(windows, allow(dead_code))]
    pub fn begin(&self, start: f64) {
        self.inner.lock().start = start;
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
    }

    fn set_header(&self, kind: Kind, data: Vec<u8>) {
        self.inner.lock().lane(kind).header = Some(Arc::new(data));
    }

    /// Take in a fragment that runs `from..to` on the clock its lane counts by.
    fn push(&self, kind: Kind, from: f64, to: f64, data: P) {
        let mut inner = self.inner.lock();
        // A lane may count from the capture clock or from zero. Its first
        // fragment begins where the buffer did, which tells the two apart.
        let start = inner.start;
        let lane = inner.lane(kind);
        let offset = *lane.offset.get_or_insert(if (from - start).abs() < 5.0 { 0.0 } else { start - from });
        lane.bytes += data.bytes();
        lane.fragments.push_back(Fragment { from: from + offset, to: to + offset, data: Arc::new(data) });
        inner.trim();
    }

    /// True once the fragments in progress at `upto` have arrived: the
    /// picture's, and the sound's when the ring carries sound.
    fn holds(&self, upto: f64) -> bool {
        let inner = self.inner.lock();
        let reaches = |lane: &Lane<P>| lane.fragments.back().is_some_and(|f| f.to >= upto);
        reaches(&inner.picture) && (inner.sound.header.is_none() || reaches(&inner.sound))
    }

    /// When the oldest picture that could be saved was taken.
    pub fn oldest(&self) -> f64 {
        let inner = self.inner.lock();
        inner.picture.fragments.front().map_or(inner.start, |f| f.from)
    }

    /// What is held, for the stats overlay and the memory figure. The
    /// seconds are what a save could give, so never more than the length kept.
    pub fn held(&self) -> Held {
        let inner = self.inner.lock();
        let seconds = match (inner.picture.fragments.front(), inner.picture.fragments.back()) {
            (Some(first), Some(last)) => (last.to - first.from).min(inner.keep),
            _ => 0.0,
        };
        let bytes = |lane: &Lane<P>| lane.bytes + lane.header.as_ref().map_or(0, |h| h.len());
        Held { seconds, bytes: bytes(&inner.picture) + bytes(&inner.sound) }
    }

    /// The fragments for a clip of at most `last` seconds ending at `upto`.
    fn clip(&self, upto: f64, last: f64) -> Option<Clip<P>> {
        let inner = self.inner.lock();
        let header = inner.picture.header.clone()?;
        let fragments: Vec<Fragment<P>> = pick(&inner.picture.fragments, upto, last.min(inner.keep)).cloned().collect();
        let begins = fragments.first()?.from;
        // The sound's fragments are cut where its writer chose, not where the picture's are.
        let sound = inner.sound.header.clone().and_then(|header| {
            let overlapping = inner.sound.fragments.iter().filter(|f| f.to > begins && f.from <= upto);
            let fragments: Vec<Fragment<P>> = overlapping.cloned().collect();
            (!fragments.is_empty()).then_some((header, fragments))
        });
        Some(Clip { header, fragments, sound, upto })
    }
}

impl<P: Payload> Inner<P> {
    fn lane(&mut self, kind: Kind) -> &mut Lane<P> {
        match kind {
            Kind::Picture => &mut self.picture,
            Kind::Sound => &mut self.sound,
        }
    }

    fn trim(&mut self) {
        let Some(newest) = self.picture.fragments.back().map(|f| f.to) else {
            return;
        };
        let horizon = newest - self.keep - SLACK_SECONDS;
        self.picture.drop_while(|f| f.to <= horizon);
        // Sound is no use without the picture it goes with.
        let Some(oldest) = self.picture.fragments.front().map(|f| f.from) else {
            return;
        };
        self.sound.drop_while(|f| f.to <= oldest);
    }
}

impl<P: Payload> Lane<P> {
    fn new() -> Self {
        Self { header: None, fragments: VecDeque::new(), offset: None, bytes: 0 }
    }

    /// Let go of the oldest fragments for as long as `gone` says so.
    fn drop_while(&mut self, gone: impl Fn(&Fragment<P>) -> bool) {
        while self.fragments.front().is_some_and(&gone) {
            if let Some(fragment) = self.fragments.pop_front() {
                self.bytes -= fragment.data.bytes();
            }
        }
    }
}

/// The fragments of a clip of at most `last` seconds that ends at `upto`:
/// from the first that begins inside that stretch, so the clip opens on a
/// keyframe, through the one holding `upto`.
fn pick<P>(fragments: &VecDeque<Fragment<P>>, upto: f64, last: f64) -> impl Iterator<Item = &Fragment<P>> {
    // A frame's worth of give, so a press exactly `last` after a keyframe keeps it.
    let earliest = upto - last - 1e-3;
    fragments.iter().filter(move |f| f.from >= earliest && f.from <= upto)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A ring fed one-second fragments of `bytes` each, `seconds` of them, from 100.0.
    fn filled(keep: u32, seconds: usize, bytes: usize) -> Arc<Ring<Vec<u8>>> {
        let ring = Ring::new(100.0, keep);
        ring.set_header(Kind::Picture, vec![0; 10]);
        for i in 0..seconds {
            ring.push(Kind::Picture, 100.0 + i as f64, 101.0 + i as f64, vec![0; bytes]);
        }
        ring
    }

    fn span(clip: &Clip<Vec<u8>>) -> (f64, f64) {
        (clip.fragments[0].from, clip.fragments[clip.fragments.len() - 1].to)
    }

    #[test]
    fn the_ring_stops_growing_once_it_is_full() {
        let ring = filled(60, 50, 1000);
        assert_eq!(ring.held(), Held { seconds: 50.0, bytes: 50_010 });
        // Past its length it holds that length and the slack, however long it runs.
        let full = filled(60, 70, 1000).held();
        assert_eq!(full.seconds, 60.0);
        assert_eq!(filled(60, 600, 1000).held(), full);
        assert!(full.bytes <= (60 + SLACK_SECONDS.ceil() as usize) * 1000 + 10, "{full:?}");
    }

    #[test]
    fn a_clip_ends_at_the_press_and_starts_on_a_keyframe_inside_the_length() {
        // Three minutes in, pressed 0.4 s into the fragment in progress.
        let ring = filled(60, 180, 1);
        let upto = 280.4;
        // That fragment has not arrived: the clip waits for it. Once it has:
        ring.push(Kind::Picture, 280.0, 281.0, vec![0; 1]);
        for (last, from) in [(15.0, 266.0), (30.0, 251.0), (60.0, 221.0)] {
            let clip = ring.clip(upto, last).expect("a clip");
            assert_eq!(span(&clip), (from, 281.0), "last {last}");
            // Shorter than asked by less than a fragment, never longer.
            let length = upto - from;
            assert!(length <= last && length > last - FRAGMENT_SECONDS as f64, "last {last}: {length}");
        }
        // Asking for more than the buffer keeps gives the buffer's length.
        assert_eq!(span(&ring.clip(upto, 120.0).expect("a clip")), (221.0, 281.0));
        // A later fragment that slipped in before the clip was cut is left out.
        ring.push(Kind::Picture, 281.0, 282.0, vec![0; 1]);
        assert_eq!(span(&ring.clip(upto, 15.0).expect("a clip")), (266.0, 281.0));
    }

    #[test]
    fn a_short_buffer_gives_what_it_has() {
        let ring = filled(60, 8, 1);
        assert_eq!(span(&ring.clip(107.9, 15.0).expect("a clip")), (100.0, 108.0));
        assert_eq!(span(&ring.clip(107.9, 60.0).expect("a clip")), (100.0, 108.0));
        assert_eq!(ring.oldest(), 100.0);
        // Nothing can be cut before the writer has said what the tracks are.
        assert!(Ring::<Vec<u8>>::new(100.0, 60).clip(100.5, 15.0).is_none());
    }

    #[test]
    fn shortening_the_length_lets_go_of_the_oldest() {
        let ring = filled(120, 130, 1000);
        assert_eq!(ring.held().seconds, 120.0);
        ring.set_keep(15);
        assert_eq!(ring.held().seconds, 15.0);
        assert!(ring.held().bytes <= 18_010);
        // Lengthening keeps what is there and grows from it.
        ring.set_keep(60);
        assert_eq!(span(&ring.clip(230.0, 60.0).expect("a clip")).1, 230.0);
    }

    #[test]
    fn fragment_times_counted_from_zero_are_moved_to_the_capture_clock() {
        let ring = Ring::new(5000.25, 60);
        ring.set_header(Kind::Picture, vec![0; 10]);
        ring.push(Kind::Picture, 0.0, 1.0, vec![0; 1]);
        ring.push(Kind::Picture, 1.0, 2.0, vec![0; 1]);
        assert_eq!(ring.oldest(), 5000.25);
        assert_eq!(span(&ring.clip(5002.0, 60.0).expect("a clip")), (5000.25, 5002.25));
    }

    #[test]
    fn each_lane_is_moved_from_its_own_clock_to_where_the_buffer_began() {
        // Made before the first picture is known, as on the Mac.
        let ring = Ring::new(0.0, 60);
        ring.begin(5000.25);
        assert_eq!(ring.oldest(), 5000.25);
        ring.set_header(Kind::Picture, vec![0; 10]);
        ring.set_header(Kind::Sound, vec![0; 5]);
        // The picture counts from the capture clock and the sound from zero.
        ring.push(Kind::Picture, 5000.5, 5001.5, vec![0; 1]);
        ring.push(Kind::Sound, 0.0, 1.0, vec![0; 1]);
        ring.push(Kind::Sound, 1.0, 2.0, vec![0; 1]);
        let clip = ring.clip(5001.5, 60.0).expect("a clip");
        assert_eq!(span(&clip), (5000.5, 5001.5));
        let (_, sound) = clip.sound.as_ref().expect("sound");
        assert_eq!((sound[0].from, sound[sound.len() - 1].to), (5000.25, 5002.25));
    }

    #[test]
    fn a_clip_takes_the_sound_that_overlaps_its_picture() {
        // The sound comes in fragments of its own, a second each like the
        // picture's but cut 0.3 s later, and arriving a little behind.
        let ring = filled(15, 40, 1000);
        ring.set_header(Kind::Sound, vec![0; 5]);
        for i in 0..39 {
            ring.push(Kind::Sound, 100.3 + i as f64, 101.3 + i as f64, vec![0; 100]);
        }
        // The picture in 125.0..140.0; the sound from the fragment that holds 125.0
        // through the last one that has arrived.
        let clip = ring.clip(139.9, 15.0).expect("a clip");
        assert_eq!(span(&clip), (125.0, 140.0));
        let (_, sound) = clip.sound.as_ref().expect("sound");
        assert_eq!((sound[0].from, sound[sound.len() - 1].to), (124.3, 139.3));
        // A shorter clip takes less of both.
        let clip = ring.clip(130.5, 5.0).expect("a clip");
        let (_, sound) = clip.sound.as_ref().expect("sound");
        assert_eq!((span(&clip), sound[0].from, sound[sound.len() - 1].to), ((126.0, 131.0), 125.3, 131.3));
        // Sound older than any picture a clip could show is let go with it,
        // and both count towards what is held.
        let held = ring.held();
        assert_eq!(held.seconds, 15.0);
        let pictures = 18;
        assert_eq!(held.bytes, pictures * 1000 + 10 + pictures * 100 + 5);
        // A buffer with no sound gives a clip with none.
        assert!(filled(15, 40, 1).clip(139.9, 15.0).expect("a clip").sound.is_none());
    }

    #[test]
    fn a_save_waits_for_the_sound_as_well_as_the_picture() {
        let ring = filled(15, 10, 1);
        assert!(ring.holds(109.5));
        assert!(!ring.holds(110.5));
        // With sound, the fragment of each that holds the press must be in.
        ring.set_header(Kind::Sound, vec![0; 5]);
        assert!(!ring.holds(109.5));
        ring.push(Kind::Sound, 100.3, 109.3, vec![0; 1]);
        assert!(!ring.holds(109.5));
        ring.push(Kind::Sound, 109.3, 110.3, vec![0; 1]);
        assert!(ring.holds(109.5));
    }
}
