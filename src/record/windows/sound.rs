//! The sound of a file: placed against the picture, then encoded as AAC.

use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};

use super::encoder::{bytes_of, sample_of, take_output, Taken};
use crate::capture::{init, Shared, Ticks, AUDIO_CHANNELS, AUDIO_RATE};

/// Samples in one packet.
pub const PACKET: usize = 1024;
/// Samples in the packets before the first that was heard. The encoder adds
/// none of its own, but what its first packet decodes to is not whole, so it
/// is given a packet of silence to begin with.
pub const PRIMING: u64 = PACKET as u64;
pub const BITRATE: u32 = 192_000;

/// A jump of the sound's timestamps by more than this is taken as real: 20 ms.
const JUMP: i64 = AUDIO_RATE as i64 / 50;

/// Places blocks of sound on the file's own count of samples.
///
/// A block's timestamp is good to a millisecond or so, and the device's
/// clock is not quite the computer's. So blocks are laid end to end, and
/// only the average of what their timestamps say is followed, by making a
/// block longer or shorter by one sample now and then. A larger jump is a
/// gap in the sound, which is filled with silence, or an overlap, which is
/// cut.
#[derive(Default)]
struct Placer {
    /// Samples laid so far.
    laid: i64,
    /// Average of how far behind the timestamps that is.
    behind: f64,
    out: Vec<f32>,
}

impl Placer {
    /// Lay a block that belongs at sample `at`. Returns what to add to the
    /// sound, interleaved.
    fn lay(&mut self, at: i64, block: &[f32]) -> &[f32] {
        self.out.clear();
        let mut block = block;
        let off = at - self.laid;
        if off.abs() > JUMP {
            if off > 0 {
                self.out.resize(off as usize * AUDIO_CHANNELS, 0.0);
            } else {
                let overlap = (-off) as usize * AUDIO_CHANNELS;
                block = &block[overlap.min(block.len())..];
            }
            self.behind = 0.0;
        } else {
            self.behind += (off as f64 - self.behind) * 0.02;
        }
        let have = block.len() / AUDIO_CHANNELS;
        // Half a millisecond of error is let be.
        let step = if self.behind.abs() < f64::from(AUDIO_RATE) * 0.0005 { 0 } else { self.behind.signum() as i64 };
        if step == 0 || have < 64 {
            self.out.extend_from_slice(block);
        } else {
            // The whole block is stretched by the one sample, which cannot be heard.
            let want = (have as i64 + step) as usize;
            let ratio = (have - 1) as f32 / (want - 1) as f32;
            for i in 0..want {
                let place = i as f32 * ratio;
                let first = (place as usize).min(have - 2);
                let part = place - first as f32;
                for c in 0..AUDIO_CHANNELS {
                    let (a, b) = (block[first * AUDIO_CHANNELS + c], block[(first + 1) * AUDIO_CHANNELS + c]);
                    self.out.push(a + (b - a) * part);
                }
            }
            self.behind -= step as f64;
        }
        self.laid += (self.out.len() / AUDIO_CHANNELS) as i64;
        &self.out
    }
}

pub struct Sound {
    encoder: Shared<IMFTransform>,
    placer: Placer,
    /// Samples waiting to fill a packet.
    pending: Vec<i16>,
    /// Packets given to the encoder, which wants to be told the time.
    given: i64,
}

impl Sound {
    pub fn new() -> Result<Self, String> {
        init();
        // SAFETY: Media Foundation calls on objects created here.
        let encoder = unsafe {
            || -> windows::core::Result<IMFTransform> {
                let encoder: IMFTransform = CoCreateInstance(&AACMFTEncoder, None, CLSCTX_INPROC_SERVER)?;
                let describe = |subtype| -> windows::core::Result<IMFMediaType> {
                    let kind = MFCreateMediaType()?;
                    kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
                    kind.SetGUID(&MF_MT_SUBTYPE, subtype)?;
                    kind.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
                    kind.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, AUDIO_RATE)?;
                    kind.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, AUDIO_CHANNELS as u32)?;
                    Ok(kind)
                };
                let output = describe(&MFAudioFormat_AAC)?;
                output.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, BITRATE / 8)?;
                encoder.SetOutputType(0, &output, 0)?;
                encoder.SetInputType(0, &describe(&MFAudioFormat_PCM)?, 0)?;
                encoder.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
                encoder.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
                Ok(encoder)
            }()
        }
        .map_err(|e| format!("sound encoder: {}", e.message()))?;
        Ok(Self {
            encoder: Shared(encoder),
            placer: Placer::default(),
            pending: vec![0; PRIMING as usize * AUDIO_CHANNELS],
            given: 0,
        })
    }

    /// Add a block that belongs at `time` from the start of the file. Each
    /// packet that is ready goes to `out`.
    pub fn add(&mut self, time: Ticks, block: &[f32], out: impl FnMut(Vec<u8>)) -> Result<(), String> {
        let at = (time.0 * i64::from(AUDIO_RATE)).div_euclid(10_000_000);
        let laid = self.placer.lay(at, block);
        self.pending.extend(laid.iter().map(|s| (s.clamp(-1.0, 1.0) * 32767.0).round() as i16));
        self.encode(false, out)
    }

    /// Encode what is left.
    pub fn finish(&mut self, out: impl FnMut(Vec<u8>)) -> Result<(), String> {
        let packet = PACKET * AUDIO_CHANNELS;
        let whole = self.pending.len().next_multiple_of(packet);
        self.pending.resize(whole, 0);
        self.encode(true, out)
    }

    fn encode(&mut self, last: bool, mut out: impl FnMut(Vec<u8>)) -> Result<(), String> {
        let packet = PACKET * AUDIO_CHANNELS;
        let whole = self.pending.len() / packet * packet;
        let mut give = |last: bool| -> windows::core::Result<()> {
            // SAFETY: calls on the encoder, which only this value uses.
            unsafe {
                if last {
                    self.encoder.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0)?;
                }
                while let Taken::Sample(sample) = take_output(&self.encoder)? {
                    out(bytes_of(&sample)?);
                }
            }
            Ok(())
        };
        let encoded = || -> windows::core::Result<()> {
            for samples in self.pending[..whole].chunks_exact(packet) {
                let sample = sample_of(bytemuck::cast_slice(samples))?;
                let time = |packets: i64| packets * PACKET as i64 * 10_000_000 / i64::from(AUDIO_RATE);
                // SAFETY: as above.
                unsafe {
                    sample.SetSampleTime(time(self.given))?;
                    sample.SetSampleDuration(time(1))?;
                    self.encoder.ProcessInput(0, &*sample, 0)?;
                }
                self.given += 1;
                give(false)?;
            }
            if last {
                give(true)?;
            }
            Ok(())
        }();
        self.pending.drain(..whole);
        encoded.map_err(|e| format!("sound encoder: {}", e.message()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BLOCK: usize = 480;

    /// Ten seconds of blocks whose timestamps come from `time`, in seconds.
    fn lay(time: impl Fn(usize) -> f64) -> (Placer, Vec<f32>) {
        let mut placer = Placer::default();
        let mut all = Vec::new();
        for i in 0..1000 {
            let block: Vec<f32> = (0..BLOCK * 2).map(|s| ((i * BLOCK + s / 2) as f32 * 0.05).sin()).collect();
            all.extend_from_slice(placer.lay((time(i) * 48_000.0).round() as i64, &block));
        }
        (placer, all)
    }

    #[test]
    fn jitter_changes_nothing() {
        // A millisecond either way, as WASAPI's timestamps are.
        let (placer, _) = lay(|i| i as f64 * 0.01 + [0.0, 0.0009, -0.0009, 0.0002][i % 4]);
        assert_eq!(placer.laid, 480_000);
    }

    #[test]
    fn a_slow_clock_is_followed_without_a_jump() {
        // 200 parts in a million, more than any two crystals differ by.
        let (placer, all) = lay(|i| i as f64 * 0.01 * 1.0002);
        assert!((placer.laid - 480_096).abs() <= 30, "{}", placer.laid);
        // Neighbouring samples never differ by more than the tone itself makes them.
        let steepest = all.chunks_exact(2).zip(all.chunks_exact(2).skip(1)).map(|(a, b)| (a[0] - b[0]).abs());
        assert!(steepest.fold(0.0, f32::max) < 0.11);
    }

    #[test]
    fn a_gap_is_silent_and_an_overlap_is_cut() {
        let mut placer = Placer::default();
        placer.lay(0, &[0.5; BLOCK * 2]);
        let late = placer.lay(10_000, &[0.5; BLOCK * 2]);
        assert_eq!(late.len(), (10_000 - BLOCK + BLOCK) * 2);
        assert!(late[..(10_000 - BLOCK) * 2].iter().all(|s| *s == 0.0));
        assert_eq!(placer.laid, 10_480);
        // Entirely in the past, then half in it.
        assert!(placer.lay(5_000, &[0.5; BLOCK * 2]).is_empty());
        assert_eq!(placer.lay(10_480 - 2_000, &[0.5; 4_000 * 2]).len(), 2_000 * 2);
    }

    #[test]
    fn sound_becomes_packets() {
        let mut sound = Sound::new().unwrap();
        let mut packets = 0;
        for i in 0..100i64 {
            sound.add(Ticks(i * 100_000), &[0.1; BLOCK * 2], |_| packets += 1).unwrap();
        }
        sound.finish(|_| packets += 1).unwrap();
        // A second of sound, what was put before it, and up to a packet to fill the last.
        let samples = packets * PACKET;
        assert!((48_000 + PRIMING as usize..=48_000 + PRIMING as usize + 2 * PACKET).contains(&samples), "{samples}");
    }
}
