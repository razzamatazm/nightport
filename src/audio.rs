//! Audio monitoring: capture card in, speakers out, as little buffering as
//! the two devices allow.
//!
//! The input and output devices run on separate clocks (and often separate
//! sample rates), so the output side resamples continuously and trims its
//! rate by a fraction of a percent to hold the buffer at a fixed depth.
//! That keeps latency constant for hours instead of drifting or clicking.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

#[derive(Clone, Debug, PartialEq)]
pub struct AudioDevice {
    /// CoreAudio UID. The same string AVFoundation uses for the device.
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AudioDevices {
    pub inputs: Vec<AudioDevice>,
    pub outputs: Vec<AudioDevice>,
}

pub fn devices() -> AudioDevices {
    let host = cpal::default_host();
    let mut out = AudioDevices::default();
    let Ok(all) = host.devices() else {
        return out;
    };
    for d in all {
        let (Ok(id), Ok(desc)) = (d.id(), d.description()) else {
            continue;
        };
        let dev = AudioDevice { id: id.id().to_string(), name: desc.name().to_string() };
        if d.supports_input() {
            out.inputs.push(dev.clone());
        }
        if d.supports_output() {
            out.outputs.push(dev);
        }
    }
    out
}

fn find(host: &cpal::Host, id: &str) -> Option<cpal::Device> {
    host.devices().ok()?.find(|d| d.id().map(|i| i.id() == id).unwrap_or(false))
}

/// Values shared between the UI and the audio callbacks.
pub struct Shared {
    volume: AtomicU32,
    muted: AtomicBool,
    peak: AtomicU32,
    buffered_us: AtomicU32,
    pub underruns: AtomicU32,
}

impl Shared {
    pub fn new(volume: f32) -> Arc<Self> {
        Arc::new(Self {
            volume: AtomicU32::new(volume.to_bits()),
            muted: AtomicBool::new(false),
            peak: AtomicU32::new(0),
            buffered_us: AtomicU32::new(0),
            underruns: AtomicU32::new(0),
        })
    }
    pub fn set_volume(&self, v: f32) {
        self.volume.store(v.to_bits(), Ordering::Relaxed);
    }
    pub fn set_muted(&self, m: bool) {
        self.muted.store(m, Ordering::Relaxed);
    }
    /// Peak level since the last call, 0..1.
    pub fn take_peak(&self) -> f32 {
        f32::from_bits(self.peak.swap(0, Ordering::Relaxed))
    }
    /// Audio sitting in the passthrough buffer, in milliseconds.
    pub fn buffered_ms(&self) -> f32 {
        self.buffered_us.load(Ordering::Relaxed) as f32 / 1000.0
    }
    fn gain(&self) -> f32 {
        if self.muted.load(Ordering::Relaxed) {
            0.0
        } else {
            f32::from_bits(self.volume.load(Ordering::Relaxed))
        }
    }
}

pub struct Monitor {
    _input: cpal::Stream,
    _output: cpal::Stream,
    /// Device buffer sizes plus the passthrough target, for the readout.
    pub nominal_latency_ms: f32,
}

const DEVICE_BUFFER: u32 = 128;

fn open_config(default: &cpal::SupportedStreamConfig, fixed: bool) -> cpal::StreamConfig {
    cpal::StreamConfig {
        channels: default.channels(),
        sample_rate: default.sample_rate(),
        buffer_size: if fixed { cpal::BufferSize::Fixed(DEVICE_BUFFER) } else { cpal::BufferSize::Default },
    }
}

fn accepts_fixed(config: &cpal::SupportedStreamConfig) -> bool {
    match config.buffer_size() {
        cpal::SupportedBufferSize::Range { min, max } => (*min..=*max).contains(&DEVICE_BUFFER),
        cpal::SupportedBufferSize::Unknown => false,
    }
}

impl Monitor {
    /// `input_id` / `output_id` of `None` mean the system default.
    pub fn start(input_id: Option<&str>, output_id: Option<&str>, shared: Arc<Shared>) -> Result<Self, String> {
        let host = cpal::default_host();
        let input = match input_id {
            Some(id) => find(&host, id).ok_or("Audio input is not connected")?,
            None => host.default_input_device().ok_or("No audio input")?,
        };
        let output = match output_id {
            Some(id) => find(&host, id).ok_or("Audio output is not connected")?,
            None => host.default_output_device().ok_or("No audio output")?,
        };
        let in_default = input.default_input_config().map_err(|e| e.to_string())?;
        let out_default = output.default_output_config().map_err(|e| e.to_string())?;
        let in_rate = in_default.sample_rate() as f64;
        let out_rate = out_default.sample_rate() as f64;
        let in_ch = in_default.channels() as usize;
        let out_ch = out_default.channels() as usize;
        log::info!(
            "audio in {in_rate} Hz {in_ch}ch {:?} {:?}; out {out_rate} Hz {out_ch}ch {:?} {:?}",
            in_default.sample_format(),
            in_default.buffer_size(),
            out_default.sample_format(),
            out_default.buffer_size()
        );

        // Half a second of stereo is far more than is ever buffered; the
        // headroom only matters if the output stalls.
        let (mut producer, consumer) = rtrb::RingBuffer::<f32>::new(in_rate as usize);

        let peak_shared = shared.clone();
        let input_cb = move |data: &[f32], _: &cpal::InputCallbackInfo| {
            let mut peak = 0f32;
            for frame in data.chunks_exact(in_ch) {
                let l = frame[0];
                let r = if in_ch > 1 { frame[1] } else { l };
                peak = peak.max(l.abs()).max(r.abs());
                if producer.slots() >= 2 {
                    let _ = producer.push(l);
                    let _ = producer.push(r);
                }
            }
            let prev = f32::from_bits(peak_shared.peak.load(Ordering::Relaxed));
            if peak > prev {
                peak_shared.peak.store(peak.to_bits(), Ordering::Relaxed);
            }
        };

        // Depth to hold in the buffer: enough to cover one burst from each
        // side, no more.
        let target = (DEVICE_BUFFER as f64 * 1.5 + DEVICE_BUFFER as f64 * in_rate / out_rate * 0.5).max(192.0);
        let mut resampler = Resampler::new(consumer, in_rate / out_rate, target);
        let out_shared = shared.clone();
        let mut gain = 0f32;
        let output_cb = move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
            let want = out_shared.gain();
            let frames = data.len() / out_ch;
            resampler.begin(frames);
            for frame in data.chunks_exact_mut(out_ch) {
                gain += (want - gain) * 0.002;
                let [l, r] = resampler.next();
                if out_ch == 1 {
                    frame[0] = (l + r) * 0.5 * gain;
                } else {
                    frame[0] = l * gain;
                    frame[1] = r * gain;
                    for s in &mut frame[2..] {
                        *s = 0.0;
                    }
                }
            }
            out_shared.buffered_us.store((resampler.depth() / in_rate * 1e6) as u32, Ordering::Relaxed);
            if resampler.take_underrun() {
                out_shared.underruns.fetch_add(1, Ordering::Relaxed);
            }
        };

        let fixed_in = accepts_fixed(&in_default);
        let fixed_out = accepts_fixed(&out_default);

        let input_stream = input
            .build_input_stream(open_config(&in_default, fixed_in), input_cb, |e| log::warn!("audio input: {e}"), None)
            .map_err(|e| format!("Audio input: {e}"))?;
        let output_stream = output
            .build_output_stream(
                open_config(&out_default, fixed_out),
                output_cb,
                |e| log::warn!("audio output: {e}"),
                None,
            )
            .map_err(|e| format!("Audio output: {e}"))?;
        input_stream.play().map_err(|e| e.to_string())?;
        output_stream.play().map_err(|e| e.to_string())?;

        let nominal_latency_ms =
            ((DEVICE_BUFFER as f64 + target) / in_rate + DEVICE_BUFFER as f64 / out_rate) as f32 * 1000.0;
        Ok(Self { _input: input_stream, _output: output_stream, nominal_latency_ms })
    }
}

/// An open microphone. Dropping it closes the device.
pub struct Mic {
    _stream: cpal::Stream,
}

/// The reading end of a microphone, handed to the recorder. It follows the
/// recording's clock the same way the monitor follows the speakers'.
pub struct MicSource {
    pending: Option<rtrb::Consumer<f32>>,
    resampler: Option<Resampler>,
    in_rate: f64,
    gain: Arc<AtomicU32>,
}

/// How much microphone to keep buffered. Capture audio arrives in blocks of
/// ten milliseconds or more, so this is deeper than the monitor's buffer.
const MIC_BUFFER_SECONDS: f64 = 0.04;

/// Open a microphone for mixing into a recording. `gain` holds an `f32`.
pub fn open_mic(id: &str, gain: Arc<AtomicU32>) -> Result<(Mic, MicSource), String> {
    let host = cpal::default_host();
    let input = find(&host, id).ok_or("Microphone is not connected")?;
    let config = input.default_input_config().map_err(|e| e.to_string())?;
    let in_rate = config.sample_rate() as f64;
    let channels = config.channels() as usize;
    let (mut producer, consumer) = rtrb::RingBuffer::<f32>::new(in_rate as usize * 2);
    let callback = move |data: &[f32], _: &cpal::InputCallbackInfo| {
        for frame in data.chunks_exact(channels) {
            // One voice: fold the first two channels to mono.
            let m = if channels > 1 { (frame[0] + frame[1]) * 0.5 } else { frame[0] };
            if producer.slots() >= 2 {
                let _ = producer.push(m);
                let _ = producer.push(m);
            }
        }
    };
    let stream = input
        .build_input_stream(open_config(&config, false), callback, |e| log::warn!("microphone: {e}"), None)
        .map_err(|e| format!("Microphone: {e}"))?;
    stream.play().map_err(|e| e.to_string())?;
    Ok((Mic { _stream: stream }, MicSource { pending: Some(consumer), resampler: None, in_rate, gain }))
}

impl MicSource {
    /// Add the microphone to a block of interleaved samples at `rate`.
    pub fn mix_into(&mut self, data: &mut [f32], channels: usize, rate: f64) {
        if channels == 0 || rate <= 0.0 {
            return;
        }
        if self.resampler.is_none() {
            let Some(consumer) = self.pending.take() else {
                return;
            };
            self.resampler = Some(Resampler::new(consumer, self.in_rate / rate, self.in_rate * MIC_BUFFER_SECONDS));
        }
        let Some(resampler) = &mut self.resampler else {
            return;
        };
        let gain = f32::from_bits(self.gain.load(Ordering::Relaxed));
        resampler.begin(data.len() / channels);
        for frame in data.chunks_exact_mut(channels) {
            let voice = resampler.next()[0] * gain;
            for s in frame {
                *s = (*s + voice).clamp(-1.0, 1.0);
            }
        }
    }
}

/// Pulls stereo frames from the ring at a continuously adjusted rate.
struct Resampler {
    consumer: rtrb::Consumer<f32>,
    /// Input frames per output frame, before drift correction.
    base_ratio: f64,
    ratio: f64,
    target: f64,
    max_target: f64,
    /// Fractional position between hist[1] and hist[2].
    frac: f64,
    hist: [[f32; 2]; 4],
    smoothed_depth: f64,
    priming: bool,
    underrun: bool,
}

impl Resampler {
    fn new(consumer: rtrb::Consumer<f32>, base_ratio: f64, target: f64) -> Self {
        Self {
            consumer,
            base_ratio,
            ratio: base_ratio,
            target,
            max_target: target * 4.0,
            frac: 0.0,
            hist: [[0.0; 2]; 4],
            smoothed_depth: target,
            priming: true,
            underrun: false,
        }
    }

    fn depth(&self) -> f64 {
        self.smoothed_depth
    }

    fn take_underrun(&mut self) -> bool {
        std::mem::take(&mut self.underrun)
    }

    /// Called once per output callback, before pulling frames.
    fn begin(&mut self, out_frames: usize) {
        let available = (self.consumer.slots() / 2) as f64;
        let needed = out_frames as f64 * self.base_ratio;

        if self.priming {
            // Wait until there is enough to play this callback and still
            // land on the target afterwards.
            if available >= needed + self.target {
                // Start exactly on target: anything older than that is
                // latency we would otherwise carry until the trim caught up.
                let excess = (available - needed - self.target) as usize;
                for _ in 0..excess * 2 {
                    let _ = self.consumer.pop();
                }
                self.priming = false;
                self.smoothed_depth = self.target;
            }
            return;
        }

        // Depth as it will stand at the end of this callback.
        let depth = available - needed;
        self.smoothed_depth += (depth - self.smoothed_depth) * 0.05;

        if depth > self.target * 6.0 {
            // The output stalled and a backlog built up. Drop it rather than
            // play the rest of the session late.
            let excess = (depth - self.target) as usize;
            for _ in 0..excess * 2 {
                let _ = self.consumer.pop();
            }
            self.smoothed_depth = self.target;
        }

        // Proportional trim, capped at half a percent: inaudible, and far
        // more than any pair of crystal clocks disagree by.
        let error = (self.smoothed_depth - self.target) / self.target;
        self.ratio = self.base_ratio * (1.0 + (error * 0.01).clamp(-0.005, 0.005));
    }

    fn pull(&mut self) -> bool {
        if self.consumer.slots() < 2 {
            return false;
        }
        let l = self.consumer.pop().unwrap_or(0.0);
        let r = self.consumer.pop().unwrap_or(0.0);
        self.hist = [self.hist[1], self.hist[2], self.hist[3], [l, r]];
        true
    }

    fn next(&mut self) -> [f32; 2] {
        if self.priming {
            return [0.0; 2];
        }
        self.frac += self.ratio;
        while self.frac >= 1.0 {
            if !self.pull() {
                self.priming = true;
                self.underrun = true;
                // Ran dry: this pair of devices needs more slack than the
                // starting guess. Deepen the buffer a step and hold it there.
                self.target = (self.target * 1.25).min(self.max_target);
                self.frac = 0.0;
                self.hist = [[0.0; 2]; 4];
                return [0.0; 2];
            }
            self.frac -= 1.0;
        }
        // Four-point Hermite between hist[1] and hist[2].
        let t = self.frac as f32;
        let mut out = [0.0; 2];
        for (c, sample) in out.iter_mut().enumerate() {
            let (p0, p1, p2, p3) = (self.hist[0][c], self.hist[1][c], self.hist[2][c], self.hist[3][c]);
            let a = -0.5 * p0 + 1.5 * p1 - 1.5 * p2 + 0.5 * p3;
            let b = p0 - 2.5 * p1 + 2.0 * p2 - 0.5 * p3;
            let c2 = -0.5 * p0 + 0.5 * p2;
            *sample = ((a * t + b) * t + c2) * t + p1;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Feed a sine through the resampler at a rate mismatch and check it
    /// comes out as a clean sine at the right pitch, with the buffer held.
    #[test]
    fn resampler_tracks_a_mismatched_clock() {
        let (in_rate, out_rate) = (48_000.0f64, 44_100.0f64);
        let (mut producer, consumer) = rtrb::RingBuffer::<f32>::new(48_000);
        let target = 256.0;
        let mut r = Resampler::new(consumer, in_rate / out_rate, target);
        let tone = 440.0;
        let mut phase = 0u64;
        // The input runs 0.1% fast, as a real pair of devices might.
        let drift = 1.001;
        let mut owed = 0.0f64;
        let mut out = Vec::new();
        for _ in 0..2000 {
            owed += 128.0 * in_rate / out_rate * drift;
            while owed >= 1.0 {
                let s = (phase as f64 * tone * std::f64::consts::TAU / in_rate).sin() as f32;
                let _ = producer.push(s);
                let _ = producer.push(s);
                phase += 1;
                owed -= 1.0;
            }
            r.begin(128);
            for _ in 0..128 {
                out.push(r.next()[0]);
            }
        }
        assert!(!r.take_underrun());
        assert!((r.depth() - target).abs() < target, "depth {}", r.depth());
        // Count zero crossings over the settled second half.
        let tail = &out[out.len() / 2..];
        let crossings = tail.windows(2).filter(|w| w[0] <= 0.0 && w[1] > 0.0).count() as f64;
        let hz = crossings / (tail.len() as f64 / out_rate);
        assert!((hz - tone * drift).abs() < 3.0, "pitch {hz}");
        assert!(tail.iter().all(|s| s.abs() <= 1.01));
    }
}
