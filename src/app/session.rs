//! Which devices are in use, and keeping the capture engines in step with that.

use super::*;

impl App {
    pub(super) fn camera_permission(&self) -> Permission {
        let (cached, at) = self.permission.get();
        // A grant never reverts while the app runs. Anything else is
        // rechecked now and then, in case it changed in the system's settings.
        if cached == Permission::Granted || at.elapsed() < Duration::from_millis(500) {
            return cached;
        }
        let now = capture::camera_permission();
        self.permission.set((now, Instant::now()));
        now
    }

    pub(super) fn mic_permission(&self) -> Permission {
        let (cached, at) = self.mic_access.get();
        if cached == Permission::Granted || at.elapsed() < Duration::from_millis(500) {
            return cached;
        }
        let now = capture::microphone_permission();
        self.mic_access.set((now, Instant::now()));
        now
    }

    /// Keep the replay buffer in step with the settings and the session:
    /// on while the setting is on and a session is live, with what a
    /// recording started now would hold.
    ///
    /// Anything but the length starts the buffer again, and the shape the
    /// picture is shown at changes with every step of a window being
    /// resized, so new options are only passed on once they have held for
    /// a moment. Turning the buffer off is passed on at once.
    fn sync_replay(&mut self) {
        let want = self.main_active.as_ref().filter(|_| self.settings.replay_on).map(|req| record::ReplayOptions {
            seconds: self.settings.replay_length(),
            with_audio: req.audio_device_id.is_some() && self.mic_permission() == Permission::Granted,
            fps: req.fps,
            display_aspect: self.shown_aspect().map(f64::from),
            codec: self.settings.codec,
            quality: self.settings.quality,
        });
        if want == self.replay_set {
            self.replay_next = None;
            return;
        }
        if let Some(options) = &want {
            match &self.replay_next {
                Some((next, since)) if next == options && since.elapsed() >= Duration::from_millis(400) => {}
                Some((next, _)) if next == options => return,
                _ => {
                    self.replay_next = Some((options.clone(), Instant::now()));
                    return;
                }
            }
        }
        self.replay_next = None;
        self.recorder.set_replay(want.clone());
        self.replay_set = want;
    }

    /// Open or close the microphone: for the replay buffer, which mixes it
    /// in for as long as it runs, or else for the level meter in the
    /// mixer and the settings panel. A recording that mixes the microphone in holds it
    /// open whatever else happens, until the file has its last sound.
    fn sync_mic(&mut self) {
        let recording = self.recorder.elapsed().is_some();
        if self.rec_has_mic && (recording || self.recorder.busy()) {
            return;
        }
        // A recording that has just finished leaves its microphone open and mixing.
        let was_mixing = std::mem::take(&mut self.rec_has_mic) || self.replay_has_mic;
        // The buffer takes the microphone up between recordings, not part
        // way through one that began without it.
        let for_replay = self
            .mic_id()
            .filter(|_| self.replay_set.as_ref().is_some_and(|replay| replay.with_audio))
            .filter(|_| self.replay_has_mic || !recording);
        if let Some(id) = for_replay {
            let same = self.mic_for.as_ref() == Some(&id);
            if same && was_mixing && self.mic.is_some() {
                // Mixing it already: carry on with the same stream.
                self.replay_has_mic = true;
                return;
            }
            if same && self.mic.is_none() && self.mic_error.is_some() {
                // It would not open, and nothing has changed since.
                return;
            }
            self.recorder.set_mic(None);
            self.mic = None;
            self.mic_error = None;
            self.replay_has_mic = false;
            match audio::open_mic(&id, self.mic_gain.clone()) {
                Ok((mic, source)) => {
                    self.mic = Some(mic);
                    self.recorder.set_mic(Some(source));
                    self.replay_has_mic = true;
                }
                Err(e) => self.mic_error = Some(e),
            }
            self.mic_for = Some(id);
            return;
        }
        if was_mixing {
            // The file has its last sound, or the buffer is off: stop mixing.
            self.recorder.set_mic(None);
            self.replay_has_mic = false;
            self.mic = None;
            self.mic_for = None;
        }
        let metered = (self.settings_open || self.mixer_open) && self.mic_permission() == Permission::Granted;
        let wanted = self.mic_id().filter(|_| metered);
        if wanted == self.mic_for {
            return;
        }
        self.mic = None;
        self.mic_error = None;
        if let Some(id) = &wanted {
            // Only the level is wanted here; the reading end is dropped.
            match audio::open_mic(id, self.mic_gain.clone()) {
                Ok((mic, _)) => self.mic = Some(mic),
                Err(e) => self.mic_error = Some(e),
            }
        }
        self.mic_for = wanted;
    }

    // -- device resolution ---------------------------------------------------

    /// The capture device in use, if it is connected.
    pub(super) fn main_device(&self) -> Option<&VideoDevice> {
        main_of(&self.devices.video, self.settings.video_device.as_deref())
    }

    /// Resolution and rate to ask this device for.
    pub(super) fn resolved_mode(&self, dev: &VideoDevice) -> (u32, u32, f64) {
        let s = &self.settings;
        let resolutions = dev.resolutions();
        let (w, h) = if resolutions.contains(&(s.width, s.height)) {
            (s.width, s.height)
        } else if resolutions.contains(&(1920, 1080)) {
            (1920, 1080)
        } else {
            resolutions.first().copied().unwrap_or((1920, 1080))
        };
        let rates = dev.frame_rates(w, h);
        let fps =
            if rates.iter().any(|r| (r - s.fps).abs() < 0.01) { s.fps } else { rates.first().copied().unwrap_or(60.0) };
        (w, h, fps)
    }

    /// Audio input to monitor. Follows the capture device unless the user
    /// chose one. Never falls back to a microphone: that would feed the
    /// room back through the speakers.
    pub(super) fn audio_input(&self) -> Option<&AudioDevice> {
        let inputs = &self.devices.audio.inputs;
        if let Some(id) = &self.settings.audio_input {
            return inputs.iter().find(|d| &d.id == id);
        }
        // Only a capture card's own sound is followed. A webcam picked as
        // the picture would otherwise bring its microphone with it.
        self.devices.audio.input_of(self.main_device().filter(|d| d.is_card())?)
    }

    /// The microphone of the inset's camera.
    pub(super) fn webcam_mic(&self) -> Option<&AudioDevice> {
        self.devices.audio.mic_of(self.pip_device()?)
    }

    /// Id of the microphone to open. `None` when it is off, or is the
    /// webcam's and there is none.
    pub(super) fn mic_id(&self) -> Option<String> {
        let chosen = self.settings.mic_device.as_ref()?;
        if chosen == settings::WEBCAM_MIC {
            return self.webcam_mic().map(|d| d.id.clone());
        }
        Some(chosen.clone())
    }

    pub(super) fn desired_main(&self) -> Option<StartRequest> {
        if !self.want_running || self.camera_permission() != Permission::Granted {
            return None;
        }
        let dev = self.main_device()?;
        let (w, h, fps) = self.resolved_mode(dev);
        let mode = dev.pick_mode(w, h, fps, self.settings.format.as_deref())?;
        Some(StartRequest {
            device_id: dev.id.clone(),
            fps: fps.min(mode.max_fps),
            mode: mode.clone(),
            audio_device_id: self.audio_input().map(|a| a.id.clone()),
        })
    }

    pub(super) fn pip_device(&self) -> Option<&VideoDevice> {
        let main_id = self.main_device().map(|d| d.id.as_str());
        let others = || self.devices.video.iter().filter(move |d| Some(d.id.as_str()) != main_id);
        if let Some(id) = &self.settings.pip_device {
            if let Some(d) = others().find(|d| &d.id == id) {
                return Some(d);
            }
        }
        others().find(|d| !is_virtual(&d.name) && !d.is_card()).or_else(|| others().next())
    }

    pub(super) fn desired_pip(&self) -> Option<StartRequest> {
        if !self.settings.pip_on || self.main_active.is_none() {
            return None;
        }
        let dev = self.pip_device()?;
        let mode = dev.pick_mode(1280, 720, 30.0, None)?;
        Some(StartRequest {
            device_id: dev.id.clone(),
            fps: mode.max_fps.min(30.0),
            mode: mode.clone(),
            audio_device_id: None,
        })
    }

    // -- engines -------------------------------------------------------------

    pub(super) fn sync_engines(&mut self) {
        // A session that was showing a picture has stopped by itself. The recording is
        // finished with what it has, and the session tried again in a moment: by then a
        // card that was unplugged has left the list, and is waited for.
        if let (true, CaptureState::Failed(reason)) = (self.main_src.size().is_some(), self.main.state()) {
            self.stop_recording();
            self.notify(format!("Capture stopped: {reason}"), None, true);
            self.main_retry = Some(Instant::now() + Duration::from_secs(2));
        }
        let waiting = self.main_retry.is_some_and(|at| Instant::now() < at);
        let desired = if waiting { None } else { self.desired_main() };
        if desired != self.main_active {
            match &desired {
                Some(req) => self.main.start(req.clone()),
                None => {
                    self.main.stop();
                    self.main_src.clear();
                    self.frame_info = None;
                }
            }
            self.main_active = desired;
        }

        let desired = self.desired_pip();
        if desired != self.pip_active {
            match &desired {
                Some(req) => self.pip.start(req.clone()),
                None => self.pip.stop(),
            }
            self.pip_src.clear();
            self.pip_active = desired;
        }

        // Audio follows the picture: on once frames are flowing.
        let running = matches!(self.main.state(), CaptureState::Running(_));
        if running != self.awake.is_some() {
            self.awake = running.then(crate::power::Awake::hold);
        }
        let key = if running {
            self.audio_input().map(|input| {
                // A chosen output that is unplugged drops out of the list,
                // which falls back to the default; it is taken up again
                // when the list shows it once more.
                let audio = &self.devices.audio;
                let chosen_output =
                    self.settings.audio_output.clone().filter(|id| audio.outputs.iter().any(|d| &d.id == id));
                // The default's id comes from the device watcher's list.
                // Asking the system here would cost a call every frame.
                let default_output = if chosen_output.is_none() { audio.default_output.clone() } else { None };
                MonitorKey { input: input.id.clone(), chosen_output, default_output }
            })
        } else {
            None
        };
        // A stream that lost its device stays silent until it is reopened.
        if self.monitor.as_ref().is_some_and(Monitor::needs_restart) {
            self.monitor_key = None;
        }
        if key != self.monitor_key {
            self.monitor = None;
            self.monitor_error = None;
            if let Some(key) = &key {
                // The default is opened as the default, not by its id, so
                // the system carries the sound across a change by itself
                // until the watcher notices and the monitor is reopened.
                match Monitor::start(Some(&key.input), key.chosen_output.as_deref(), self.audio_shared.clone()) {
                    Ok(m) => self.monitor = Some(m),
                    Err(e) => self.monitor_error = Some(e),
                }
            }
            self.monitor_key = key;
        }
        self.sync_replay();
        self.sync_mic();
        self.recorder.set_levels(self.settings.levels);
        self.recorder.set_inset(self.inset_spec());
        let mic_gain = if self.settings.mic_on { self.settings.mic_gain } else { 0.0 };
        self.mic_gain.store(mic_gain.to_bits(), std::sync::atomic::Ordering::Relaxed);
        if let Some(reason) = self.recorder.take_failure() {
            self.notify(format!("Recording stopped: {reason}"), None, true);
        }
        if let Some(reason) = self.recorder.take_replay_failure() {
            self.notify(format!("Instant replay stopped: {reason}"), None, true);
        }
        self.audio_shared.set_volume(self.settings.volume);
        self.audio_shared.set_muted(!self.settings.audio_on);
    }

    pub(super) fn start_session(&mut self) {
        self.want_running = true;
        match self.camera_permission() {
            Permission::NotDetermined => {
                let tx = self.events_tx.clone();
                capture::request_camera(move |_| {
                    let _ = tx.send(Event::PermissionChanged);
                });
            }
            Permission::Granted => self.ask_for_audio(),
            Permission::Denied => {}
        }
    }

    pub(super) fn ask_for_audio(&self) {
        if capture::microphone_permission() == Permission::NotDetermined {
            let tx = self.events_tx.clone();
            capture::request_microphone(move |_| {
                let _ = tx.send(Event::PermissionChanged);
            });
        }
    }

    pub(super) fn end_session(&mut self) {
        self.stop_recording();
        self.want_running = false;
    }
}

/// The device to show, of those connected. One the user chose is waited for
/// when unplugged. With no choice only a capture card will do: a webcam is
/// never turned on unless the user picked it.
fn main_of<'a>(connected: &'a [VideoDevice], chosen: Option<&str>) -> Option<&'a VideoDevice> {
    if let Some(id) = chosen {
        return connected.iter().find(|d| d.id == id);
    }
    connected
        .iter()
        .find(|d| {
            let n = d.name.to_lowercase();
            n.contains("shadowcast") || n.contains("genki")
        })
        .or_else(|| connected.iter().find(|d| d.is_card()))
}

#[cfg(test)]
mod tests {
    use super::{main_of, VideoDevice};

    fn connected(names: &[&str]) -> Vec<VideoDevice> {
        names
            .iter()
            .map(|n| VideoDevice { id: format!("id of {n}"), name: n.to_string(), unit: None, modes: Vec::new() })
            .collect()
    }

    #[test]
    fn a_webcam_is_only_used_when_chosen() {
        let name = |d: Option<&VideoDevice>| d.map(|d| d.name.clone());
        let webcams = connected(&["FaceTime HD Camera", "Camo Camera"]);
        assert_eq!(name(main_of(&webcams, None)), None);
        assert_eq!(name(main_of(&webcams, Some("id of Camo Camera"))).as_deref(), Some("Camo Camera"));

        let with_card = connected(&["FaceTime HD Camera", "Cam Link 4K"]);
        assert_eq!(name(main_of(&with_card, None)).as_deref(), Some("Cam Link 4K"));
        // A chosen card that is unplugged is waited for, not replaced.
        assert_eq!(name(main_of(&webcams, Some("id of Cam Link 4K"))), None);
    }
}
