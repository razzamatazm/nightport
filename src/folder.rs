//! The system's folder chooser.

use std::path::{Path, PathBuf};

use block2::RcBlock;
use objc2::MainThreadMarker;
use objc2_app_kit::{NSModalResponse, NSModalResponseOK, NSOpenPanel};
use objc2_foundation::{NSString, NSURL};

/// Open the chooser at `start` and return at once. `done` runs on the main
/// thread with the folder, if one is picked. The panel is a window of its
/// own, so the picture keeps running behind it.
pub fn choose(message: &str, start: &Path, done: impl Fn(PathBuf) + 'static) {
    // The UI calls this from the main thread; anywhere else there is no panel to show.
    let Some(mtm) = MainThreadMarker::new() else {
        return;
    };
    let panel = NSOpenPanel::openPanel(mtm);
    panel.setCanChooseDirectories(true);
    panel.setCanChooseFiles(false);
    panel.setAllowsMultipleSelection(false);
    panel.setCanCreateDirectories(true);
    panel.setMessage(Some(&NSString::from_str(message)));
    panel.setPrompt(Some(&NSString::from_str("Choose")));
    panel.setDirectoryURL(Some(&NSURL::fileURLWithPath(&NSString::from_str(&start.to_string_lossy()))));
    let shown = panel.clone();
    let handler = RcBlock::new(move |response: NSModalResponse| {
        if response != NSModalResponseOK {
            return;
        }
        if let Some(path) = shown.URL().and_then(|url| url.path()) {
            done(PathBuf::from(path.to_string()));
        }
    });
    panel.beginWithCompletionHandler(&handler);
}
