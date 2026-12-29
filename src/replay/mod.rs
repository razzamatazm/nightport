//! Instant replay: the last stretch of a session, kept encoded in memory
//! and written to a file when asked.
//!
//! While the buffer is on, the recorder keeps the newest of the encoded
//! picture and sound, a second at a time, as fragments that each begin on a
//! keyframe. On Windows a second encoder beside the recording's makes them
//! and the one-lane `Ring` here holds them. On the Mac a recording and the
//! buffer share one encoder, and its ring keeps picture and sound apart
//! (`macos.rs`).
//!
//! A save copies the compressed pictures that cover the stretch asked for
//! into an ordinary MP4, stopping at the frame that was on screen at the
//! press. How it does so is each platform's own.

use std::collections::VecDeque;
#[cfg(windows)]
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

#[cfg(windows)]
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

#[cfg(windows)]
/// What a fragment holds: the encoder's output, in the form the platform
/// hands it over.
pub trait Payload {
    /// Memory it takes, near enough.
    fn bytes(&self) -> usize;
}

#[cfg(windows)]
impl Payload for Vec<u8> {
    fn bytes(&self) -> usize {
        self.len()
    }
}

#[cfg(windows)]
/// The newest fragments of the replay writer's output.
pub struct Ring<P> {
    inner: Mutex<Inner<P>>,
    /// Set when the writer feeding this ring is gone: nothing more will come.
    closed: AtomicBool,
}

#[cfg(windows)]
struct Inner<P> {
    /// What describes the stream to a decoder. Every clip starts with it.
    header: Option<Arc<Vec<u8>>>,
    fragments: VecDeque<Fragment<P>>,
    /// Seconds a clip may hold at most: the Length setting.
    keep: f64,
    /// When the buffer began, on the capture clock.
    start: f64,
    /// What to add to the writer's fragment times to get capture clock times.
    offset: Option<f64>,
    bytes: usize,
}

/// How much the ring holds.
#[derive(Clone, Copy, Default, PartialEq, Debug)]
pub struct Held {
    pub seconds: f64,
    pub bytes: usize,
}

#[cfg(windows)]
/// What a save writes: fragments in order, and the instant to stop at.
pub struct Clip<P> {
    header: Arc<Vec<u8>>,
    fragments: Vec<Fragment<P>>,
    upto: f64,
}

#[cfg(windows)]
impl<P: Payload> Ring<P> {
    pub fn new(start: f64, keep: u32) -> Arc<Self> {
        Arc::new(Self {
            inner: Mutex::new(Inner {
                header: None,
                fragments: VecDeque::new(),
                keep: f64::from(keep),
                start,
                offset: None,
                bytes: 0,
            }),
            closed: AtomicBool::new(false),
        })
    }

    /// Change how much is kept. Shortening lets go of the oldest at once.
    pub fn set_keep(&self, keep: u32) {
        let mut inner = self.inner.lock();
        inner.keep = f64::from(keep);
        inner.trim();
    }

    /// Say when the buffer's first picture was taken, once it is known.
    #[cfg(target_os = "macos")]
    pub fn begin(&self, start: f64) {
        self.inner.lock().start = start;
    }

    pub fn close(&self) {
        self.closed.store(true, Ordering::Relaxed);
    }

    fn set_header(&self, data: Vec<u8>) {
        self.inner.lock().header = Some(Arc::new(data));
    }

    /// Take in a fragment whose picture runs `from..to` on the writer's clock.
    fn push(&self, from: f64, to: f64, data: P) {
        let mut inner = self.inner.lock();
        // The writer may count from the capture clock or from zero. The
        // first fragment begins where the buffer did, which tells the two apart.
        let start = inner.start;
        let offset = *inner.offset.get_or_insert(if (from - start).abs() < 5.0 { 0.0 } else { start - from });
        inner.bytes += data.bytes();
        inner.fragments.push_back(Fragment { from: from + offset, to: to + offset, data: Arc::new(data) });
        inner.trim();
    }

    /// Where the newest whole fragment ends, on the capture clock.
    fn newest(&self) -> Option<f64> {
        self.inner.lock().fragments.back().map(|f| f.to)
    }

    /// When the oldest picture that could be saved was taken.
    pub fn oldest(&self) -> f64 {
        let inner = self.inner.lock();
        inner.fragments.front().map_or(inner.start, |f| f.from)
    }

    /// What is held, for the stats overlay and the memory figure. The
    /// seconds are what a save could give, so never more than the length kept.
    pub fn held(&self) -> Held {
        let inner = self.inner.lock();
        let seconds = match (inner.fragments.front(), inner.fragments.back()) {
            (Some(first), Some(last)) => (last.to - first.from).min(inner.keep),
            _ => 0.0,
        };
        Held { seconds, bytes: inner.bytes + inner.header.as_ref().map_or(0, |h| h.len()) }
    }

    /// The fragments for a clip of at most `last` seconds ending at `upto`.
    fn clip(&self, upto: f64, last: f64) -> Option<Clip<P>> {
        let inner = self.inner.lock();
        let header = inner.header.clone()?;
        let fragments: Vec<Fragment<P>> = pick(&inner.fragments, upto, last.min(inner.keep)).cloned().collect();
        (!fragments.is_empty()).then_some(Clip { header, fragments, upto })
    }
}

#[cfg(windows)]
impl<P: Payload> Inner<P> {
    fn trim(&mut self) {
        let Some(newest) = self.fragments.back().map(|f| f.to) else {
            return;
        };
        while self.fragments.front().is_some_and(|f| f.to <= newest - self.keep - SLACK_SECONDS) {
            if let Some(gone) = self.fragments.pop_front() {
                self.bytes -= gone.data.bytes();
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

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// A ring fed one-second fragments of `bytes` each, `seconds` of them, from 100.0.
    fn filled(keep: u32, seconds: usize, bytes: usize) -> Arc<Ring<Vec<u8>>> {
        let ring = Ring::new(100.0, keep);
        ring.set_header(vec![0; 10]);
        for i in 0..seconds {
            ring.push(100.0 + i as f64, 101.0 + i as f64, vec![0; bytes]);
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
        ring.push(280.0, 281.0, vec![0; 1]);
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
        ring.push(281.0, 282.0, vec![0; 1]);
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
        ring.set_header(vec![0; 10]);
        ring.push(0.0, 1.0, vec![0; 1]);
        ring.push(1.0, 2.0, vec![0; 1]);
        assert_eq!(ring.oldest(), 5000.25);
        assert_eq!(ring.newest(), Some(5002.25));
    }
}
