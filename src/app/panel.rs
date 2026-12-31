//! Which panel is open. Settings, the mixer and the keyboard shortcuts take
//! the same place, so there is one at most.

use super::shortcuts_panel::Changing;
use crate::shortcuts::Panel;

#[derive(Default)]
pub(super) struct OpenPanel(Option<Open>);

/// The open panel, with what it holds only while it is open.
enum Open {
    Settings,
    Mixer,
    Shortcuts(Changing),
}

impl OpenPanel {
    pub fn which(&self) -> Option<Panel> {
        self.0.as_ref().map(|open| match open {
            Open::Settings => Panel::Settings,
            Open::Mixer => Panel::Mixer,
            Open::Shortcuts(_) => Panel::Shortcuts,
        })
    }

    pub fn is(&self, panel: Panel) -> bool {
        self.which() == Some(panel)
    }

    /// Open `panel` in place of any other. One that is open already stays as
    /// it is.
    pub fn open(&mut self, panel: Panel) {
        if self.is(panel) {
            return;
        }
        self.0 = Some(match panel {
            Panel::Settings => Open::Settings,
            Panel::Mixer => Open::Mixer,
            Panel::Shortcuts => Open::Shortcuts(Changing::default()),
        });
    }

    pub fn toggle(&mut self, panel: Panel) {
        if self.is(panel) {
            self.close();
        } else {
            self.open(panel);
        }
    }

    pub fn close(&mut self) {
        self.0 = None;
    }

    /// The shortcuts panel's state, while that is the one open.
    pub fn changing(&mut self) -> Option<&mut Changing> {
        match &mut self.0 {
            Some(Open::Shortcuts(changing)) => Some(changing),
            _ => None,
        }
    }

    /// The shortcuts panel waits for keys, which do nothing else meanwhile.
    pub fn listening(&self) -> bool {
        matches!(&self.0, Some(Open::Shortcuts(changing)) if changing.listening())
    }

    /// The open panel has a meter for the microphone.
    pub fn meters_mic(&self) -> bool {
        matches!(self.0, Some(Open::Settings | Open::Mixer))
    }
}

#[cfg(test)]
mod tests {
    use super::super::shortcuts_panel::Listening;
    use super::*;
    use crate::shortcuts::Action;

    #[test]
    fn opening_a_panel_puts_away_the_one_before() {
        let mut panel = OpenPanel::default();
        assert_eq!(panel.which(), None);
        panel.toggle(Panel::Settings);
        assert_eq!(panel.which(), Some(Panel::Settings));
        panel.toggle(Panel::Mixer);
        assert_eq!(panel.which(), Some(Panel::Mixer));
        panel.toggle(Panel::Shortcuts);
        assert_eq!(panel.which(), Some(Panel::Shortcuts));
        panel.open(Panel::Settings);
        assert_eq!(panel.which(), Some(Panel::Settings));
        panel.toggle(Panel::Settings);
        assert_eq!(panel.which(), None);
        panel.open(Panel::Mixer);
        panel.close();
        assert_eq!(panel.which(), None);
    }

    #[test]
    fn a_shortcut_waits_for_keys_only_while_its_panel_is_open() {
        let waiting = || {
            let mut panel = OpenPanel::default();
            panel.open(Panel::Shortcuts);
            assert!(!panel.listening());
            panel.changing().unwrap().listen(Listening { action: Action::Mute, old: None, lost: None });
            assert!(panel.listening());
            panel
        };
        let mut panel = waiting();
        panel.open(Panel::Shortcuts);
        assert!(panel.listening());
        let ways: [fn(&mut OpenPanel); 3] =
            [|p| p.toggle(Panel::Mixer), |p| p.toggle(Panel::Shortcuts), OpenPanel::close];
        for leave in ways {
            let mut panel = waiting();
            leave(&mut panel);
            assert!(!panel.listening());
            assert!(panel.changing().is_none());
            panel.open(Panel::Shortcuts);
            assert!(!panel.listening());
        }
    }

    #[test]
    fn the_microphone_is_metered_in_settings_and_the_mixer() {
        let mut panel = OpenPanel::default();
        assert!(!panel.meters_mic());
        for (which, meters) in [(Panel::Settings, true), (Panel::Mixer, true), (Panel::Shortcuts, false)] {
            panel.open(which);
            assert_eq!(panel.meters_mic(), meters, "{which:?}");
        }
    }
}
