//! The menu. Items send a `Command` back to the app, which runs the same
//! entry point the shortcuts call, so the two cannot drift. The app hands the
//! menu its state once a frame and the items follow it: titles, checks, and
//! whether they can be chosen.

use crate::shortcuts::{Action, AppState, Available, Shortcuts};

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
    /// What the titles, checks and greyed items come from.
    pub app: AppState,
    /// The display chosen for fullscreen, by its id.
    pub fullscreen_display: Option<String>,
    /// For the keys beside the items.
    pub shortcuts: Shortcuts,
    /// The shortcuts panel is waiting for keys, so the menu must not take them.
    #[cfg_attr(windows, allow(dead_code))]
    pub listening: bool,
    /// This copy of the app can look for updates.
    #[cfg(target_os = "macos")]
    pub can_update: bool,
}

/// How an action's item looks, on both systems.
#[derive(Debug, PartialEq)]
struct Look {
    title: String,
    enabled: bool,
    checked: bool,
}

fn look(action: Action, app: &AppState) -> Look {
    let now = action.now(app);
    let mut title = title_case(now.name);
    match action {
        // It opens a panel with more to choose.
        Action::Settings => title += "…",
        Action::ShowRecordings if cfg!(windows) => title += " in File Explorer",
        Action::ShowRecordings => title += " in Finder",
        _ => {}
    }
    Look {
        title,
        enabled: now.available == Available::Yes,
        // Only choices that stay: see `Action::now`.
        checked: now.on && matches!(action, Action::Stats | Action::AlwaysOnTop),
    }
}

/// A name as menus write it: "Take a Screenshot".
fn title_case(name: &str) -> String {
    let word = |(i, word): (usize, &str)| {
        let mut chars = word.chars();
        match chars.next() {
            Some(first) if i == 0 || !matches!(word, "a" | "the" | "on" | "or") => {
                first.to_uppercase().chain(chars).collect()
            }
            _ => word.to_string(),
        }
    };
    name.split(' ').enumerate().map(word).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shortcuts::Panel;

    #[test]
    fn items_are_titled_checked_and_greyed_by_the_state() {
        let folder = if cfg!(windows) { "Show Recordings in File Explorer" } else { "Show Recordings in Finder" };
        let idle = AppState::default();
        let busy = AppState {
            session: true,
            picture: true,
            recording: true,
            paused: true,
            replay_on: true,
            replay_running: true,
            replay_saving: true,
            panel: Some(Panel::Settings),
            fullscreen: true,
            stats: true,
            always_on_top: true,
            ..idle
        };
        // Title, whether it can be chosen, and whether it is checked: idle, then busy.
        for (action, when_idle, when_busy) in [
            (Action::Settings, ("Settings…", true, false), ("Settings…", true, false)),
            (Action::Shortcuts, ("Keyboard Shortcuts", true, false), ("Keyboard Shortcuts", true, false)),
            (Action::Screenshot, ("Take a Screenshot", false, false), ("Take a Screenshot", true, false)),
            (Action::Record, ("Start Recording", false, false), ("Stop Recording", true, false)),
            (Action::Pause, ("Pause Recording", false, false), ("Resume Recording", true, false)),
            (Action::Rewind, ("Live Rewind", false, false), ("Live Rewind", true, false)),
            (Action::SaveReplay(None), ("Save the Whole Replay", false, false), ("Save the Whole Replay", true, false)),
            (Action::ShowRecordings, (folder, true, false), (folder, true, false)),
            (Action::Fullscreen, ("Enter Full Screen", true, false), ("Exit Full Screen", true, false)),
            (Action::Stats, ("Stats", true, false), ("Stats", true, true)),
            (Action::AlwaysOnTop, ("Always on Top", true, false), ("Always on Top", true, true)),
        ] {
            for (app, (title, enabled, checked)) in [(&idle, when_idle), (&busy, when_busy)] {
                assert_eq!(look(action, app), Look { title: title.into(), enabled, checked });
            }
        }
        // A panel that is open can be seen, so its item is not checked.
        let shortcuts = AppState { panel: Some(Panel::Shortcuts), ..idle };
        assert!(!look(Action::Shortcuts, &shortcuts).checked);
        // What only a notice would answer is greyed.
        let saving = AppState { session: true, picture: true, finishing: true, ..idle };
        assert!(!look(Action::Record, &saving).enabled);
        assert!(!look(Action::SaveReplay(None), &saving).enabled);
    }
}
