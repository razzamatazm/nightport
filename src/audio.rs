//! Audio monitoring: capture card in, speakers out, as little buffering as
//! the two devices allow.
//!
//! The input and output devices run on separate clocks (and often separate
//! sample rates), so the output side resamples continuously and trims its
//! rate by a fraction of a percent to hold the buffer at a fixed depth.
//! That keeps latency constant for hours instead of drifting or clicking.

use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::capture::{self, VideoDevice};

#[derive(Clone, Debug, PartialEq)]
pub struct AudioDevice {
    /// CoreAudio UID, which is the same string AVFoundation uses for the
    /// device, or the endpoint id on Windows.
    pub id: String,
    pub name: String,
    /// The physical device this is a part of. See `VideoDevice::unit`.
    pub unit: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AudioDevices {
    pub inputs: Vec<AudioDevice>,
    pub outputs: Vec<AudioDevice>,
    /// Id of the output the system currently plays through, if there is one.
    pub default_output: Option<String>,
}

impl AudioDevices {
    /// The input that carries a capture device's sound: one that is part of
    /// the same physical device, or else one that shares its name. Many cards
    /// name the two parts differently, "USB Video" and "USB Digital Audio".
    pub fn input_of(&self, video: &VideoDevice) -> Option<&AudioDevice> {
        let together: Vec<_> = self.inputs.iter().filter(|d| d.unit.is_some() && d.unit == video.unit).collect();
        // An input known to be part of something else is not this card's, whatever its name: it can
        // be a webcam's microphone.
        let unknown: Vec<_> = self.inputs.iter().filter(|d| d.unit.is_none() || video.unit.is_none()).collect();
        // A card can have a line input too, so the name still counts among its own.
        named(&together, &video.name).or_else(|| together.first().copied()).or_else(|| named(&unknown, &video.name))
    }

    /// The microphone that belongs to a webcam. On a Mac the built-in camera's
    /// is the built-in microphone, which shares nothing with it but the case.
    pub fn mic_of(&self, webcam: &VideoDevice) -> Option<&AudioDevice> {
        let maker_of = maker(&webcam.name);
        let mut unknown = self.inputs.iter().filter(|d| d.unit.is_none() || webcam.unit.is_none());
        let built_in = webcam.name.starts_with("FaceTime");
        self.input_of(webcam)
            .or_else(|| unknown.find(|d| !maker_of.is_empty() && maker(&d.name) == maker_of))
            .or_else(|| self.inputs.iter().find(|d| built_in && d.id == "BuiltInMicrophoneDevice"))
    }
}

/// A name without the words that only say which half of a device it is, so
/// that "Camo Camera" and "Camo Microphone" come out the same.
fn maker(name: &str) -> String {
    let part = |w: &&str| !["camera", "webcam", "cam", "microphone", "mic", "audio"].contains(w);
    name.to_lowercase().split_whitespace().filter(part).collect::<Vec<_>>().join(" ")
}

/// The input called `name`, or whose name holds it or is held in it.
/// Windows puts its own words round a device's name: "HD (ShadowCast 3)".
fn named<'a>(inputs: &[&'a AudioDevice], name: &str) -> Option<&'a AudioDevice> {
    let lower = name.to_lowercase();
    let near = |d: &&&AudioDevice| {
        let n = d.name.to_lowercase();
        n.contains(&lower) || lower.contains(&n)
    };
    inputs.iter().find(|d| d.name == name).or_else(|| inputs.iter().find(near)).copied()
}

pub fn devices() -> AudioDevices {
    let host = cpal::default_host();
    let mut out = AudioDevices {
        default_output: host.default_output_device().and_then(|d| d.id().ok()).map(|id| id.id().to_string()),
        ..Default::default()
    };
    let Ok(all) = host.devices() else {
        return out;
    };
    for d in all {
        let (Ok(id), Ok(desc)) = (d.id(), d.description()) else {
            continue;
        };
        let id = id.id().to_string();
        let dev = AudioDevice { unit: capture::unit_of_sound(&id), name: desc.name().to_string(), id };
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
    find_in(host.devices().ok()?, id)
}

fn find_in(mut devices: cpal::Devices, id: &str) -> Option<cpal::Device> {
    devices.find(|d| d.id().is_ok_and(|i| i.id() == id))
}

pub const PLAYBACK_RATE: usize = 48_000;
pub type Pcm = Vec<[i16; 2]>;

/// Rewind controls for the monitor. A missing clip means live sound.
/// An empty one keeps it muted while the decoder is still working.
#[derive(Default)]
pub struct Playback {
    target: AtomicU64,
    current: AtomicPtr<Pcm>,
    readers: AtomicUsize,
    pending: AtomicBool,
    // Only the UI takes this lock. Keep ownership here even when the last
    // callback using a replaced clip finishes on the audio thread.
    clips: parking_lot::Mutex<Vec<Arc<Pcm>>>,
}

impl Playback {
    pub fn load(&self, pcm: Pcm) {
        self.publish(Some(Arc::new(pcm)));
    }

    pub fn stop(&self) {
        self.publish(None);
    }

    fn publish(&self, pcm: Option<Arc<Pcm>>) {
        let mut clips = self.clips.lock();
        let ptr = pcm.as_ref().map_or(std::ptr::null_mut(), |p| Arc::as_ptr(p).cast_mut());
        clips.extend(pcm);
        self.current.store(ptr, Ordering::SeqCst);
        self.collect(&mut clips);
    }

    /// Retry from the UI after a load or stop overlapped an output buffer.
    pub fn reclaim(&self) {
        if self.pending.load(Ordering::Relaxed) {
            self.collect(&mut self.clips.lock());
        }
    }

    fn collect(&self, clips: &mut Vec<Arc<Pcm>>) {
        let busy = self.readers.load(Ordering::SeqCst) != 0;
        if !busy {
            let current = self.current.load(Ordering::SeqCst);
            clips.retain(|pcm| std::ptr::eq(Arc::as_ptr(pcm), current));
        }
        self.pending.store(busy, Ordering::Relaxed);
    }

    pub fn follow(&self, seconds: f64, speed: f64) {
        // One snapshot, even when a seek and a speed change coincide.
        let frame = (seconds * PLAYBACK_RATE as f64).round() as u32;
        self.target.store((u64::from(frame) << 32) | u64::from((speed as f32).to_bits()), Ordering::Relaxed);
    }

    fn buffer<'a>(&'a self, cursor: &'a mut Cursor, rate: f64) -> PlaybackBuffer<'a> {
        self.readers.fetch_add(1, Ordering::SeqCst);
        let pcm = self.current.load(Ordering::SeqCst);
        let target = self.target.load(Ordering::Relaxed);
        let speed = f32::from_bits(target as u32) as f64;
        // Correct drift only on fresh UI updates. Between them the output
        // clock must keep advancing, even if the UI stalls.
        if pcm.is_null() {
            cursor.last = None;
        } else if cursor.last != Some(target) {
            let frame = (target >> 32) as f64;
            if cursor.last.is_none() || speed == 0. || (cursor.frame - frame).abs() > 0.065 * PLAYBACK_RATE as f64 {
                cursor.frame = frame;
            }
            cursor.last = Some(target);
        }
        PlaybackBuffer { readers: &self.readers, pcm, step: speed * PLAYBACK_RATE as f64 / rate, cursor }
    }
}

/// Only the output callback advances the playhead between UI updates.
#[derive(Default)]
struct Cursor {
    last: Option<u64>,
    frame: f64,
}

struct PlaybackBuffer<'a> {
    readers: &'a AtomicUsize,
    pcm: *const Pcm,
    step: f64,
    cursor: &'a mut Cursor,
}

impl Drop for PlaybackBuffer<'_> {
    fn drop(&mut self) {
        self.readers.fetch_sub(1, Ordering::SeqCst);
    }
}

impl PlaybackBuffer<'_> {
    fn next(&mut self) -> Option<[f32; 2]> {
        // SAFETY: Only immutable clips in 'clips' are published. In the
        // SeqCst order a reader seeing the old pointer registered before
        // its replacement, hence before collect checks readers. Drop
        // unregisters it only after the last use of the borrowed samples.
        let pcm = unsafe { self.pcm.as_ref() }?;
        if self.step == 0. {
            return Some([0.; 2]);
        }
        let i = self.cursor.frame as usize;
        self.cursor.frame += self.step;
        Some(pcm.get(i).map_or([0.; 2], |frame| frame.map(|s| s as f32 / 32768.)))
    }
}

/// Values shared between the UI and the audio callbacks.
pub struct Shared {
    playback: Playback,
    volume: AtomicU32,
    muted: AtomicBool,
    peak: AtomicU32,
    buffered_us: AtomicU32,
    pub underruns: AtomicU32,
}

impl Shared {
    pub fn new(volume: f32) -> Arc<Self> {
        Arc::new(Self {
            playback: Default::default(),
            volume: AtomicU32::new(volume.to_bits()),
            muted: AtomicBool::new(false),
            peak: AtomicU32::new(0),
            buffered_us: AtomicU32::new(0),
            underruns: AtomicU32::new(0),
        })
    }
    pub fn playback(&self) -> &Playback {
        &self.playback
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
    /// Set by either stream's error callback once the stream has stopped
    /// for good and only reopening will bring the sound back.
    lost: Arc<AtomicBool>,
    started: Instant,
    /// Device buffer sizes plus the passthrough target, for the readout.
    pub nominal_latency_ms: f32,
}

/// The least time a monitor runs before a lost stream may replace it, so a
/// device that fails every time it is opened is retried at this pace and
/// not once a frame.
pub const REOPEN_INTERVAL: Duration = Duration::from_secs(1);

/// Error callback for a monitor or microphone stream. cpal pauses a stream whose
/// device went away or changed its sample rate and never resumes it, so
/// those are flagged for the owner to reopen. The rest are only logged: a
/// default output that changed keeps playing through the new device, and
/// the device watcher restarts the monitor to suit it.
fn stream_error(side: &'static str, lost: Arc<AtomicBool>) -> impl FnMut(cpal::Error) + Send + 'static {
    move |e| {
        if matches!(e.kind(), cpal::ErrorKind::DeviceNotAvailable | cpal::ErrorKind::StreamInvalidated)
            && lost.swap(true, Ordering::Relaxed)
        {
            return;
        }
        log::warn!("audio {side}: {e}");
    }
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
    /// `input_id` / `output_id` of `None` mean the system default. An output
    /// opened as the default follows the system to a new default by itself,
    /// but keeps the rate and buffer chosen for the old device: restart the
    /// monitor to fit the new one.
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
        let mut resampler = Resampler::new(consumer, in_rate / out_rate, target, out_rate);
        let out_shared = shared.clone();
        let mut cursor = Cursor::default();
        let mut gain = 0f32;
        let output_cb = move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
            let want = out_shared.gain();
            let frames = data.len() / out_ch;
            resampler.begin(frames);
            let mut playback = out_shared.playback.buffer(&mut cursor, out_rate);
            for frame in data.chunks_exact_mut(out_ch) {
                gain += (want - gain) * 0.002;
                // Always drain live audio, even while reviewing a clip.
                let live = resampler.next();
                let [l, r] = playback.next().unwrap_or(live);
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

        let lost = Arc::new(AtomicBool::new(false));
        let input_stream = input
            .build_input_stream(open_config(&in_default, fixed_in), input_cb, stream_error("input", lost.clone()), None)
            .map_err(|e| format!("Audio input: {e}"))?;
        let output_stream = output
            .build_output_stream(
                open_config(&out_default, fixed_out),
                output_cb,
                stream_error("output", lost.clone()),
                None,
            )
            .map_err(|e| format!("Audio output: {e}"))?;
        input_stream.play().map_err(|e| e.to_string())?;
        output_stream.play().map_err(|e| e.to_string())?;

        let nominal_latency_ms =
            ((DEVICE_BUFFER as f64 + target) / in_rate + DEVICE_BUFFER as f64 / out_rate) as f32 * 1000.0;
        Ok(Self { _input: input_stream, _output: output_stream, lost, started: Instant::now(), nominal_latency_ms })
    }

    /// True once a stream has stopped for good and the monitor has run long
    /// enough to be worth replacing. Cheap enough to ask every frame.
    pub fn needs_restart(&self) -> bool {
        self.lost.load(Ordering::Relaxed) && self.started.elapsed() >= REOPEN_INTERVAL
    }
}

/// An open microphone. Dropping it closes the device.
pub struct Mic {
    lost: Arc<AtomicBool>,
    _stream: cpal::Stream,
    peak: Arc<AtomicU32>,
    gain: Arc<AtomicU32>,
}

impl Mic {
    pub fn lost(&self) -> bool {
        self.lost.load(Ordering::Relaxed)
    }

    /// Peak level since the last call, 0..1, with the gain applied: what
    /// a recording would be given.
    pub fn take_peak(&self) -> f32 {
        let peak = f32::from_bits(self.peak.swap(0, Ordering::Relaxed));
        (peak * f32::from_bits(self.gain.load(Ordering::Relaxed))).clamp(0.0, 1.0)
    }
}

/// Where a peak sits on a meter that runs from -60 dB to full scale. A
/// linear meter would show speech as a sliver and room noise as nothing;
/// on this one a live microphone always shows something and only digital
/// silence shows an empty bar.
pub fn meter_position(peak: f32) -> f32 {
    if peak <= 0.0 {
        return 0.0;
    }
    ((20.0 * peak.log10() + 60.0) / 60.0).clamp(0.0, 1.0)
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

/// Open a microphone, for mixing into a recording or for its level alone.
/// `gain` holds an `f32`.
pub fn open_mic(id: &str, gain: Arc<AtomicU32>) -> Result<(Mic, MicSource), cpal::Error> {
    let host = cpal::default_host();
    let input = find_in(host.devices()?, id)
        .ok_or_else(|| cpal::Error::with_message(cpal::ErrorKind::DeviceNotAvailable, "Microphone is not connected"))?;
    let config = input.default_input_config()?;
    let in_rate = config.sample_rate() as f64;
    let channels = config.channels() as usize;
    let (mut producer, consumer) = rtrb::RingBuffer::<f32>::new(in_rate as usize * 2);
    let peak = Arc::new(AtomicU32::new(0));
    let loudest = peak.clone();
    let callback = move |data: &[f32], _: &cpal::InputCallbackInfo| {
        let mut peak = 0f32;
        for frame in data.chunks_exact(channels) {
            // One voice: fold the first two channels to mono.
            let m = if channels > 1 { (frame[0] + frame[1]) * 0.5 } else { frame[0] };
            peak = peak.max(m.abs());
            // With nothing reading the other end (the meter alone), the
            // ring fills and stays full.
            if producer.slots() >= 2 {
                let _ = producer.push(m);
                let _ = producer.push(m);
            }
        }
        if peak > f32::from_bits(loudest.load(Ordering::Relaxed)) {
            loudest.store(peak.to_bits(), Ordering::Relaxed);
        }
    };
    let lost = Arc::new(AtomicBool::new(false));
    let stream = input
        .build_input_stream(open_config(&config, false), callback, stream_error("microphone", lost.clone()), None)
        .map_err(|e| cpal::Error::with_message(e.kind(), format!("Microphone: {e}")))?;
    stream.play()?;
    let mic = Mic { lost, _stream: stream, peak, gain: gain.clone() };
    Ok((mic, MicSource { pending: Some(consumer), resampler: None, in_rate, gain }))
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
            self.resampler =
                Some(Resampler::new(consumer, self.in_rate / rate, self.in_rate * MIC_BUFFER_SECONDS, rate));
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
    /// Depth to hold, in input frames: `start_target` deepened by `steps`.
    target: f64,
    start_target: f64,
    max_target: f64,
    /// How many times the target has been deepened and not yet eased back.
    steps: i32,
    /// Output frames played since the last underrun or step down. The
    /// resampler has no clock, so time is counted in frames.
    clean: u64,
    /// Clean output frames required before the next step down.
    hold: u64,
    base_hold: u64,
    /// The last change to the target was a step down that has not yet
    /// lasted a full hold.
    probing: bool,
    /// Fractional position between hist[1] and hist[2].
    frac: f64,
    hist: [[f32; 2]; 4],
    smoothed_depth: f64,
    priming: bool,
    underrun: bool,
}

/// Each underrun deepens the target by this factor, and each step down
/// undoes one.
const TARGET_STEP: f64 = 1.25;
/// Seconds without an underrun before the target eases back one step.
const DECAY_SECONDS: f64 = 30.0;
/// A step down that is followed by an underrun was a step too far. The wait
/// before the next attempt grows by this factor each time, up to the cap.
const DECAY_BACKOFF: u64 = 4;
const DECAY_BACKOFF_CAP: u64 = 16;

impl Resampler {
    /// `out_rate` is the rate `next` is called at, used only to count time.
    fn new(consumer: rtrb::Consumer<f32>, base_ratio: f64, target: f64, out_rate: f64) -> Self {
        let base_hold = (out_rate * DECAY_SECONDS).max(1.0) as u64;
        Self {
            consumer,
            base_ratio,
            ratio: base_ratio,
            target,
            start_target: target,
            max_target: target * 4.0,
            steps: 0,
            clean: 0,
            hold: base_hold,
            base_hold,
            probing: false,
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

    fn set_steps(&mut self, steps: i32) {
        self.steps = steps;
        // Computed from the start each time so that stepping up and back
        // down lands exactly on the starting depth.
        self.target = (self.start_target * TARGET_STEP.powi(steps)).min(self.max_target);
    }

    /// Ease the target back toward its starting depth after a clean stretch,
    /// so an early burst of dropouts does not cost latency all session.
    fn decay(&mut self, out_frames: usize) {
        self.clean += out_frames as u64;
        if self.clean < self.hold {
            return;
        }
        self.clean = 0;
        if self.probing {
            // The last step down lasted a full hold: this depth is safe, so
            // the next attempt need not wait any longer than usual.
            self.probing = false;
            self.hold = self.base_hold;
        }
        if self.steps > 0 {
            // No samples are dropped here. The trim in `begin` plays the
            // surplus out a fraction of a percent fast.
            self.set_steps(self.steps - 1);
            self.probing = true;
        }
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

        self.decay(out_frames);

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
                // starting guess. Deepen the buffer a step and hold it there
                // until a clean stretch earns a step back.
                if self.target < self.max_target {
                    self.set_steps(self.steps + 1);
                }
                self.clean = 0;
                if self.probing {
                    // Stepping down caused this. Wait much longer before
                    // trying that depth again, or the two would alternate
                    // and click every half minute.
                    self.probing = false;
                    self.hold = (self.hold * DECAY_BACKOFF).min(self.base_hold * DECAY_BACKOFF_CAP);
                }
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

    #[test]
    fn playback_advances_at_each_speed_across_buffers_and_stops_at_the_end() {
        let playback = Playback::default();
        playback.load((1..=8).map(|n| [n, -n]).collect());
        for speed in [0.25, 0.5, 1., 2.] {
            let mut cursor = Cursor::default();
            playback.follow(0., speed);
            for i in 0..36 {
                let mut buffer = playback.buffer(&mut cursor, PLAYBACK_RATE as f64);
                let frame = (i as f64 * speed) as usize;
                let value = if frame < 8 { (frame + 1) as f32 / 32768. } else { 0. };
                assert_eq!(buffer.next(), Some([value, -value]));
            }
            assert_eq!(cursor.frame, 36. * speed);
        }
    }

    #[test]
    fn review_mutes_live_sound_even_while_paused_or_waiting_for_pcm() {
        let playback = Playback::default();
        let mut cursor = Cursor::default();
        playback.load(Vec::new());
        playback.follow(0., 1.);
        assert_eq!(playback.buffer(&mut cursor, 24_000.).next(), Some([0.; 2]));
        playback.follow(0., 0.);
        playback.load(vec![[16384; 2]; 4]);
        assert_eq!(playback.buffer(&mut cursor, 24_000.).next(), Some([0.; 2]));
        assert_eq!(cursor.frame, 0.);
        playback.follow(0., 1.);
        assert_eq!(playback.buffer(&mut cursor, 24_000.).next(), Some([0.5; 2]));
        assert_eq!(cursor.frame, 2.);
        playback.stop();
        assert_eq!(playback.buffer(&mut cursor, 24_000.).next(), None);
    }

    #[test]
    fn loading_and_seeking_during_output_never_waits_or_drops_pcm_on_the_callback() {
        use std::sync::mpsc::channel;

        let playback = Playback::default();
        playback.load(vec![[8192; 2]; BLOCK]);
        playback.follow(0., 1.);
        let first = Arc::downgrade(&playback.clips.lock()[0]);
        let (started, wait_for_start) = channel();
        let (resume, wait_for_resume) = channel();
        let (done, wait_for_output) = channel();
        let timeout = Duration::from_secs(3);
        std::thread::scope(|scope| {
            let sound = &playback;
            scope.spawn(move || {
                let mut cursor = Cursor::default();
                {
                    let mut buffer = sound.buffer(&mut cursor, PLAYBACK_RATE as f64);
                    assert_eq!(buffer.next(), Some([0.25; 2]));
                    started.send(()).unwrap();
                    wait_for_resume.recv_timeout(timeout).unwrap();
                    for _ in 1..BLOCK {
                        assert_eq!(buffer.next(), Some([0.25; 2]));
                    }
                }
                {
                    let mut buffer = sound.buffer(&mut cursor, PLAYBACK_RATE as f64);
                    for _ in 0..BLOCK {
                        assert_eq!(buffer.next(), Some([0.5; 2]));
                    }
                }
                done.send(()).unwrap();
            });
            wait_for_start.recv_timeout(timeout).unwrap();
            let mut next = vec![[0; 2]; PLAYBACK_RATE];
            next[PLAYBACK_RATE / 2..].fill([16384; 2]);
            playback.load(next);
            playback.follow(0.5, 2.);
            playback.reclaim();
            assert_eq!(first.strong_count(), 1);
            // Keep the UI lock held through the rest of this buffer and
            // the entire next one. The audio thread must finish anyway.
            let _held = playback.clips.lock();
            resume.send(()).unwrap();
            wait_for_output.recv_timeout(timeout).unwrap();
        });
        assert_eq!(first.strong_count(), 1);
        playback.reclaim();
        assert_eq!(first.strong_count(), 0);
    }

    #[test]
    fn only_terminal_stream_errors_require_reopening() {
        for kind in [cpal::ErrorKind::DeviceNotAvailable, cpal::ErrorKind::StreamInvalidated] {
            let lost = Arc::new(AtomicBool::new(false));
            let mut report = stream_error("microphone", lost.clone());
            report(cpal::ErrorKind::Xrun.into());
            assert!(!lost.load(Ordering::Relaxed));
            report(kind.into());
            assert!(lost.load(Ordering::Relaxed));
        }
    }

    /// Feed a sine through the resampler at a rate mismatch and check it
    /// comes out as a clean sine at the right pitch, with the buffer held.
    #[test]
    fn resampler_tracks_a_mismatched_clock() {
        let (in_rate, out_rate) = (48_000.0f64, 44_100.0f64);
        let (mut producer, consumer) = rtrb::RingBuffer::<f32>::new(48_000);
        let target = 256.0;
        let mut r = Resampler::new(consumer, in_rate / out_rate, target, out_rate);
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

    #[test]
    fn the_meter_runs_from_minus_sixty_decibels() {
        assert_eq!(meter_position(0.0), 0.0);
        assert_eq!(meter_position(0.0005), 0.0);
        assert!((meter_position(0.001) - 0.0).abs() < 1e-4);
        assert!((meter_position(0.0316) - 0.5).abs() < 0.01);
        assert_eq!(meter_position(1.0), 1.0);
        assert_eq!(meter_position(4.0), 1.0);
    }

    const RATE: f64 = 48_000.0;
    const BLOCK: usize = 128;
    const START: f64 = 256.0;

    /// A resampler between two devices at the same rate, and the feeding
    /// end of its ring.
    fn matched() -> (rtrb::Producer<f32>, Resampler) {
        let (producer, consumer) = rtrb::RingBuffer::<f32>::new(RATE as usize);
        (producer, Resampler::new(consumer, 1.0, START, RATE))
    }

    /// Run for `seconds` with the input keeping pace, and report whether
    /// the buffer ran dry.
    fn run_clean(producer: &mut rtrb::Producer<f32>, r: &mut Resampler, seconds: f64) -> bool {
        let mut underrun = false;
        for _ in 0..(seconds * RATE / BLOCK as f64).ceil() as usize {
            for _ in 0..BLOCK * 2 {
                let _ = producer.push(0.25);
            }
            r.begin(BLOCK);
            for _ in 0..BLOCK {
                r.next();
            }
            underrun |= r.take_underrun();
        }
        underrun
    }

    /// Stop the input until the buffer runs dry once.
    fn starve(r: &mut Resampler) {
        for _ in 0..1000 {
            r.begin(BLOCK);
            for _ in 0..BLOCK {
                r.next();
            }
            if r.take_underrun() {
                return;
            }
        }
        panic!("the buffer never ran dry");
    }

    #[test]
    fn target_returns_to_start_after_a_long_clean_run() {
        let (mut producer, mut r) = matched();
        for _ in 0..3 {
            // Long enough to fill and play, far too short to decay.
            assert!(!run_clean(&mut producer, &mut r, 1.0));
            starve(&mut r);
        }
        assert!((r.target - START * TARGET_STEP.powi(3)).abs() < 1e-9, "target {}", r.target);
        // One step every thirty clean seconds, and stepping down must not
        // itself run the buffer dry.
        assert!(!run_clean(&mut producer, &mut r, DECAY_SECONDS * 2.0 + 1.0));
        assert!(r.target > START, "target {}", r.target);
        assert!(!run_clean(&mut producer, &mut r, DECAY_SECONDS + 1.0));
        assert_eq!(r.target, START);
        assert!((r.depth() - START).abs() < START * 0.1, "depth {}", r.depth());
    }

    #[test]
    fn target_never_goes_below_start() {
        let (mut producer, mut r) = matched();
        assert!(!run_clean(&mut producer, &mut r, DECAY_SECONDS * 4.0));
        assert_eq!(r.target, START);
        // The same holds after coming back down from a deeper buffer.
        starve(&mut r);
        assert!(r.target > START);
        assert!(!run_clean(&mut producer, &mut r, DECAY_SECONDS * 6.0));
        assert_eq!(r.target, START);
    }

    #[test]
    fn a_step_down_that_underruns_is_held_much_longer() {
        let (mut producer, mut r) = matched();
        assert!(!run_clean(&mut producer, &mut r, 1.0));
        starve(&mut r);
        let deepened = r.target;
        assert!(!run_clean(&mut producer, &mut r, DECAY_SECONDS + 1.0));
        assert_eq!(r.target, START);
        // Running dry straight after the step down puts the depth back.
        starve(&mut r);
        assert_eq!(r.target, deepened);
        // The usual wait no longer earns a step down.
        assert!(!run_clean(&mut producer, &mut r, DECAY_SECONDS * 2.0));
        assert_eq!(r.target, deepened);
        // The longer one does.
        let wait = DECAY_SECONDS * DECAY_BACKOFF as f64;
        assert!(!run_clean(&mut producer, &mut r, wait - DECAY_SECONDS * 2.0 + 1.0));
        assert_eq!(r.target, START);
        // And a step down that lasts restores the usual wait.
        assert!(!run_clean(&mut producer, &mut r, wait + 1.0));
        starve(&mut r);
        assert!(!run_clean(&mut producer, &mut r, DECAY_SECONDS + 1.0));
        assert_eq!(r.target, START);
    }

    fn input(name: &str, unit: Option<&str>) -> AudioDevice {
        AudioDevice { id: name.into(), name: name.into(), unit: unit.map(String::from) }
    }

    fn sound_of(name: &str, unit: Option<&str>, inputs: Vec<AudioDevice>) -> Option<String> {
        let video = VideoDevice { id: "v".into(), name: name.into(), unit: unit.map(String::from), modes: Vec::new() };
        AudioDevices { inputs, ..Default::default() }.input_of(&video).map(|d| d.name.clone())
    }

    #[test]
    fn a_cards_sound_is_found_by_the_device_it_is_part_of() {
        let inputs = || {
            vec![
                input("Microphone (USB Video Mic)", Some("webcam")),
                input("Line (Card)", Some("card")),
                input("HDMI (Card Pro)", Some("card")),
                input("Digital Audio Interface (USB Digital Audio)", Some("stick")),
            ]
        };
        let found = |name, unit| sound_of(name, unit, inputs());
        assert_eq!(found("USB Video", Some("stick")).unwrap(), "Digital Audio Interface (USB Digital Audio)");
        // Of a card's own inputs, the one with its name.
        assert_eq!(found("Card Pro", Some("card")).unwrap(), "HDMI (Card Pro)");
        assert_eq!(found("Something", Some("card")).unwrap(), "Line (Card)");
        // A card with no sound input of its own does not get the webcam's.
        assert_eq!(found("USB Video", Some("silent")), None);
    }

    #[test]
    fn a_name_will_do_when_the_device_is_not_known() {
        let inputs = || vec![input("Microphone (Webcam)", None), input("HD (ShadowCast 3)", None)];
        assert_eq!(sound_of("ShadowCast 3", None, inputs()).unwrap(), "HD (ShadowCast 3)");
        assert_eq!(sound_of("ShadowCast 3", Some("card"), inputs()).unwrap(), "HD (ShadowCast 3)");
        assert_eq!(sound_of("USB Video", None, inputs()), None);
    }

    #[test]
    fn a_webcam_has_its_own_microphone() {
        let mut inputs = vec![
            input("BlackHole 2ch", None),
            input("MacBook Pro Microphone", None),
            input("Camo Microphone", None),
            input("USB Audio", Some("headset")),
        ];
        inputs[1].id = "BuiltInMicrophoneDevice".into();
        let devices = AudioDevices { inputs, ..Default::default() };
        let mic = |name: &str, unit: Option<&str>| {
            let webcam =
                VideoDevice { id: "v".into(), name: name.into(), unit: unit.map(String::from), modes: Vec::new() };
            devices.mic_of(&webcam).map(|d| d.name.clone())
        };
        assert_eq!(mic("Camo Camera", None).unwrap(), "Camo Microphone");
        assert_eq!(mic("FaceTime HD Camera", None).unwrap(), "MacBook Pro Microphone");
        assert_eq!(mic("Webcam", None), None);
        // Known to be another device's, whatever the names say.
        assert_eq!(mic("USB Camera", Some("webcam")), None);
    }
}
