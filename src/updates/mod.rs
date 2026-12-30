//! Telling the user about a newer version. Nothing here runs until they ask
//! for a check or turn the daily one on in Settings.
//!
//! On Windows the app asks GitHub for the latest release and links to the
//! download. On the Mac the Sparkle framework in the app bundle does the
//! asking and can install what it finds. A build without the `updates`
//! feature, as the Microsoft Store gets, has neither: the Store updates it.

#[cfg(all(feature = "updates", target_os = "macos"))]
mod macos;
#[cfg(all(feature = "updates", target_os = "macos"))]
pub use macos::Updater;
#[cfg(all(feature = "updates", windows))]
mod windows;
#[cfg(all(feature = "updates", windows))]
pub use windows::Updater;
#[cfg(not(feature = "updates"))]
mod off;
#[cfg(not(feature = "updates"))]
pub use off::Updater;

/// What is known about newer versions.
#[derive(Clone, Debug, PartialEq, Default)]
#[cfg_attr(any(not(feature = "updates"), target_os = "macos"), allow(dead_code))]
pub enum Status {
    /// Nothing has been asked, or a daily check failed, which is kept quiet.
    #[default]
    Unknown,
    Checking,
    Current,
    /// This version can be had.
    Available(String),
    /// A check the user asked for did not get an answer.
    Failed,
}

/// What the button beside the notice says.
#[cfg(target_os = "macos")]
pub const GET: &str = "Update…";
#[cfg(windows)]
pub const GET: &str = "Download";
