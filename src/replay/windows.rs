//! The replay buffer on Windows. The encoder hands its frames back one by
//! one, so the ring holds them as they are, a keyframe and what follows it
//! at a time, with the packets of sound beside them. A save writes both into
//! an ordinary MP4 unchanged.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use parking_lot::Mutex;

use super::{Held, Kind, Payload, FRAGMENT_SECONDS};
use crate::capture::{Ticks, AUDIO_RATE};
use crate::record::{units_of_parameters, Coded, Format, Item, Mp4, Time, PACKET, PRIMING};

/// A keyframe and the frames up to the next.
pub struct Group(Vec<Coded>);

impl Payload for Group {
    fn bytes(&self) -> usize {
        self.0.iter().map(|frame| frame.data.len()).sum()
    }
}

type Ring = super::Ring<Group>;

#[derive(Default)]
struct Packets {
    /// The newest packets of sound, and how many came before the first.
    held: VecDeque<Vec<u8>>,
    gone: u64,
    bytes: usize,
}

/// What the replay encoder made of the last stretch of the session.
pub struct Tape {
    ring: Arc<Ring>,
    format: Format,
    /// The first frame's time. The stream counts from there.
    start: Ticks,
    /// Frames of the group in progress.
    group: Mutex<Vec<Coded>>,
    packets: Mutex<Packets>,
}

/// The sample a moment of the stream falls on.
fn sample_at(time: Ticks) -> i64 {
    time.0 * i64::from(AUDIO_RATE) / 10_000_000
}

impl Tape {
    pub fn new(format: Format, start: Ticks, keep: u32) -> Arc<Self> {
        let ring = Ring::new(start.seconds(), keep);
        Arc::new(Self { ring, format, start, group: Mutex::default(), packets: Mutex::default() })
    }

    pub fn set_keep(&self, keep: u32) {
        self.ring.set_keep(keep);
    }

    /// Take in what the stream made.
    pub fn take(&self, item: Item) {
        match item {
            Item::Picture(frame) => {
                let mut group = self.group.lock();
                if frame.key {
                    self.close_group(&mut group, Some(frame.time));
                    self.ring.set_header(Kind::Picture, units_of_parameters(&frame.data, self.format.hevc));
                } else if group.is_empty() {
                    // Nothing can be made of a frame with no keyframe before it.
                    return;
                }
                group.push(frame);
            }
            Item::Sound(packet) => {
                let oldest = Ticks(((self.ring.oldest() * 1e7) as i64).saturating_sub(self.start.0));
                let mut packets = self.packets.lock();
                packets.bytes += packet.len();
                packets.held.push_back(packet);
                // A few more than the oldest picture needs: see `sound_for`.
                let needed = (sample_at(oldest).max(0) as u64 / PACKET as u64).saturating_sub(4);
                while packets.gone < needed && packets.held.len() > 1 {
                    if let Some(packet) = packets.held.pop_front() {
                        packets.bytes -= packet.len();
                        packets.gone += 1;
                    }
                }
            }
        }
    }

    fn close_group(&self, group: &mut Vec<Coded>, next: Option<Ticks>) {
        let (Some(first), Some(last)) = (group.first(), group.last()) else {
            return;
        };
        let to = next.unwrap_or(last.time.plus(Ticks((self.format.frame * 1e7) as i64)));
        let at = |time: Ticks| self.start.plus(time).seconds();
        let (from, to) = (at(first.time), at(to));
        self.ring.push(Kind::Picture, from, to, Group(std::mem::take(group)));
    }

    /// Nothing more will come.
    pub fn close(&self) {
        self.close_group(&mut self.group.lock(), None);
        self.ring.close();
    }

    pub fn held(&self) -> Held {
        let held = self.ring.held();
        Held { bytes: held.bytes + self.packets.lock().bytes, ..held }
    }

    /// When the oldest picture that could be saved was taken.
    pub fn oldest(&self) -> f64 {
        self.ring.oldest()
    }

    /// The packets that hold the sound from `from` until `to`, and how many
    /// of their samples come before it.
    fn sound_for(&self, from: Ticks, to: Ticks) -> (Vec<Vec<u8>>, u64) {
        let packets = self.packets.lock();
        // Packet n holds what was heard from sample n * PACKET - PRIMING on.
        let place = |time: Ticks| (sample_at(time).max(0) as u64 + PRIMING) / PACKET as u64;
        // Decoding starts two packets early. What a packet decodes to depends on the one before.
        let first = place(from).saturating_sub(2).max(packets.gone);
        let trim = (sample_at(from).max(0) as u64 + PRIMING).saturating_sub(first * PACKET as u64);
        let count = (place(to) + 1).saturating_sub(first) as usize;
        let held = packets.held.iter().skip((first - packets.gone) as usize).take(count);
        (held.cloned().collect(), trim)
    }

    /// True once the sound up to `upto` has arrived, or if there is none.
    fn sound_reaches(&self, upto: Ticks) -> bool {
        let packets = self.packets.lock();
        packets.held.is_empty()
            || (packets.gone + packets.held.len() as u64) * PACKET as u64 >= sample_at(upto).max(0) as u64 + PRIMING
    }
}

/// Wait for the group in progress at `upto` to close, then write the last
/// `last` seconds before `upto` to `path`. `frame` is the time one frame
/// lasts. Returns the length of the clip in seconds.
pub fn save(tape: &Tape, upto: f64, last: f64, frame: f64, path: &Path) -> Result<f64, String> {
    let ring = &tape.ring;
    let closed = || ring.closed.load(Ordering::Relaxed);
    // The group holding the press closes at the next keyframe.
    let deadline = Instant::now() + Duration::from_millis(1000 * FRAGMENT_SECONDS as u64 + 2000);
    while !ring.holds(upto) && !closed() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(10));
    }
    let clip = ring.clip(upto, last).ok_or("nothing was buffered")?;
    let end = |time: Ticks| tape.start.plus(time).seconds();
    // Up to the frame on screen at the press, and that one too.
    let frames: Vec<&Coded> =
        clip.fragments.iter().flat_map(|f| &f.data.0).filter(|f| end(f.time) <= clip.upto + frame * 0.25).collect();
    let (Some(first), Some(newest)) = (frames.first(), frames.last()) else {
        return Err("nothing was buffered".into());
    };
    let (from, to) = (first.time, newest.time.plus(Ticks((frame * 1e7) as i64)));
    let deadline = Instant::now() + Duration::from_millis(500);
    while !tape.sound_reaches(to) && !closed() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    log::info!("replay clip of {} fragments, from {:.4} to {upto:.4} s", clip.fragments.len(), end(from));

    let mut file = Mp4::create(path, tape.format).map_err(|e| e.to_string())?;
    let write = || -> std::io::Result<()> {
        file.parameters(&clip.header);
        let (packets, trim) = tape.sound_for(from, to);
        file.trim_sound(trim);
        // Sound beside the pictures it goes with, so that a player reads the file in order.
        let mut packets = packets.into_iter().enumerate().peekable();
        for frame in frames {
            let heard = sample_at(frame.time.minus(from)).max(0) as u64 + trim;
            while let Some((_, packet)) = packets.next_if(|(i, _)| (*i as u64) * (PACKET as u64) < heard) {
                file.sound(&packet)?;
            }
            file.picture(frame.time.minus(from), frame.key, &frame.data)?;
        }
        packets.try_for_each(|(_, packet)| file.sound(&packet))?;
        file.finish()
    };
    if let Err(e) = write() {
        let _ = std::fs::remove_file(path);
        return Err(e.to_string());
    }
    Ok(to.minus(from).seconds())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capture::ColorMatrix;

    const FORMAT: Format =
        Format { hevc: false, width: 64, height: 64, pixel_aspect: None, matrix: ColorMatrix::Bt709, frame: 0.1 };

    /// A tape of ten frames a second with a keyframe each second, and its
    /// sound, for `seconds`, starting an hour into the clock.
    fn tape(seconds: i64, keep: u32) -> Arc<Tape> {
        let tape = Tape::new(FORMAT, Ticks(36_000_000_000), keep);
        let mut sent = 0;
        for i in 0..seconds * 10 {
            let data = [&[0, 0, 1, 0x67, 100, 0, 42, 0, 0, 1, 0x68, 1, 0, 0, 1, 0x65][..], &[i as u8 | 1]].concat();
            tape.take(Item::Picture(Coded { time: Ticks(i * 1_000_000), key: i % 10 == 0, data }));
            while sent * PACKET as i64 <= (i + 1) * 4800 + PRIMING as i64 {
                tape.take(Item::Sound(sent.to_be_bytes().to_vec()));
                sent += 1;
            }
        }
        tape
    }

    #[test]
    fn sound_is_cut_to_the_sample_and_kept_as_long_as_its_pictures() {
        let tape = tape(20, 5);
        let from = tape.ring.oldest() - 3600.0;
        assert!((11.0..=12.0).contains(&from), "{from}");
        for at in [from, 15.0, 17.25] {
            let from = Ticks((at * 1e7) as i64);
            let (packets, trim) = tape.sound_for(from, from.plus(Ticks(10_000_000)));
            let first = i64::from_be_bytes(packets[0][..].try_into().unwrap());
            // The first sample heard is the one taken at `from`.
            assert_eq!(first * PACKET as i64 + trim as i64 - PRIMING as i64, (at * 48_000.0) as i64);
            assert!(trim >= 2 * PACKET as u64);
            let last = i64::from_be_bytes(packets[packets.len() - 1][..].try_into().unwrap());
            assert!((last + 1) * PACKET as i64 - PRIMING as i64 >= sample_at(from) + 48_000);
        }
    }

    #[test]
    fn the_start_of_a_tape_keeps_the_whole_priming() {
        let (packets, trim) = tape(2, 5).sound_for(Ticks(0), Ticks(10_000_000));
        assert_eq!((packets[0][..].to_vec(), trim), (0i64.to_be_bytes().to_vec(), PRIMING));
    }

    #[test]
    fn a_save_ends_at_the_press_and_starts_on_a_keyframe() {
        let tape = tape(10, 60);
        let path = std::env::temp_dir().join(format!("nightport-tape-{}.mp4", std::process::id()));
        let length = save(&tape, 3607.5, 3.0, 0.1, &path).unwrap();
        assert!(path.exists());
        let _ = std::fs::remove_file(&path);
        // From the keyframe at 5 s through the frame at 7.5 s.
        assert!((length - 2.6).abs() < 1e-6, "{length}");
        // The group in progress is there once the tape is closed.
        assert!(save(&tape, 3609.9, 60.0, 0.1, &path).is_ok_and(|length| length < 9.95));
        let bytes = std::fs::read(&path).unwrap();
        assert!(save(&tape, 3609.9, 60.0, 0.1, &path).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        std::fs::remove_file(&path).unwrap();
        tape.close();
        let whole = save(&tape, 3609.9, 60.0, 0.1, &path).unwrap();
        let _ = std::fs::remove_file(&path);
        assert!((whole - 10.0).abs() < 1e-6, "{whole}");
    }
}
