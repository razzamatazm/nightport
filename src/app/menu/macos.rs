//! The macOS menu bar.

use std::cell::RefCell;
use std::sync::mpsc::{channel, Receiver, Sender};

use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSApplication, NSEventModifierFlags, NSMenu, NSMenuDelegate, NSMenuItem};

use egui::Key;

use super::{Command, State};
use crate::app::displays;
use crate::shortcuts::{Action, Chord, Shortcuts};
use objc2_foundation::{ns_string, NSDictionary, NSNumber, NSString, NSUserDefaults};

const APP_NAME: &str = "Nightport";

/// Commands that need nothing but their name. An item carries its place in
/// this list, plus one, as its tag.
const SIMPLE: [Command; 12] = [
    Command::Quit,
    Command::CheckForUpdates,
    Command::Do(Action::Settings),
    Command::Do(Action::Shortcuts),
    Command::Do(Action::Screenshot),
    Command::Do(Action::Record),
    Command::Do(Action::Pause),
    Command::Do(Action::SaveReplay(None)),
    Command::Do(Action::ShowRecordings),
    Command::Do(Action::Fullscreen),
    Command::Do(Action::Stats),
    Command::Do(Action::AlwaysOnTop),
];

/// The key of a menu shortcut as AppKit writes it, for keys it can show.
fn key_equivalent(key: Key) -> Option<char> {
    Some(match key {
        Key::Enter => '\r',
        Key::Space => ' ',
        Key::Backspace => '\u{8}',
        // The function key characters of NSEvent.h.
        Key::ArrowUp => '\u{f700}',
        Key::ArrowDown => '\u{f701}',
        Key::ArrowLeft => '\u{f702}',
        Key::ArrowRight => '\u{f703}',
        Key::Delete => '\u{f728}',
        Key::Home => '\u{f729}',
        Key::End => '\u{f72b}',
        Key::PageUp => '\u{f72c}',
        Key::PageDown => '\u{f72d}',
        Key::Minus => '-',
        key => {
            let mut chars = key.symbol_or_name().chars();
            match (chars.next(), chars.next()) {
                (Some(c), None) if c.is_ascii() => c.to_ascii_lowercase(),
                _ => return None,
            }
        }
    })
}

/// The shortcut a menu item carries: the action's first with Cmd. The menu
/// would take a bare key from every control that is being typed in, so those
/// are left to the app.
fn menu_chord(shortcuts: &Shortcuts, action: Action) -> Option<Chord> {
    shortcuts.chords(action).into_iter().find(|c| c.cmd && key_equivalent(c.key).is_some())
}

/// Whether the menu runs `action` when `chord` is pressed, so that the app
/// must not run it as well.
pub fn handles(shortcuts: &Shortcuts, action: Action, chord: Chord) -> bool {
    SIMPLE.contains(&Command::Do(action)) && menu_chord(shortcuts, action) == Some(chord)
}

/// Give an item its shortcut, or take it away.
fn set_shortcut(item: &NSMenuItem, chord: Option<Chord>) {
    let key = chord.and_then(|c| key_equivalent(c.key));
    item.setKeyEquivalent(&NSString::from_str(&key.map(String::from).unwrap_or_default()));
    let mut mods = NSEventModifierFlags::empty();
    if let Some(chord) = chord {
        for (held, flag) in [
            (chord.ctrl, NSEventModifierFlags::Control),
            (chord.alt, NSEventModifierFlags::Option),
            (chord.shift, NSEventModifierFlags::Shift),
            (chord.cmd, NSEventModifierFlags::Command),
        ] {
            if held {
                mods |= flag;
            }
        }
    }
    item.setKeyEquivalentModifierMask(mods);
}

struct TargetIvars {
    tx: Sender<Command>,
    /// Asks the app for a frame, so a command runs without waiting for input.
    wake: Box<dyn Fn()>,
    /// The display chosen for fullscreen, for the check mark in the submenu.
    chosen_display: RefCell<Option<String>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop impl.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = TargetIvars]
    struct Target;

    impl Target {
        #[unsafe(method(menuCommand:))]
        fn menu_command(&self, sender: &NSMenuItem) {
            let Some(command) = usize::try_from(sender.tag() - 1).ok().and_then(|i| SIMPLE.get(i)) else {
                return;
            };
            self.send(command.clone());
        }

        #[unsafe(method(chooseDisplay:))]
        fn choose_display(&self, sender: &NSMenuItem) {
            let id = sender.representedObject().and_then(|o| o.downcast::<NSString>().ok()).map(|s| s.to_string());
            self.send(Command::FullscreenOn(id));
        }
    }

    unsafe impl NSObjectProtocol for Target {}

    unsafe impl NSMenuDelegate for Target {
        // Sent before the "Full Screen On" submenu opens. The list is built
        // here so it is never stale after a display comes or goes.
        #[unsafe(method(menuNeedsUpdate:))]
        fn menu_needs_update(&self, menu: &NSMenu) {
            self.list_displays(menu);
        }
    }
);

impl Target {
    fn new(mtm: MainThreadMarker, tx: Sender<Command>, wake: Box<dyn Fn()>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(TargetIvars { tx, wake, chosen_display: RefCell::new(None) });
        // SAFETY: `this` was just allocated with its ivars set, and NSObject's init has no other
        // preconditions.
        unsafe { msg_send![super(this), init] }
    }

    fn send(&self, command: Command) {
        let _ = self.ivars().tx.send(command);
        (self.ivars().wake)();
    }

    /// Fill the "Full Screen On" submenu: the window's own display, then
    /// each connected display, with a check on the chosen one.
    fn list_displays(&self, menu: &NSMenu) {
        let mtm = self.mtm();
        let chosen = self.ivars().chosen_display.borrow().clone();
        let add = |title: &str, id: Option<&str>, on: bool| {
            let item = item(mtm, title, Some(sel!(chooseDisplay:)), "", CMD);
            if let Some(id) = id {
                // SAFETY: a string is a valid represented object, and the item retains it.
                unsafe { item.setRepresentedObject(Some(&NSString::from_str(id))) };
            }
            // SAFETY: the target implements `chooseDisplay:` and outlives the menu it fills.
            unsafe { item.setTarget(Some(self)) };
            check(&item, on);
            menu.addItem(&item);
            item
        };
        menu.removeAllItems();
        add("Display with the Window", None, chosen.is_none());
        separator(mtm, menu);
        let displays = displays::list(mtm);
        for display in &displays {
            add(&display.name, Some(&display.id), chosen.as_deref() == Some(&display.id));
        }
        // The choice is kept while its display is away. Show that it is.
        if let Some(id) = chosen.filter(|id| !displays.iter().any(|d| d.id == *id)) {
            add("Chosen Display (Not Connected)", Some(&id), true).setEnabled(false);
        }
    }
}

pub struct MenuBar {
    /// Menu items hold their target weakly, so it is kept here.
    target: Retained<Target>,
    rx: Receiver<Command>,
    updates: Retained<NSMenuItem>,
    screenshot: Retained<NSMenuItem>,
    record: Retained<NSMenuItem>,
    pause: Retained<NSMenuItem>,
    replay: Retained<NSMenuItem>,
    fullscreen: Retained<NSMenuItem>,
    displays: Retained<NSMenu>,
    stats: Retained<NSMenuItem>,
    on_top: Retained<NSMenuItem>,
    /// Every item that can have a shortcut.
    keyed: Vec<(Action, Retained<NSMenuItem>)>,
    shown: Option<State>,
}

const CMD: NSEventModifierFlags = NSEventModifierFlags::Command;

fn item(
    mtm: MainThreadMarker,
    title: &str,
    action: Option<Sel>,
    key: &str,
    mods: NSEventModifierFlags,
) -> Retained<NSMenuItem> {
    // SAFETY: the action is either nil or a selector taking the sender, which is what a menu
    // item sends.
    let item = unsafe {
        NSMenuItem::initWithTitle_action_keyEquivalent(
            NSMenuItem::alloc(mtm),
            &NSString::from_str(title),
            action,
            &NSString::from_str(key),
        )
    };
    if !key.is_empty() {
        item.setKeyEquivalentModifierMask(mods);
    }
    item
}

/// Add a menu to the bar and return it.
fn menu(mtm: MainThreadMarker, bar: &NSMenu, title: &str) -> Retained<NSMenu> {
    let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(title));
    let holder = NSMenuItem::new(mtm);
    holder.setSubmenu(Some(&menu));
    bar.addItem(&holder);
    menu
}

fn separator(mtm: MainThreadMarker, menu: &NSMenu) {
    menu.addItem(&NSMenuItem::separatorItem(mtm));
}

fn check(item: &NSMenuItem, on: bool) {
    item.setState(isize::from(on));
}

impl MenuBar {
    /// Build the menu bar and make it the application's. `wake` is called
    /// when an item is chosen.
    pub fn install(wake: impl Fn() + 'static) -> Self {
        let mtm = MainThreadMarker::new().expect("the menu bar is built on the main thread");
        let (tx, rx) = channel();
        let target = Target::new(mtm, tx, Box::new(wake));

        // An item of the app's own: sends its command to `target`.
        let own = |menu: &NSMenu, command: Command, title: &str, key: &str| {
            let item = item(mtm, title, Some(sel!(menuCommand:)), key, CMD);
            let tag = SIMPLE.iter().position(|c| *c == command).expect("a simple command") + 1;
            item.setTag(tag as isize);
            // SAFETY: the target implements `menuCommand:` and outlives the item: both live in
            // the `MenuBar`.
            unsafe { item.setTarget(Some(&target)) };
            menu.addItem(&item);
            item
        };
        // One that can have a shortcut, which `sync` gives it.
        let mut keyed = Vec::new();
        let mut doing = |menu: &NSMenu, action: Action, title: &str| {
            let item = own(menu, Command::Do(action), title, "");
            keyed.push((action, item.clone()));
            item
        };
        // A standard item: sent up the responder chain to the window or the application.
        let standard = |menu: &NSMenu, title: &str, action: Sel, key: &str, mods: NSEventModifierFlags| {
            menu.addItem(&item(mtm, title, Some(action), key, mods));
        };

        let bar = NSMenu::new(mtm);

        // The first menu is the application menu. The system titles it.
        let app_menu = menu(mtm, &bar, "");
        standard(&app_menu, &format!("About {APP_NAME}"), sel!(orderFrontStandardAboutPanel:), "", CMD);
        let updates = own(&app_menu, Command::CheckForUpdates, "Check for Updates…", "");
        separator(mtm, &app_menu);
        doing(&app_menu, Action::Settings, "Settings…");
        separator(mtm, &app_menu);
        standard(&app_menu, &format!("Hide {APP_NAME}"), sel!(hide:), "h", CMD);
        standard(&app_menu, "Hide Others", sel!(hideOtherApplications:), "h", CMD | NSEventModifierFlags::Option);
        standard(&app_menu, "Show All", sel!(unhideAllApplications:), "", CMD);
        separator(mtm, &app_menu);
        // Quit closes the window rather than terminating, so a recording in
        // progress is finished the same way on both routes.
        own(&app_menu, Command::Quit, &format!("Quit {APP_NAME}"), "q");

        let file = menu(mtm, &bar, "File");
        file.setAutoenablesItems(false);
        let screenshot = doing(&file, Action::Screenshot, "Take Screenshot");
        let record = doing(&file, Action::Record, "Start Recording");
        let pause = doing(&file, Action::Pause, "Pause Recording");
        let replay = doing(&file, Action::SaveReplay(None), "Save Replay");
        doing(&file, Action::ShowRecordings, "Show Recordings in Finder");
        separator(mtm, &file);
        standard(&file, "Close Window", sel!(performClose:), "w", CMD);

        let view = menu(mtm, &bar, "View");
        view.setAutoenablesItems(false);
        let fullscreen = doing(&view, Action::Fullscreen, "Enter Full Screen");
        let displays = NSMenu::initWithTitle(NSMenu::alloc(mtm), ns_string!("Full Screen On"));
        displays.setAutoenablesItems(false);
        displays.setDelegate(Some(ProtocolObject::from_ref(&*target)));
        let holder = item(mtm, "Full Screen On", None, "", CMD);
        holder.setSubmenu(Some(&displays));
        view.addItem(&holder);
        separator(mtm, &view);
        let stats = doing(&view, Action::Stats, "Stats Overlay");
        let on_top = doing(&view, Action::AlwaysOnTop, "Always on Top");

        let window = menu(mtm, &bar, "Window");
        standard(&window, "Minimize", sel!(performMiniaturize:), "m", CMD);
        standard(&window, "Zoom", sel!(performZoom:), "", CMD);

        let help = menu(mtm, &bar, "Help");
        doing(&help, Action::Shortcuts, "Keyboard Shortcuts");

        // The system adds its own "Enter Full Screen" to a View menu unless
        // told not to. Ours goes to the chosen display; that one would not.
        // Registered defaults are not written to disk.
        let defaults = NSDictionary::from_slices(
            &[ns_string!("NSFullScreenMenuItemEverywhere")],
            &[&*NSNumber::new_bool(false) as &objc2::runtime::AnyObject],
        );
        // SAFETY: a dictionary of string keys and property list values, as the method expects.
        unsafe { NSUserDefaults::standardUserDefaults().registerDefaults(&defaults) };

        let app = NSApplication::sharedApplication(mtm);
        app.setMainMenu(Some(&bar));
        app.setWindowsMenu(Some(&window));
        app.setHelpMenu(Some(&help));

        let mut this = Self {
            target,
            rx,
            updates,
            screenshot,
            record,
            pause,
            replay,
            fullscreen,
            displays,
            stats,
            on_top,
            keyed,
            shown: None,
        };
        this.sync(&State::default());
        this
    }

    /// The next item chosen since the last call, if any.
    pub fn poll(&self) -> Option<Command> {
        self.rx.try_recv().ok()
    }

    /// Make the items show `state`.
    pub fn sync(&mut self, state: &State) {
        if self.shown.as_ref() == Some(state) {
            return;
        }
        self.updates.setHidden(!state.can_update);
        self.screenshot.setEnabled(state.session);
        self.record.setEnabled(state.can_record);
        self.record.setTitle(if state.recording {
            ns_string!("Stop Recording")
        } else {
            ns_string!("Start Recording")
        });
        self.pause.setEnabled(state.recording);
        self.pause.setTitle(if state.paused { ns_string!("Resume Recording") } else { ns_string!("Pause Recording") });
        self.replay.setEnabled(state.can_replay);
        self.fullscreen.setTitle(if state.fullscreen {
            ns_string!("Exit Full Screen")
        } else {
            ns_string!("Enter Full Screen")
        });
        self.target.ivars().chosen_display.replace(state.fullscreen_display.clone());
        check(&self.stats, state.stats);
        check(&self.on_top, state.always_on_top);
        for (action, item) in &self.keyed {
            // The menu gets a key before the window does, so while the
            // panel waits for one no item has any.
            let chord = if state.listening { None } else { menu_chord(&state.shortcuts, *action) };
            set_shortcut(item, chord);
        }
        self.shown = Some(state.clone());
    }

    /// The menu bar as built, one item a line, for `--menu-dump`.
    pub fn dump(&self) -> String {
        self.target.list_displays(&self.displays);
        let mut out = String::new();
        if let Some(bar) = NSApplication::sharedApplication(self.mtm()).mainMenu() {
            for (i, top) in bar.itemArray().iter().enumerate() {
                let Some(menu) = top.submenu() else { continue };
                let title = if i == 0 { "(application)".to_string() } else { menu.title().to_string() };
                out += &format!("{title}\n");
                describe(&menu, 1, &mut out);
            }
        }
        out
    }

    /// Choose an item as a click would, by path ("View>Stats Overlay"; the
    /// application menu is "App"). For `--menu-click`.
    pub fn click(&self, path: &str) -> Result<(), String> {
        let bar = NSApplication::sharedApplication(self.mtm()).mainMenu().ok_or("no menu bar")?;
        let mut parts = path.split('>');
        let first = parts.next().unwrap_or_default();
        let mut menu = bar
            .itemArray()
            .iter()
            .enumerate()
            .filter_map(|(i, top)| Some((i, top.submenu()?)))
            .find(|(i, menu)| (*i == 0 && first == "App") || menu.title().to_string() == first)
            .map(|(_, menu)| menu)
            .ok_or(format!("no menu named {first}"))?;
        let mut parts = parts.peekable();
        while let Some(part) = parts.next() {
            self.refresh(&menu);
            let index = menu.indexOfItemWithTitle(&NSString::from_str(part));
            let item = menu.itemWithTitle(&NSString::from_str(part)).ok_or(format!("no item named {part}"))?;
            if parts.peek().is_some() {
                menu = item.submenu().ok_or(format!("{part} is not a submenu"))?;
            } else if !item.isEnabled() {
                return Err(format!("{part} is disabled"));
            } else {
                menu.performActionForItemAtIndex(index);
            }
        }
        Ok(())
    }

    /// Bring a menu up to date the way opening it would.
    fn refresh(&self, menu: &NSMenu) {
        if *menu == *self.displays {
            self.target.list_displays(menu);
        }
        menu.update();
    }

    fn mtm(&self) -> MainThreadMarker {
        self.target.mtm()
    }
}

fn describe(menu: &NSMenu, depth: usize, out: &mut String) {
    // Runs the validation that opening the menu would.
    menu.update();
    for item in menu.itemArray().iter() {
        let pad = "  ".repeat(depth);
        if item.isSeparatorItem() {
            out.push_str(&format!("{pad}----\n"));
            continue;
        }
        let mark = if item.state() != 0 { "[x]" } else { "[ ]" };
        let mut line = format!("{pad}{mark} {}", item.title());
        let key = item.keyEquivalent().to_string();
        if !key.is_empty() {
            let mods = item.keyEquivalentModifierMask();
            let mut shortcut = String::new();
            for (flag, name) in [
                (NSEventModifierFlags::Control, "Ctrl-"),
                (NSEventModifierFlags::Option, "Option-"),
                (NSEventModifierFlags::Shift, "Shift-"),
                (NSEventModifierFlags::Command, "Cmd-"),
            ] {
                if mods.contains(flag) {
                    shortcut += name;
                }
            }
            line += &format!("   {shortcut}{}", key.to_uppercase());
        }
        if !item.isEnabled() {
            line += "   (disabled)";
        }
        out.push_str(&line);
        out.push('\n');
        if let Some(sub) = item.submenu() {
            describe(&sub, depth + 1, out);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_menu_and_the_app_never_both_run_a_shortcut() {
        let chord = |text| Chord::parse(text).unwrap();
        let mut s = Shortcuts::default();
        assert!(handles(&s, Action::Record, chord("Cmd+R")));
        assert!(!handles(&s, Action::Record, chord("R")));
        // Only the first with Cmd is the menu's.
        s.assign(Action::Record, None, chord("Cmd+J"));
        assert!(!handles(&s, Action::Record, chord("Cmd+J")));
        // No menu item, and a key the menu cannot show.
        s.assign(Action::Mute, None, chord("Cmd+U"));
        assert!(!handles(&s, Action::Mute, chord("Cmd+U")));
        s.assign(Action::AlwaysOnTop, None, chord("Cmd+F5"));
        assert!(!handles(&s, Action::AlwaysOnTop, chord("Cmd+F5")));
    }

    #[test]
    fn keys_are_written_as_appkit_wants_them() {
        for (key, c) in [(Key::S, 's'), (Key::Num3, '3'), (Key::Comma, ','), (Key::Slash, '/'), (Key::Enter, '\r')] {
            assert_eq!(key_equivalent(key), Some(c));
        }
        assert_eq!(key_equivalent(Key::F5), None);
    }
}
