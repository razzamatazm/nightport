//! The menu. Items send a `Command` back to the app, which runs the same
//! entry point the shortcuts call, so the two cannot drift. The app hands the menu its state once a frame and the items follow
//! it: titles, checks, and whether they can be chosen.

use crate::shortcuts::{Action, Shortcuts};

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::*;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

/// What a menu item asks the app to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    /// Something a shortcut can do too.
    Do(Action),
    #[cfg(target_os = "macos")]
    CheckForUpdates,
    Quit,
    /// Use this display for fullscreen. `None` is the one the window is on.
    FullscreenOn(Option<String>),
}

/// What the items show. Compared each frame; the menu is touched only when
/// something changed.
#[derive(Clone, PartialEq, Default)]
pub struct State {
    /// A capture session is running, so there is a picture to save.
    pub session: bool,
    pub recording: bool,
    /// A recording can start or stop now.
    pub can_record: bool,
    /// The recording is paused.
    pub paused: bool,
    /// The replay buffer is on and a session is live, so there is a replay to save.
    pub can_replay: bool,
    pub fullscreen: bool,
    /// The display chosen for fullscreen, by its id.
    pub fullscreen_display: Option<String>,
    pub stats: bool,
    pub always_on_top: bool,
    /// For the keys beside the items.
    pub shortcuts: Shortcuts,
    /// The shortcuts panel is waiting for keys, so the menu must not take them.
    #[cfg_attr(windows, allow(dead_code))]
    pub listening: bool,
    /// This copy of the app can look for updates.
    #[cfg(target_os = "macos")]
    pub can_update: bool,
}
