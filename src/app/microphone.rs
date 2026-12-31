//! The one microphone, and who has it. A recording and the replay buffer mix
//! it in, and the mixer and the settings panel show its level. It is opened,
//! handed from one to the next and let go here, and nowhere else.

use std::sync::atomic::AtomicU32;
use std::sync::Arc;

use crate::audio::{self, Mic, MicSource};
use crate::record::Recorder;

/// What the microphone needs from the sound system and the recorder. The
/// tests put a fake here.
pub(super) trait Backend {
    /// An open device. Dropping it closes the device.
    type Stream;
    /// Its reading end, for the recorder.
    type Source;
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
    /// True while a recording is holding `stream` open.
    recording: bool,
    /// True while the replay buffer is holding `stream` open.
    replay: bool,
}

impl<B: Backend> Microphone<B> {
    pub fn new(backend: B) -> Self {
        Self { backend, stream: None, device: None, error: None, recording: false, replay: false }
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
        self.recording || self.replay
    }

    /// Whether the replay buffer has the microphone.
    pub fn in_replay(&self) -> bool {
        self.replay
    }

    /// Hand the microphone to a recording that is about to start. On an
    /// error the recording has to do without.
    pub fn record(&mut self, id: &str) -> Result<(), String> {
        if self.replay && self.device.as_deref() == Some(id) && self.stream.is_some() {
            // The replay buffer already mixes this microphone in, and the
            // recording gets the sound it is mixed into.
            self.recording = true;
            return Ok(());
        }
        // Replaces the one a level meter may have open.
        let source = self.open(id)?;
        self.backend.mix(Some(source));
        self.recording = true;
        Ok(())
    }

    /// Open or close the microphone `wanted`: for the replay buffer, which
    /// mixes it in for as long as it runs, or else for the level meter in
    /// the mixer and the settings panel. A recording that mixes the
    /// microphone in holds it open whatever else happens, until the file has
    /// its last sound. Called every frame.
    pub fn follow(&mut self, wanted: Option<String>, uses: Uses) {
        if self.recording && (uses.recording || uses.finishing) {
            return;
        }
        if self.stream.is_some() && !uses.recording {
            // Why a recording went without the microphone. That recording is
            // over, and the meter's stream works.
            self.error = None;
        }
        // A recording that has just finished leaves its microphone open and mixing.
        let was_mixing = std::mem::take(&mut self.recording) || self.replay;
        // The buffer takes the microphone up between recordings, not part
        // way through one that began without it.
        let for_replay = uses.replay && (self.replay || !uses.recording);
        if let Some(id) = wanted.as_deref().filter(|_| for_replay) {
            let same = self.device.as_deref() == Some(id);
            if same && was_mixing && self.stream.is_some() {
                // Mixing it already: carry on with the same stream.
                self.replay = true;
                return;
            }
            if same && self.stream.is_none() && self.error.is_some() {
                // It would not open, and nothing has changed since.
                return;
            }
            self.backend.mix(None);
            self.close();
            if let Ok(source) = self.open(id) {
                self.backend.mix(Some(source));
                self.replay = true;
            }
            return;
        }
        if was_mixing {
            // The file has its last sound, or the buffer is off: stop mixing.
            self.backend.mix(None);
            self.close();
        }
        let wanted = wanted.filter(|_| uses.meter);
        if wanted == self.device {
            return;
        }
        self.close();
        if let Some(id) = &wanted {
            // Only the level is wanted here; the reading end is dropped.
            let _ = self.open(id);
        }
    }

    /// The one place a microphone is opened. It takes the place of the one
    /// before only once it is open, so a failure leaves a meter running.
    fn open(&mut self, id: &str) -> Result<B::Source, String> {
        match self.backend.open(id) {
            Ok((stream, source)) => {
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
        self.replay = false;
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
    fn a_microphone_that_will_not_open_is_not_tried_again_until_something_changes() {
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
