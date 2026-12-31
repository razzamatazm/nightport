//! Playback follows the chosen route, even after a failed reopen.

use std::time::Instant;

use crate::audio::{AudioDevices, REOPEN_INTERVAL};

#[derive(PartialEq)]
pub(super) struct Route {
    pub input: String,
    pub chosen_output: Option<String>,
    default_output: Option<String>,
}

impl Route {
    pub fn new(input: String, chosen: Option<&str>, audio: &AudioDevices) -> Self {
        let chosen_output = chosen.filter(|id| audio.outputs.iter().any(|d| d.id == *id)).map(str::to_owned);
        // Open the default as such so the OS follows changes. Track its id
        // only when using it, to refresh the rate and buffers on a change.
        let default_output = if chosen_output.is_none() { audio.default_output.clone() } else { None };
        Self { input, chosen_output, default_output }
    }
}

pub(super) enum Monitoring<T> {
    Off,
    Playing(Route, T),
    Retry { route: Route, at: Instant, error: String },
}

impl<T> Monitoring<T> {
    pub fn follow(
        &mut self,
        wanted: Option<Route>,
        now: Instant,
        lost: impl FnOnce(&T) -> bool,
        open: impl FnOnce(&Route) -> Result<T, String>,
    ) {
        let Some(route) = wanted else {
            *self = Self::Off;
            return;
        };
        match self {
            Self::Playing(current, stream) if *current == route && !lost(stream) => return,
            Self::Retry { route: failed, at, .. } if *failed == route && now < *at => return,
            _ => {}
        }
        // Release both endpoints before trying to open either again.
        *self = Self::Off;
        *self = match open(&route) {
            Ok(stream) => Self::Playing(route, stream),
            Err(error) => Self::Retry { route, at: now + REOPEN_INTERVAL, error },
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::AudioDevice;

    #[test]
    fn a_failed_reopen_retries_the_same_route_until_playing_or_stopped() {
        let now = Instant::now();
        let route = || Some(Route::new("card".into(), None, &AudioDevices::default()));
        let mut monitor = Monitoring::Off;
        monitor.follow(route(), now, |_| false, |_| Ok(()));
        monitor.follow(route(), now, |_| true, |_| Err("gone".into()));
        for _ in 0..3 {
            monitor.follow(route(), now + REOPEN_INTERVAL / 2, |_| false, |_| panic!("early retry"));
        }
        assert!(matches!(&monitor, Monitoring::Retry { error, .. } if error == "gone"));
        let later = now + REOPEN_INTERVAL;
        monitor.follow(route(), later, |_| false, |_| Ok(()));
        assert!(matches!(monitor, Monitoring::Playing(..)));
        monitor.follow(route(), later, |_| true, |_| Err("gone".into()));
        monitor.follow(None, later, |_| false, |_| unreachable!());
        assert!(matches!(monitor, Monitoring::Off));
        monitor.follow(route(), later, |_| false, |_| Ok(()));
        assert!(matches!(monitor, Monitoring::Playing(..)));
    }

    #[test]
    fn a_route_change_bypasses_the_wait_and_only_the_default_follows_default_changes() {
        let now = Instant::now();
        let mut audio = AudioDevices::default();
        let route = |devices: &AudioDevices| Some(Route::new("card".into(), Some("phones"), devices));
        let mut monitor = Monitoring::Off;
        monitor.follow(route(&audio), now, |_| false, |_| Err("missing".into()));
        audio.default_output = Some("speakers".into());
        monitor.follow(
            route(&audio),
            now,
            |_| false,
            |r| {
                assert_eq!(r.chosen_output, None);
                Ok(())
            },
        );
        assert!(matches!(monitor, Monitoring::Playing(..)));
        audio.outputs.push(AudioDevice { id: "phones".into(), name: "Phones".into(), unit: None });
        monitor.follow(
            route(&audio),
            now,
            |_| false,
            |r| {
                assert_eq!(r.chosen_output.as_deref(), Some("phones"));
                Ok(())
            },
        );
        audio.default_output = None;
        monitor.follow(route(&audio), now, |_| false, |_| panic!("unrelated default change"));
        audio.outputs.clear();
        monitor.follow(route(&audio), now, |_| false, |_| Err("no default".into()));
        assert!(matches!(monitor, Monitoring::Retry { .. }));
    }
}
