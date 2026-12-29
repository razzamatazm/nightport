//! Keeping the Mac awake while a game is on screen.
//!
//! A controller gives the Mac no keyboard or mouse input, so without this
//! the display dims and the screen saver starts in the middle of a game.

use objc2::rc::Retained;
use objc2::runtime::{NSObjectProtocol, ProtocolObject};
use objc2_foundation::{NSActivityOptions, NSProcessInfo, NSString};

/// Holds the display and the system awake until dropped.
pub struct Awake(Retained<ProtocolObject<dyn NSObjectProtocol>>);

impl Awake {
    pub fn hold() -> Self {
        let options = NSActivityOptions::IdleDisplaySleepDisabled | NSActivityOptions::IdleSystemSleepDisabled;
        Self(
            NSProcessInfo::processInfo()
                .beginActivityWithOptions_reason(options, &NSString::from_str("Showing live video")),
        )
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        // SAFETY: the token came from `beginActivityWithOptions:reason:` and is ended exactly once.
        unsafe { NSProcessInfo::processInfo().endActivity(&self.0) }
    }
}
