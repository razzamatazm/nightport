//! For builds that something else keeps up to date.

use super::Status;
use crate::settings::Settings;

/// Never made.
pub enum Updater {}

impl Updater {
    pub fn start(_settings: &Settings, _wake: impl Fn() + Send + Sync + 'static) -> Option<Self> {
        None
    }

    pub fn sync(&mut self, _settings: &mut Settings, _busy: bool) {
        match *self {}
    }

    #[cfg(target_os = "macos")]
    pub fn take_held(&self) -> bool {
        match *self {}
    }

    pub fn check(&self) {
        match *self {}
    }

    pub fn status(&self) -> Status {
        match *self {}
    }

    pub fn get(&self) {
        match *self {}
    }
}
