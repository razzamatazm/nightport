//! The macOS menu bar. Items send a `Command` back to the app, which runs the
//! same entry point the bare key and the toolbar button call, so the three
//! cannot drift. The app hands the menu its state once a frame and the items
//! follow it: titles, checks, and whether they can be chosen.

use std::cell::RefCell;
use std::sync::mpsc::{channel, Receiver, Sender};

use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{NSApplication, NSEventModifierFlags, NSMenu, NSMenuDelegate, NSMenuItem};

use super::displays;
use objc2_foundation::{ns_string, NSDictionary, NSNumber, NSString, NSUserDefaults};

const APP_NAME: &str = "Genki Arcade";

/// What a menu item asks the app to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Command {
    Settings,
    Quit,
    Screenshot,
    Record,
    /// Pause the recording, or carry on with it.
    Pause,
    /// Save everything the replay buffer holds.
    SaveReplay,
    ShowRecordings,
    Fullscreen,
    /// Use this display for fullscreen. `None` is the one the window is on.
    FullscreenOn(Option<String>),
    Stats,
    AlwaysOnTop,
}

/// Commands that need nothing but their name. An item carries its place in
/// this list, plus one, as its tag.
const SIMPLE: [Command; 10] = [
    Command::Settings,
    Command::Quit,
    Command::Screenshot,
    Command::Record,
    Command::ShowRecordings,
    Command::Fullscreen,
    Command::Stats,
    Command::AlwaysOnTop,
    Command::Pause,
    Command::SaveReplay,
];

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
    screenshot: Retained<NSMenuItem>,
    record: Retained<NSMenuItem>,
    pause: Retained<NSMenuItem>,
    replay: Retained<NSMenuItem>,
    fullscreen: Retained<NSMenuItem>,
    displays: Retained<NSMenu>,
    stats: Retained<NSMenuItem>,
    on_top: Retained<NSMenuItem>,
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
        let own = |menu: &NSMenu, command: Command, title: &str, key: &str, mods: NSEventModifierFlags| {
            let item = item(mtm, title, Some(sel!(menuCommand:)), key, mods);
            let tag = SIMPLE.iter().position(|c| *c == command).expect("a simple command") + 1;
            item.setTag(tag as isize);
            // SAFETY: the target implements `menuCommand:` and outlives the item: both live in
            // the `MenuBar`.
            unsafe { item.setTarget(Some(&target)) };
            menu.addItem(&item);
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
        separator(mtm, &app_menu);
        own(&app_menu, Command::Settings, "Settings…", ",", CMD);
        separator(mtm, &app_menu);
        standard(&app_menu, &format!("Hide {APP_NAME}"), sel!(hide:), "h", CMD);
        standard(&app_menu, "Hide Others", sel!(hideOtherApplications:), "h", CMD | NSEventModifierFlags::Option);
        standard(&app_menu, "Show All", sel!(unhideAllApplications:), "", CMD);
        separator(mtm, &app_menu);
        // Quit closes the window rather than terminating, so a recording in
        // progress is finished the same way on both routes.
        own(&app_menu, Command::Quit, &format!("Quit {APP_NAME}"), "q", CMD);

        let file = menu(mtm, &bar, "File");
        file.setAutoenablesItems(false);
        let screenshot = own(&file, Command::Screenshot, "Take Screenshot", "s", CMD);
        let record = own(&file, Command::Record, "Start Recording", "r", CMD);
        let pause = own(&file, Command::Pause, "Pause Recording", "k", CMD);
        // No shortcut: Cmd-B has no settled meaning for this, and the bare B key does it.
        let replay = own(&file, Command::SaveReplay, "Save Replay", "", CMD);
        own(&file, Command::ShowRecordings, "Show Recordings in Finder", "", CMD);
        separator(mtm, &file);
        standard(&file, "Close Window", sel!(performClose:), "w", CMD);

        let view = menu(mtm, &bar, "View");
        view.setAutoenablesItems(false);
        let fullscreen = own(&view, Command::Fullscreen, "Enter Full Screen", "f", CMD | NSEventModifierFlags::Control);
        let displays = NSMenu::initWithTitle(NSMenu::alloc(mtm), ns_string!("Full Screen On"));
        displays.setAutoenablesItems(false);
        displays.setDelegate(Some(ProtocolObject::from_ref(&*target)));
        let holder = item(mtm, "Full Screen On", None, "", CMD);
        holder.setSubmenu(Some(&displays));
        view.addItem(&holder);
        separator(mtm, &view);
        let stats = own(&view, Command::Stats, "Stats Overlay", "i", CMD);
        let on_top = own(&view, Command::AlwaysOnTop, "Always on Top", "", CMD);

        let window = menu(mtm, &bar, "Window");
        standard(&window, "Minimize", sel!(performMiniaturize:), "m", CMD);
        standard(&window, "Zoom", sel!(performZoom:), "", CMD);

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

        let mut this =
            Self { target, rx, screenshot, record, pause, replay, fullscreen, displays, stats, on_top, shown: None };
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
