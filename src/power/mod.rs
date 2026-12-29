//! Keeping the computer awake while a game is on screen.
//!
//! A controller gives it no keyboard or mouse input, so without this the
//! display dims and the screen saver starts in the middle of a game.

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub use macos::*;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;
