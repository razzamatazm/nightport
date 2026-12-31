//! The one microphone, and who has it. A recording and the replay buffer mix
//! it in, and the mixer and the settings panel show its level. It is opened,
//! handed from one to the next and let go here, and nowhere else.

use std::sync::atomic::AtomicU32;
use std::sync::Arc;
use std::time::Instant;

use crate::audio::{self, Mic, MicSource};
use crate::record::Recorder;

/// What the microphone needs from the sound system and the recorder. The
/// tests put a fake here.
pub(super) trait Backend {
    /// An open device. Dropping it closes the device.
    type Stream;
    /// Its reading end, for the recorder.
    type Source;
    fn lost(&self, stream: &Self::Stream) -> bool;
    fn open(&self, id: &str) -> Result<(Self::Stream, Self::Source), String>;
    /// Mix `source` over the capture's sound in place of any before it, or
    /// stop mixing with `None`. Recordings and the replay buffer both get it.
    fn mix(&self, source: Option<Self::Source>);
}

/// The real devices and the app's recorder.
pub(super) struct Engines {
    pub recorder: Arc<Recorder>,
    /// Holds an `f32`.
    pub gain: Arc<AtomicU32>,
}

impl Backend for Engines {
    type Stream = Mic;
    type Source = MicSource;

    fn lost(&self, stream: &Mic) -> bool {
        stream.lost()
    }

    fn open(&self, id: &str) -> Result<(Mic, MicSource), String> {
        audio::open_mic(id, self.gain.clone())
    }

    fn mix(&self, source: Option<MicSource>) {
        self.recorder.set_mic(source);
    }
}

/// Who wants the microphone now.
#[derive(Clone, Copy)]
pub(super) struct Uses {
    /// A recording is running, with or without the microphone.
    pub recording: bool,
    /// A stopped recording is still being written out.
    pub finishing: bool,
    /// The replay buffer is running and carries sound.
    pub replay: bool,
    /// A panel that shows the level is open, and access was granted.
    pub meter: bool,
}

pub(super) struct Microphone<B: Backend = Engines> {
    backend: B,
    stream: Option<B::Stream>,
    /// The device `stream` was opened for, or the last one that failed to open.
    device: Option<String>,
    /// Why the last attempt to open a microphone failed.
    error: Option<String>,
    retry_at: Option<Instant>,
    /// True while a recording is holding `stream` open.
    recording: bool,
    /// True while the replay buffer is holding `stream` open.
    replay: bool,
}

impl<B: Backend> Microphone<B> {
    pub fn new(backend: B) -> Self {
        Self { backend, stream: None, device: None, error: None, retry_at: None, recording: false, replay: false }
    }

    /// The microphone while it is open, whoever has it.
    pub fn stream(&self) -> Option<&B::Stream> {
        self.stream.as_ref()
    }

    /// Why the microphone would not open, if it would not.
    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    /// Whether files get the microphone: a recording, a replay or both.
    pub fn mixed_in(&self) -> bool {
        self.stream.is_some() && (self.recording || self.replay)
    }

    /// Whether the replay buffer has the microphone.
    pub fn in_replay(&self) -> bool {
        self.stream.is_some() && self.replay
    }

    /// Hand the microphone to a recording that is about to start. On an
    /// error the recording has to do without.
    pub fn record(&mut self, id: &str) -> Result<(), String> {
        if self.replay
            && self.device.as_deref() == Some(id)
            && self.stream.as_ref().is_some_and(|stream| !self.backend.lost(stream))
        {
            // The replay buffer already mixes this microphone in, and the
            // recording gets the sound it is mixed into.
            self.recording = true;
            return Ok(());
        }
        // Replaces the one a level meter may have open.
        let source = match self.open(id) {
            Ok(source) => source,
            Err(error) => {
                self.retry_at = Some(Instant::now() + audio::REOPEN_INTERVAL);
                if self.replay {
                    self.backend.mix(None);
                    self.replay = false;
                }
                return Err(error);
            }
        };
        self.backend.mix(Some(source));
        self.recording = true;
        Ok(())
    }

    /// Open or close the microphone `wanted`: for the replay buffer, which
    /// mixes it in for as long as it runs, or else for the level meter in
    /// the mixer and the settings panel. A recording that mixes the
    /// microphone in holds it open whatever else happens, until the file has
    /// its last sound. Called every frame.
    pub fn follow(&mut self, wanted: Option<String>, uses: Uses) -> bool {
        self.follow_at(wanted, uses, Instant::now())
    }

    /// Return true once when a live stream is lost. The callback only sets
    /// a flag. Detaching and reopening both happen on the UI thread.
    fn follow_at(&mut self, wanted: Option<String>, uses: Uses, now: Instant) -> bool {
        let was_mixing = self.mixed_in();
        let file = uses.recording || uses.finishing;
        self.recording &= file;
        // A recording pins its original input, including the absence of one.
        let wanted = if self.recording { self.device.clone() } else { wanted };
        self.replay = uses.replay && (!file || self.recording) && wanted.is_some();
        let mix = self.recording || self.replay;
        let wanted = wanted.filter(|_| mix || uses.meter);
        let same = wanted == self.device;
        let lost = same && self.stream.as_ref().is_some_and(|stream| self.backend.lost(stream));
        if was_mixing && (!mix || !same || lost) {
            self.backend.mix(None);
        }
        if !same {
            self.close();
        }
        let Some(id) = wanted else { return false };
        if lost {
            self.stream = None;
            self.error = Some("Microphone disconnected. Trying to reconnect.".into());
            self.retry_at = Some(now + audio::REOPEN_INTERVAL);
            return true;
        }
        if same {
            if self.stream.is_some() {
                if !file {
                    self.error = None;
                }
                // A meter's unread source was discarded. Open a fresh one
                // when playback of its samples is needed for a file.
                if !mix || was_mixing {
                    return false;
                }
                self.stream = None;
            } else if self.retry_at.is_none_or(|at| now < at) {
                return false;
            }
        }
        match self.open(&id) {
            Ok(source) if mix => self.backend.mix(Some(source)),
            Ok(_) => {}
            Err(_) => {
                self.retry_at = Some(now + audio::REOPEN_INTERVAL);
                self.replay = false;
            }
        }
        false
    }

    /// The one place a microphone is opened. It takes the place of the one
    /// before only once it is open, so a failure leaves a meter running.
    fn open(&mut self, id: &str) -> Result<B::Source, String> {
        match self.backend.open(id) {
            Ok((stream, source)) => {
                self.retry_at = None;
                self.stream = Some(stream);
                self.device = Some(id.to_string());
                self.error = None;
                Ok(source)
            }
            Err(e) => {
                if self.stream.is_none() {
                    self.device = Some(id.to_string());
                }
                self.error = Some(e.clone());
                Err(e)
            }
        }
    }

    fn close(&mut self) {
        self.stream = None;
        self.device = None;
        self.error = None;
        self.retry_at = None;
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;

    use super::*;

    /// Stands in for the sound system and the recorder. As with the real
    /// ones, a device can be open twice, runs until its stream is dropped,
    /// and its source goes quiet with it. Streams are numbered from 0.
    #[derive(Default)]
    struct Fake {
        opened: RefCell<Vec<String>>,
        running: Rc<RefCell<Vec<usize>>>,
        mixed: Cell<Option<usize>>,
        /// How many times a device was asked for, whether it opened or not.
        asked: Cell<u32>,
        refuses: Cell<bool>,
        invalid: Cell<Option<usize>>,
    }

    struct FakeStream(usize, Rc<RefCell<Vec<usize>>>);

    impl Drop for FakeStream {
        fn drop(&mut self) {
            self.1.borrow_mut().retain(|n| *n != self.0);
        }
    }

    impl Backend for Fake {
        type Stream = FakeStream;
        type Source = usize;

        fn lost(&self, stream: &FakeStream) -> bool {
            self.invalid.get() == Some(stream.0)
        }

        fn open(&self, id: &str) -> Result<(FakeStream, usize), String> {
            self.asked.set(self.asked.get() + 1);
            if self.refuses.get() {
                return Err(format!("{id} is not connected"));
            }
            let n = self.opened.borrow().len();
            self.opened.borrow_mut().push(id.to_string());
            self.running.borrow_mut().push(n);
            Ok((FakeStream(n, self.running.clone()), n))
        }

        fn mix(&self, source: Option<usize>) {
            self.mixed.set(source);
        }
    }

    const NOTHING: Uses = Uses { recording: false, finishing: false, replay: false, meter: false };
    const METER: Uses = Uses { meter: true, ..NOTHING };
    const REPLAY: Uses = Uses { replay: true, ..NOTHING };
    const RECORDING: Uses = Uses { recording: true, ..NOTHING };
    const FINISHING: Uses = Uses { finishing: true, ..NOTHING };

    fn microphone() -> Microphone<Fake> {
        Microphone::new(Fake::default())
    }

    fn follow(mic: &mut Microphone<Fake>, id: &str, uses: Uses) {
        mic.follow(Some(id.to_string()), uses);
    }

    /// The streams that are open, and the one that is being mixed in.
    fn state(mic: &Microphone<Fake>) -> (Vec<usize>, Option<usize>) {
        (mic.backend.running.borrow().clone(), mic.backend.mixed.get())
    }

    #[test]
    fn a_failed_replay_releases_only_its_own_claim_until_options_change() {
        for other in [NOTHING, RECORDING, METER] {
            let recorder = Recorder::new();
            let mut options = crate::record::ReplayOptions {
                seconds: 30,
                with_audio: true,
                fps: 60.0,
                display_aspect: None,
                codec: Default::default(),
                quality: Default::default(),
            };
            let mut mic = microphone();
            let sync = |mic: &mut Microphone<Fake>, uses: Uses| {
                follow(mic, "headset", Uses { replay: recorder.replay_needs_mic(), ..uses });
            };
            recorder.set_replay(Some(options.clone()));
            sync(&mut mic, NOTHING);
            assert_eq!(state(&mic), (vec![0], Some(0)));
            if other.recording {
                mic.record("headset").unwrap();
            }
            recorder.simulate_replay_failure();
            sync(&mut mic, other);
            assert!(!mic.in_replay());
            assert!(recorder.take_replay_failure().is_some());
            recorder.set_replay(Some(options.clone()));
            sync(&mut mic, other);
            assert!(recorder.take_replay_failure().is_none());
            assert!(!recorder.replay_needs_mic());
            if other.recording {
                sync(&mut mic, FINISHING);
                assert_eq!(state(&mic), (vec![0], Some(0)));
            } else if other.meter {
                assert_eq!(state(&mic), (vec![0], None));
            }
            sync(&mut mic, NOTHING);
            assert_eq!(state(&mic), (vec![], None));
            options.seconds = 60;
            recorder.set_replay(Some(options));
            sync(&mut mic, NOTHING);
            assert_eq!(state(&mic), (vec![1], Some(1)));
        }
    }

    #[test]
    fn lost_streams_warn_once_and_retry_only_the_selected_input() {
        for recording in [false, true] {
            let mut mic = microphone();
            follow(&mut mic, "headset", REPLAY);
            if recording {
                mic.record("headset").unwrap();
            }
            let uses = Uses { recording, ..REPLAY };
            let now = Instant::now();
            let tick = |mic: &mut Microphone<Fake>, ms| {
                let id = if recording { "another" } else { "headset" };
                mic.follow_at(Some(id.into()), uses, now + std::time::Duration::from_millis(ms))
            };
            mic.backend.invalid.set(Some(0));
            mic.backend.refuses.set(true);
            assert!(tick(&mut mic, 0));
            assert_eq!(state(&mic), (vec![], None));
            assert!(!tick(&mut mic, 999));
            assert_eq!(mic.backend.asked.get(), 1);
            assert!(!tick(&mut mic, 1000));
            assert!(mic.error().is_some());
            mic.backend.refuses.set(false);
            assert!(!tick(&mut mic, 1999));
            assert_eq!(mic.backend.asked.get(), 2);
            assert!(!tick(&mut mic, 2000));
            assert!(!tick(&mut mic, 3000));
            assert_eq!(*mic.backend.opened.borrow(), ["headset", "headset"]);
            assert_eq!(state(&mic), (vec![1], Some(1)));
            assert_eq!(mic.error(), None);
        }
    }

    #[test]
    fn recovering_replay_cannot_add_audio_to_a_recording_that_started_without_it() {
        let mut mic = microphone();
        follow(&mut mic, "headset", REPLAY);
        mic.backend.invalid.set(Some(0));
        follow(&mut mic, "headset", REPLAY);
        mic.backend.refuses.set(true);
        mic.record("headset").unwrap_err();
        mic.backend.refuses.set(false);
        for uses in [RECORDING, FINISHING] {
            follow(&mut mic, "headset", Uses { replay: true, meter: true, ..uses });
            assert_eq!(mic.backend.mixed.get(), None);
        }
        follow(&mut mic, "headset", NOTHING);
        follow(&mut mic, "headset", REPLAY);
        assert_eq!(state(&mic), (vec![1], Some(1)));
    }

    #[test]
    fn the_meter_opens_the_microphone_and_mixes_nothing() {
        let mut mic = microphone();
        follow(&mut mic, "headset", NOTHING);
        assert_eq!(state(&mic), (vec![], None));
        follow(&mut mic, "headset", METER);
        follow(&mut mic, "headset", METER);
        assert_eq!(state(&mic), (vec![0], None));
        assert!(!mic.mixed_in());
        // Another choice while the panel is open.
        follow(&mut mic, "webcam", METER);
        assert_eq!(state(&mic), (vec![1], None));
        assert_eq!(*mic.backend.opened.borrow(), ["headset", "webcam"]);
        follow(&mut mic, "webcam", NOTHING);
        assert_eq!(state(&mic), (vec![], None));
    }

    #[test]
    fn a_recording_takes_the_microphone_from_the_meter() {
        let mut mic = microphone();
        follow(&mut mic, "headset", METER);
        mic.record("headset").unwrap();
        follow(&mut mic, "headset", Uses { meter: true, ..RECORDING });
        assert_eq!(state(&mic), (vec![1], Some(1)));
        // The panel closing does not take it away.
        follow(&mut mic, "headset", RECORDING);
        assert_eq!(state(&mic), (vec![1], Some(1)));
        assert!(mic.mixed_in());
    }

    #[test]
    fn a_recording_keeps_the_microphone_it_began_with() {
        let mut mic = microphone();
        mic.record("headset").unwrap();
        follow(&mut mic, "webcam", Uses { replay: true, meter: true, ..RECORDING });
        mic.follow(None, RECORDING);
        assert_eq!(state(&mic), (vec![0], Some(0)));
    }

    #[test]
    fn the_microphone_is_let_go_after_the_files_last_sound() {
        let mut mic = microphone();
        mic.record("headset").unwrap();
        follow(&mut mic, "headset", RECORDING);
        follow(&mut mic, "headset", FINISHING);
        assert_eq!(state(&mic), (vec![0], Some(0)));
        follow(&mut mic, "headset", NOTHING);
        assert_eq!(state(&mic), (vec![], None));
        assert!(!mic.mixed_in());
    }

    #[test]
    fn the_replay_buffers_microphone_carries_on_through_a_recording() {
        let mut mic = microphone();
        follow(&mut mic, "headset", REPLAY);
        assert_eq!(state(&mic), (vec![0], Some(0)));
        mic.record("headset").unwrap();
        for uses in [RECORDING, FINISHING, NOTHING] {
            follow(&mut mic, "headset", Uses { replay: true, ..uses });
            assert_eq!(state(&mic), (vec![0], Some(0)));
        }
        assert!(mic.in_replay());
        // And with the buffer turned off, it closes.
        follow(&mut mic, "headset", NOTHING);
        assert_eq!(state(&mic), (vec![], None));
        assert!(!mic.in_replay());
    }

    #[test]
    fn the_buffer_going_away_leaves_a_recording_its_microphone() {
        let mut mic = microphone();
        follow(&mut mic, "headset", REPLAY);
        mic.record("headset").unwrap();
        follow(&mut mic, "headset", RECORDING);
        assert_eq!(state(&mic), (vec![0], Some(0)));
        follow(&mut mic, "headset", NOTHING);
        assert_eq!(state(&mic), (vec![], None));
    }

    #[test]
    fn the_buffer_carries_on_with_a_finished_recordings_microphone() {
        let mut mic = microphone();
        mic.record("headset").unwrap();
        follow(&mut mic, "headset", Uses { replay: true, ..RECORDING });
        follow(&mut mic, "headset", REPLAY);
        assert_eq!(state(&mic), (vec![0], Some(0)));
        assert!(mic.in_replay());
    }

    #[test]
    fn the_buffer_takes_the_microphone_up_only_between_recordings() {
        let mut mic = microphone();
        // This recording began without a microphone, so `record` was not called.
        let both = Uses { replay: true, ..RECORDING };
        follow(&mut mic, "headset", both);
        assert_eq!(state(&mic), (vec![], None));
        // The meter may use it meanwhile, and is not mixed in.
        follow(&mut mic, "headset", Uses { meter: true, ..both });
        assert_eq!(state(&mic), (vec![0], None));
        assert!(!mic.mixed_in());
        // The meter's stream has been unread, so the buffer gets a new one.
        follow(&mut mic, "headset", Uses { meter: true, ..REPLAY });
        assert_eq!(state(&mic), (vec![1], Some(1)));
    }

    #[test]
    fn a_failed_open_is_not_repeated_each_frame_and_a_new_choice_is_immediate() {
        for uses in [METER, REPLAY] {
            let mut mic = microphone();
            mic.backend.refuses.set(true);
            for _ in 0..3 {
                follow(&mut mic, "headset", uses);
            }
            assert_eq!(mic.backend.asked.get(), 1);
            assert_eq!(mic.error(), Some("headset is not connected"));
            assert_eq!(state(&mic), (vec![], None));
            // Another choice is a change, and so is the first one again.
            follow(&mut mic, "webcam", uses);
            assert_eq!(mic.error(), Some("webcam is not connected"));
            mic.backend.refuses.set(false);
            follow(&mut mic, "headset", uses);
            assert_eq!((mic.backend.asked.get(), mic.error()), (3, None));
            assert!(mic.stream().is_some());
        }
    }

    #[test]
    fn a_failed_open_sets_the_same_error_whoever_asked() {
        let mut metered = microphone();
        metered.backend.refuses.set(true);
        follow(&mut metered, "headset", METER);

        let mut recorded = microphone();
        recorded.backend.refuses.set(true);
        let told = recorded.record("headset").unwrap_err();
        assert_eq!(recorded.error(), Some(told.as_str()));
        assert_eq!(recorded.error(), metered.error());
        assert!(!recorded.mixed_in());
        // The recording runs without it. A panel shows why, and does not try again.
        for _ in 0..3 {
            follow(&mut recorded, "headset", Uses { meter: true, ..RECORDING });
        }
        assert_eq!(recorded.error(), Some(told.as_str()));
        assert_eq!(recorded.backend.asked.get(), 1);
        // The next recording does.
        recorded.backend.refuses.set(false);
        recorded.record("headset").unwrap();
        assert_eq!(recorded.error(), None);
    }

    #[test]
    fn a_recording_that_cannot_open_the_microphone_leaves_the_meter_running() {
        let mut mic = microphone();
        follow(&mut mic, "headset", METER);
        mic.backend.refuses.set(true);
        mic.record("headset").unwrap_err();
        follow(&mut mic, "headset", Uses { meter: true, ..RECORDING });
        assert_eq!(state(&mic), (vec![0], None));
        assert_eq!(mic.error(), Some("headset is not connected"));
        // Afterwards the meter shows its level again, not why the recording
        // went without.
        follow(&mut mic, "headset", METER);
        assert_eq!(state(&mic), (vec![0], None));
        assert_eq!(mic.error(), None);
    }

    #[test]
    fn another_microphone_replaces_the_one_the_replay_buffer_has() {
        let mut mic = microphone();
        follow(&mut mic, "headset", REPLAY);
        follow(&mut mic, "webcam", REPLAY);
        assert_eq!(state(&mic), (vec![1], Some(1)));
        // One that will not open leaves nothing mixed in, not the old one.
        mic.backend.refuses.set(true);
        follow(&mut mic, "headset", REPLAY);
        assert_eq!(state(&mic), (vec![], None));
        assert!(!mic.in_replay());
    }

    #[test]
    fn a_recording_gets_the_microphone_it_asked_for_not_the_replay_buffers() {
        let mut mic = microphone();
        follow(&mut mic, "headset", REPLAY);
        mic.record("webcam").unwrap();
        assert_eq!(state(&mic), (vec![1], Some(1)));
        assert_eq!(*mic.backend.opened.borrow(), ["headset", "webcam"]);
    }
}
