//! Sparkle, which finds, checks and installs updates.
//!
//! The framework is loaded from the app bundle at run time, not linked, so a
//! plain `cargo run` works without it and simply has no updates.

use std::cell::{Cell, RefCell};

use block2::{Block, RcBlock};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, NSObject};
use objc2::{define_class, msg_send, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_foundation::{ns_string, NSBundle, NSString};

use super::Status;
use crate::settings::Settings;

/// Sparkle's `SPUUserUpdateChoiceSkip`.
const CHOICE_SKIP: isize = 0;

struct Ivars {
    status: RefCell<Status>,
    wake: Box<dyn Fn()>,
    /// A recording or a replay is being written.
    busy: Cell<bool>,
    /// Sparkle's go-ahead to relaunch, held back while `busy`.
    relaunch: RefCell<Option<RcBlock<dyn Fn()>>>,
    /// The relaunch was held back and the user has not been told.
    held: Cell<bool>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop impl.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = Ivars]
    struct Delegate;

    // From SPUStandardUserDriverDelegate and SPUUpdaterDelegate, whose methods
    // are all optional and looked up by name. Sparkle calls them on the main
    // thread.
    impl Delegate {
        #[unsafe(method(supportsGentleScheduledUpdateReminders))]
        fn gentle(&self) -> bool {
            true
        }

        // The daily check never opens a window over the game: the notice in
        // Settings tells of what it found.
        #[unsafe(method(standardUserDriverShouldHandleShowingScheduledUpdate:andInImmediateFocus:))]
        fn should_show(&self, _update: &AnyObject, _focus: bool) -> bool {
            false
        }

        #[unsafe(method(standardUserDriverWillHandleShowingUpdate:forUpdate:state:))]
        fn found(&self, _sparkle_shows_it: bool, update: &AnyObject, _state: &AnyObject) {
            // SAFETY: an SUAppcastItem, whose `displayVersionString` is a string and never nil.
            let version: Retained<NSString> = unsafe { msg_send![update, displayVersionString] };
            self.set(Status::Available(version.to_string()));
        }

        #[unsafe(method(updaterDidNotFindUpdate:))]
        fn none_found(&self, _updater: &AnyObject) {
            self.set(Status::Current);
        }

        #[unsafe(method(updater:userDidMakeChoice:forUpdate:state:))]
        fn chose(&self, _updater: &AnyObject, choice: isize, _update: &AnyObject, _state: &AnyObject) {
            if choice == CHOICE_SKIP {
                self.set(Status::Unknown);
            }
        }

        #[unsafe(method(updater:shouldPostponeRelaunchForUpdate:untilInvokingBlock:))]
        fn should_wait(&self, _updater: &AnyObject, _update: &AnyObject, go: &Block<dyn Fn()>) -> bool {
            let busy = self.ivars().busy.get();
            if busy {
                self.ivars().relaunch.replace(Some(go.copy()));
                self.ivars().held.set(true);
                (self.ivars().wake)();
            }
            busy
        }
    }
);

impl Delegate {
    fn set(&self, status: Status) {
        self.ivars().status.replace(status);
        (self.ivars().wake)();
    }
}

pub struct Updater {
    /// An SPUStandardUpdaterController. It holds the delegate weakly.
    controller: Retained<AnyObject>,
    delegate: Retained<Delegate>,
    /// The daily check as Sparkle was last told.
    auto: Option<bool>,
}

impl Updater {
    /// `None` outside an app bundle with Sparkle in it. `wake` is called when
    /// the status changes.
    pub fn start(_settings: &Settings, wake: impl Fn() + Send + Sync + 'static) -> Option<Self> {
        let mtm = MainThreadMarker::new()?;
        let bundle = NSBundle::mainBundle();
        // Without its key Sparkle would greet the user with an error.
        bundle.objectForInfoDictionaryKey(ns_string!("SUPublicEDKey"))?;
        let path = bundle.privateFrameworksPath()?.stringByAppendingString(ns_string!("/Sparkle.framework"));
        let sparkle = NSBundle::bundleWithPath(&path)?;
        // SAFETY: the framework this app ships with, under the app's own signature.
        if !unsafe { sparkle.load() } {
            log::warn!("Sparkle did not load");
            return None;
        }
        let class = AnyClass::get(c"SPUStandardUpdaterController")?;
        let delegate = Delegate::alloc(mtm).set_ivars(Ivars {
            status: RefCell::default(),
            wake: Box::new(wake),
            busy: Cell::new(false),
            relaunch: RefCell::new(None),
            held: Cell::new(false),
        });
        // SAFETY: `delegate` was just allocated with its ivars set, and NSObject's init has no
        // other preconditions.
        let delegate: Retained<Delegate> = unsafe { msg_send![super(delegate), init] };
        // SAFETY: the class's documented initialiser, called on the main thread. Both delegates
        // are optional-method protocols that `Delegate` answers with matching signatures, and it
        // is kept as long as the controller.
        let controller: Option<Retained<AnyObject>> = unsafe {
            let new: objc2::rc::Allocated<AnyObject> = msg_send![class, alloc];
            msg_send![
                new,
                initWithStartingUpdater: true,
                updaterDelegate: &*delegate,
                userDriverDelegate: &*delegate,
            ]
        };
        Some(Self { controller: controller?, delegate, auto: None })
    }

    /// Called every frame: passes the daily check's switch on to Sparkle, and
    /// lets a relaunch go ahead once nothing is `busy` being written.
    pub fn sync(&mut self, settings: &mut Settings, busy: bool) {
        if self.auto != Some(settings.update_auto) {
            self.auto = Some(settings.update_auto);
            // SAFETY: a BOOL property of the controller's SPUUpdater, set on the main thread.
            unsafe {
                let updater: Retained<AnyObject> = msg_send![&*self.controller, updater];
                let _: () = msg_send![&*updater, setAutomaticallyChecksForUpdates: settings.update_auto];
            }
        }
        let ivars = self.delegate.ivars();
        ivars.busy.set(busy);
        if !busy {
            // Taken out first: going ahead can call back into the delegate.
            let go = ivars.relaunch.take();
            if let Some(go) = go {
                go.call(());
            }
        }
    }

    /// True once after a relaunch was held back. Sparkle's window does not
    /// say so: its button would seem to do nothing.
    pub fn take_held(&self) -> bool {
        self.delegate.ivars().held.take()
    }

    /// Check now. Sparkle shows the outcome in a window of its own, and
    /// brings up an update it has already found.
    pub fn check(&self) {
        // SAFETY: the controller's action method, whose sender may be nil, on the main thread.
        let _: () = unsafe { msg_send![&*self.controller, checkForUpdates: None::<&AnyObject>] };
    }

    pub fn status(&self) -> Status {
        self.delegate.ivars().status.borrow().clone()
    }

    /// Show the update found, with the button that installs it.
    pub fn get(&self) {
        self.check();
    }
}
