//! What should run: which device, at which mode, with which sound. Worked
//! out from the settings and what is connected, and from nothing else, so
//! the rules can be tested without a window.

use super::Devices;
use crate::audio::AudioDevice;
use crate::capture::{Permission, StartRequest, VideoDevice, VideoMode};
use crate::settings::{Settings, WEBCAM_MIC};

/// Everything that follows from the settings and the connected devices.
/// `sync_engines` makes `main`, `pip` and `sound` so; the rest is for the
/// panels to show and for the microphone.
#[derive(Debug, PartialEq)]
pub(super) struct Choice<'a> {
    /// The capture device in use, if it is connected, running or not.
    pub picture: Option<Picture<'a>>,
    /// The session that should run, if one should.
    pub main: Option<StartRequest>,
    /// The inset camera's session. Only runs beside a main one.
    pub pip: Option<StartRequest>,
    /// Audio input to monitor once the picture is running.
    pub sound: Option<&'a AudioDevice>,
    /// The microphone of the inset's camera, whether the inset is on or not.
    pub webcam_mic: Option<&'a AudioDevice>,
    /// Id of the microphone to open. `None` when it is off, or is the
    /// webcam's and there is none.
    pub mic: Option<String>,
}

/// A capture device, and the resolution and rate to ask it for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Picture<'a> {
    pub device: &'a VideoDevice,
    pub width: u32,
    pub height: u32,
    pub fps: f64,
    /// `None` when the device lists no modes.
    pub mode: Option<&'a VideoMode>,
}

const VIRTUAL_HINTS: [&str; 8] = ["camo", "virtual", "obs", "snap camera", "ndi", "manycam", "xsplit", "desk view"];

impl<'a> Choice<'a> {
    /// `camera` is the system's leave to use cameras. `run` is whether the
    /// user has a session on, and it is not waiting to be tried again.
    pub fn new(settings: &Settings, devices: &'a Devices, camera: Permission, run: bool) -> Self {
        let audio = &devices.audio;
        let device = main_device(&devices.video, settings.video_device.as_deref());
        let picture = device.map(|device| Picture::of(device, settings));
        let sound = match &settings.audio_input {
            Some(id) => audio.inputs.iter().find(|d| &d.id == id),
            // Never falls back to a microphone: that would feed the room back
            // through the speakers. Only a capture card's own sound is
            // followed, as a webcam picked as the picture would otherwise
            // bring its microphone with it.
            None => device.filter(|d| d.is_card()).and_then(|d| audio.input_of(d)),
        };
        let main = picture.filter(|_| run && camera == Permission::Granted).and_then(|p| {
            let mode = p.mode?;
            Some(StartRequest {
                device_id: p.device.id.clone(),
                fps: p.fps.min(mode.max_fps),
                mode: mode.clone(),
                audio_device_id: sound.map(|a| a.id.clone()),
            })
        });

        let webcam = pip_device(&devices.video, device, settings.pip_device.as_deref());
        let pip = webcam.filter(|_| settings.pip_on && main.is_some()).and_then(|device| {
            let mode = device.pick_mode(1280, 720, 30.0, None)?;
            Some(StartRequest {
                device_id: device.id.clone(),
                fps: mode.max_fps.min(30.0),
                mode: mode.clone(),
                audio_device_id: None,
            })
        });
        let webcam_mic = webcam.and_then(|d| audio.mic_of(d));
        let mic = match settings.mic_device.as_deref() {
            Some(WEBCAM_MIC) => webcam_mic.map(|d| d.id.clone()),
            chosen => chosen.map(String::from),
        };
        Self { picture, main, pip, sound, webcam_mic, mic }
    }
}

impl<'a> Picture<'a> {
    /// The resolution and rate in the settings where the device has them.
    /// Without the resolution it is 1080p, or else the largest there is, and
    /// without the rate the highest at that resolution.
    fn of(device: &'a VideoDevice, settings: &Settings) -> Self {
        let resolutions = device.resolutions();
        let (width, height) = [(settings.width, settings.height), (1920, 1080)]
            .into_iter()
            .find(|size| resolutions.contains(size))
            .or_else(|| resolutions.first().copied())
            .unwrap_or((1920, 1080));
        let rates = device.frame_rates(width, height);
        let fps = if rates.iter().any(|r| (r - settings.fps).abs() < 0.01) {
            settings.fps
        } else {
            rates.first().copied().unwrap_or(60.0)
        };
        let mode = device.pick_mode(width, height, fps, settings.format.as_deref());
        Self { device, width, height, fps, mode }
    }
}

/// The device to show, of those connected. One the user chose is waited for
/// when unplugged. With no choice only a capture card will do: a webcam is
/// never turned on unless the user picked it.
fn main_device<'a>(connected: &'a [VideoDevice], chosen: Option<&str>) -> Option<&'a VideoDevice> {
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

/// The inset's camera: any device but the main one. Another stands in for a
/// chosen one that is unplugged, a real webcam before anything else.
fn pip_device<'a>(
    connected: &'a [VideoDevice],
    main: Option<&VideoDevice>,
    chosen: Option<&str>,
) -> Option<&'a VideoDevice> {
    let others = || connected.iter().filter(|d| main.is_none_or(|main| d.id != main.id));
    others()
        .find(|d| Some(d.id.as_str()) == chosen)
        .or_else(|| others().find(|d| !is_virtual(&d.name) && !d.is_card()))
        .or_else(|| others().next())
}

fn is_virtual(name: &str) -> bool {
    let n = name.to_lowercase();
    VIRTUAL_HINTS.iter().any(|h| n.contains(h))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::AudioDevices;
    use crate::capture::FourCc;

    const CARD: &str = "Cam Link 4K";
    const WEBCAM: &str = "Logitech BRIO";
    const VIRTUAL: &str = "OBS Virtual Camera";

    /// A device whose id is "id of" its name, part of a unit of the same
    /// name, with modes given as width, height, rate and format.
    fn video(name: &str, modes: &[(u32, u32, f64, &[u8; 4])]) -> VideoDevice {
        let mode = |&(width, height, fps, code): &(u32, u32, f64, &[u8; 4])| VideoMode {
            width,
            height,
            fourcc: FourCc::new(code),
            max_fps: fps,
            min_fps: fps,
            compressed: false,
            format_index: 0,
            range_index: 0,
        };
        VideoDevice {
            id: format!("id of {name}"),
            name: name.into(),
            unit: Some(name.into()),
            modes: modes.iter().map(mode).collect(),
        }
    }

    /// The sound input that is part of the device called `of`.
    fn input(of: &str) -> AudioDevice {
        AudioDevice { id: format!("sound of {of}"), name: format!("{of} Audio"), unit: Some(of.into()) }
    }

    fn card() -> VideoDevice {
        video(
            CARD,
            &[
                (3840, 2160, 30.0, b"NV12"),
                (1920, 1080, 60.0, b"NV12"),
                (1920, 1080, 60.0, b"YUY2"),
                (1920, 1080, 30.0, b"YUY2"),
                (1280, 720, 120.0, b"NV12"),
                (1280, 720, 60.0, b"NV12"),
            ],
        )
    }

    fn webcam(name: &str) -> VideoDevice {
        video(name, &[(1920, 1080, 30.0, b"NV12"), (1280, 720, 60.0, b"NV12"), (1280, 720, 30.0, b"NV12")])
    }

    /// These devices, each with a sound input of its own.
    fn connected(video: Vec<VideoDevice>) -> Devices {
        let inputs = video.iter().map(|d| input(&d.name)).collect();
        Devices { video, audio: AudioDevices { inputs, ..Default::default() } }
    }

    fn id_of(name: &str) -> Option<String> {
        Some(format!("id of {name}"))
    }

    /// The choice while a session is on and cameras are allowed.
    fn live<'a>(settings: &Settings, devices: &'a Devices) -> Choice<'a> {
        Choice::new(settings, devices, Permission::Granted, true)
    }

    /// The devices the two sessions would open.
    fn opened(choice: &Choice) -> (Option<String>, Option<String>) {
        let id = |request: &Option<StartRequest>| request.as_ref().map(|r| r.device_id.clone());
        (id(&choice.main), id(&choice.pip))
    }

    #[test]
    fn a_webcam_is_the_picture_only_when_chosen() {
        let devices = connected(vec![webcam(WEBCAM), webcam(VIRTUAL)]);
        let mut settings = Settings::default();
        assert_eq!(live(&settings, &devices).picture, None);
        assert_eq!(opened(&live(&settings, &devices)), (None, None));

        settings.video_device = id_of(VIRTUAL);
        assert_eq!(opened(&live(&settings, &devices)), (id_of(VIRTUAL), None));

        let devices = connected(vec![webcam(WEBCAM), card(), webcam("ShadowCast 3")]);
        settings.video_device = None;
        assert_eq!(opened(&live(&settings, &devices)), (id_of("ShadowCast 3"), None));
        let devices = connected(vec![webcam(WEBCAM), card()]);
        assert_eq!(opened(&live(&settings, &devices)), (id_of(CARD), None));
    }

    /// What is asked for and what is shown, given the resolution and rate in the settings.
    fn asked(device: VideoDevice, width: u32, height: u32, fps: f64) -> (u32, u32, f64) {
        let devices = connected(vec![device]);
        let settings = Settings { width, height, fps, ..Default::default() };
        let choice = live(&settings, &devices);
        let (picture, main) = (choice.picture.unwrap(), choice.main.unwrap());
        let shown = (picture.width, picture.height, picture.fps);
        assert_eq!((main.mode.width, main.mode.height, main.fps), shown);
        shown
    }

    #[test]
    fn a_resolution_or_rate_the_device_lacks_is_replaced() {
        // Nothing chosen: 1080p at its highest rate, not the largest picture.
        assert_eq!(asked(card(), 0, 0, 0.0), (1920, 1080, 60.0));
        // Both there.
        assert_eq!(asked(card(), 1920, 1080, 30.0), (1920, 1080, 30.0));
        assert_eq!(asked(card(), 1280, 720, 60.0), (1280, 720, 60.0));
        // The rate is missing at that resolution: the highest there.
        assert_eq!(asked(card(), 3840, 2160, 60.0), (3840, 2160, 30.0));
        assert_eq!(asked(card(), 1280, 720, 30.0), (1280, 720, 120.0));
        // The resolution is missing: 1080p, and the rate still counts.
        assert_eq!(asked(card(), 2560, 1440, 30.0), (1920, 1080, 30.0));
        assert_eq!(asked(card(), 2560, 1440, 120.0), (1920, 1080, 60.0));
        // No 1080p either: the largest.
        let small = || video("HDMI", &[(640, 480, 30.0, b"YUY2"), (1280, 720, 50.0, b"YUY2")]);
        assert_eq!(asked(small(), 1920, 1080, 60.0), (1280, 720, 50.0));
    }

    #[test]
    fn a_rate_as_good_as_the_devices_own_is_never_asked_for_above_it() {
        let ntsc = || video("HDMI", &[(1920, 1080, 59.94, b"YUY2")]);
        let devices = connected(vec![ntsc()]);
        let settings = Settings { width: 1920, height: 1080, fps: 59.945, ..Default::default() };
        let choice = live(&settings, &devices);
        assert_eq!(choice.picture.unwrap().fps, 59.945);
        assert_eq!(choice.main.unwrap().fps, 59.94);
        // Further off than a hundredth is another rate.
        assert_eq!(asked(ntsc(), 1920, 1080, 60.0), (1920, 1080, 59.94));
    }

    #[test]
    fn the_chosen_signal_is_used_where_the_mode_has_it() {
        let devices = connected(vec![card()]);
        let format = |format: Option<&str>, width, height| {
            let settings = Settings { format: format.map(String::from), width, height, ..Default::default() };
            live(&settings, &devices).main.unwrap().mode.fourcc.as_string()
        };
        assert_eq!(format(None, 1920, 1080), "YUY2");
        assert_eq!(format(Some("NV12"), 1920, 1080), "NV12");
        assert_eq!(format(Some("YUY2"), 3840, 2160), "NV12");
    }

    #[test]
    fn a_device_that_lists_no_modes_is_shown_but_not_started() {
        let devices = connected(vec![video(CARD, &[])]);
        let choice = live(&Settings::default(), &devices);
        assert_eq!(choice.main, None);
        let picture = choice.picture.unwrap();
        assert_eq!((picture.width, picture.height, picture.fps, picture.mode), (1920, 1080, 60.0, None));
    }

    #[test]
    fn a_webcams_microphone_is_never_followed() {
        let devices = connected(vec![webcam(WEBCAM), card()]);
        let mut settings = Settings::default();
        let sound = |settings: &Settings, devices: &Devices| {
            let choice = live(settings, devices);
            let id = choice.sound.map(|d| d.id.clone());
            // A recording carries the sound that is heard.
            assert_eq!(choice.main.unwrap().audio_device_id, id);
            id
        };
        assert_eq!(sound(&settings, &devices).as_deref(), Some("sound of Cam Link 4K"));

        settings.video_device = id_of(WEBCAM);
        assert_eq!(sound(&settings, &devices), None);
        // Unless the user asks for it.
        settings.audio_input = Some("sound of Logitech BRIO".into());
        assert_eq!(sound(&settings, &devices).as_deref(), Some("sound of Logitech BRIO"));

        // A card with no sound of its own is silent.
        let mut devices = connected(vec![webcam(WEBCAM), card()]);
        devices.audio.inputs.retain(|d| d.id != "sound of Cam Link 4K");
        assert_eq!(sound(&Settings::default(), &devices), None);
    }

    #[test]
    fn a_chosen_sound_input_is_waited_for() {
        let mut devices = connected(vec![webcam(WEBCAM), card()]);
        let settings = Settings { audio_input: Some("sound of a mixing desk".into()), ..Default::default() };
        let choice = live(&settings, &devices);
        assert_eq!(choice.sound, None);
        assert_eq!(choice.main.unwrap().audio_device_id, None);

        devices.audio.inputs.push(input("a mixing desk"));
        let choice = live(&settings, &devices);
        assert_eq!(choice.sound.unwrap().id, "sound of a mixing desk");
        assert_eq!(choice.main.unwrap().audio_device_id.as_deref(), Some("sound of a mixing desk"));
    }

    #[test]
    fn the_inset_camera_is_never_the_main_device() {
        let mut settings = Settings { pip_on: true, ..Default::default() };
        // Left to the app, a real webcam goes before a virtual one or a card.
        let all = connected(vec![webcam(VIRTUAL), card(), webcam("HDMI Capture"), webcam(WEBCAM)]);
        assert_eq!(opened(&live(&settings, &all)), (id_of(CARD), id_of(WEBCAM)));

        // The same device chosen for both.
        settings.video_device = id_of(WEBCAM);
        settings.pip_device = id_of(WEBCAM);
        assert_eq!(opened(&live(&settings, &all)), (id_of(WEBCAM), id_of(VIRTUAL)));
        let alone = connected(vec![webcam(WEBCAM)]);
        assert_eq!(opened(&live(&settings, &alone)), (id_of(WEBCAM), None));

        // With nothing better, another card will do.
        let two = connected(vec![webcam(WEBCAM), card()]);
        assert_eq!(opened(&live(&settings, &two)), (id_of(WEBCAM), id_of(CARD)));
    }

    #[test]
    fn the_inset_runs_silent_at_720p30_and_only_beside_a_picture() {
        let mut settings = Settings { pip_on: true, ..Default::default() };
        let devices = connected(vec![card(), webcam(WEBCAM)]);
        let pip = live(&settings, &devices).pip.unwrap();
        assert_eq!((pip.mode.width, pip.mode.height, pip.mode.max_fps, pip.fps), (1280, 720, 30.0, 30.0));
        assert_eq!(pip.audio_device_id, None);

        // A camera with only a faster mode is still asked for 30.
        let fast = connected(vec![card(), video(WEBCAM, &[(1280, 720, 60.0, b"NV12")])]);
        let pip = live(&settings, &fast).pip.unwrap();
        assert_eq!((pip.mode.max_fps, pip.fps), (60.0, 30.0));

        assert_eq!(opened(&live(&settings, &connected(vec![webcam(WEBCAM)]))), (None, None));
        settings.pip_on = false;
        assert_eq!(opened(&live(&settings, &devices)), (id_of(CARD), None));
    }

    #[test]
    fn a_chosen_device_is_waited_for_and_taken_up_again() {
        let settings = Settings { video_device: id_of(CARD), pip_on: true, ..Default::default() };
        let plugged = connected(vec![webcam(WEBCAM), webcam("ShadowCast 3"), card()]);
        let before = live(&settings, &plugged);
        assert_eq!(opened(&before), (id_of(CARD), id_of(WEBCAM)));

        // Neither the webcam nor the other card takes its place.
        let unplugged = connected(vec![webcam(WEBCAM), webcam("ShadowCast 3")]);
        let without = live(&settings, &unplugged);
        assert_eq!((without.picture, without.sound), (None, None));
        assert_eq!(opened(&without), (None, None));

        let again = connected(vec![card(), webcam(WEBCAM), webcam("ShadowCast 3")]);
        assert_eq!(live(&settings, &again).main, before.main);
    }

    #[test]
    fn another_camera_stands_in_for_an_unplugged_inset() {
        let settings = Settings { pip_on: true, pip_device: id_of(VIRTUAL), ..Default::default() };
        let plugged = connected(vec![card(), webcam(WEBCAM), webcam(VIRTUAL)]);
        assert_eq!(opened(&live(&settings, &plugged)), (id_of(CARD), id_of(VIRTUAL)));
        let unplugged = connected(vec![card(), webcam(WEBCAM)]);
        assert_eq!(opened(&live(&settings, &unplugged)), (id_of(CARD), id_of(WEBCAM)));
        assert_eq!(opened(&live(&settings, &plugged)), (id_of(CARD), id_of(VIRTUAL)));
    }

    #[test]
    fn nothing_runs_without_permission_or_a_session() {
        let settings = Settings { pip_on: true, ..Default::default() };
        let devices = connected(vec![card(), webcam(WEBCAM)]);
        for (camera, run) in [
            (Permission::Denied, true),
            (Permission::NotDetermined, true),
            (Permission::Granted, false),
            (Permission::Denied, false),
        ] {
            let choice = Choice::new(&settings, &devices, camera, run);
            assert_eq!(opened(&choice), (None, None), "{camera:?}, {run}");
            // The device is still named, with what it would run at.
            let picture = choice.picture.unwrap();
            assert_eq!(picture.device.name, "Cam Link 4K");
            assert_eq!((picture.width, picture.height, picture.fps), (1920, 1080, 60.0));
            assert_eq!(choice.sound.unwrap().id, "sound of Cam Link 4K");
        }
        assert_eq!(opened(&live(&settings, &devices)), (id_of(CARD), id_of(WEBCAM)));
    }

    #[test]
    fn the_webcams_microphone_follows_the_insets_camera() {
        // Whether the inset is on or not.
        let mut settings = Settings { mic_device: Some(WEBCAM_MIC.into()), ..Default::default() };
        let mic = |settings: &Settings, devices: &Devices| live(settings, devices).mic;
        let devices = connected(vec![card(), webcam(WEBCAM), webcam(VIRTUAL)]);
        assert_eq!(mic(&settings, &devices).as_deref(), Some("sound of Logitech BRIO"));
        settings.pip_device = id_of(VIRTUAL);
        assert_eq!(mic(&settings, &devices).as_deref(), Some("sound of OBS Virtual Camera"));
        assert_eq!(mic(&settings, &connected(vec![card()])), None);

        // Any other is opened by its id, connected or not.
        settings.mic_device = Some("a headset".into());
        let choice = live(&settings, &devices);
        assert_eq!(choice.mic.as_deref(), Some("a headset"));
        assert_eq!(choice.webcam_mic.unwrap().id, "sound of OBS Virtual Camera");
        settings.mic_device = None;
        assert_eq!(mic(&settings, &devices), None);
    }
}
