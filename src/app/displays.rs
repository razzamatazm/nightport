//! The connected displays, and moving the window between them for
//! fullscreen. macOS has no "go fullscreen on that display": a window goes
//! fullscreen on the display it is on. So the window is moved to the chosen
//! display first, and put back where it was once fullscreen has ended.

use std::cell::Cell;
use std::time::{Duration, Instant};

use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol};
use objc2::{define_class, msg_send, sel, DefinedClass, MainThreadMarker, MainThreadOnly};
use objc2_app_kit::{
    NSFloatingWindowLevel, NSNormalWindowLevel, NSScreen, NSView, NSWindow, NSWindowDidExitFullScreenNotification,
    NSWindowStyleMask,
};
use objc2_core_foundation::{CFRetained, CFUUID};
use objc2_foundation::{ns_string, NSNotification, NSNotificationCenter, NSNumber, NSPoint, NSRect, NSSize};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn CGDisplayCreateUUIDFromDisplayID(display: u32) -> *mut CFUUID;
}

pub struct Display {
    /// The system's UUID for the display. Unlike its place in the list or
    /// its display number, this is the same after a replug or a restart.
    pub id: String,
    pub name: String,
}

fn id_of(screen: &NSScreen) -> Option<String> {
    let number = screen.deviceDescription().objectForKey(ns_string!("NSScreenNumber"))?;
    let number = number.downcast::<NSNumber>().ok()?.unsignedIntValue();
    // SAFETY: takes any display number and returns null for one it does not know.
    let uuid = std::ptr::NonNull::new(unsafe { CGDisplayCreateUUIDFromDisplayID(number) })?;
    // SAFETY: a "Create" function hands over one reference, released when this drops.
    let uuid = unsafe { CFRetained::from_raw(uuid) };
    Some(CFUUID::new_string(None, Some(&uuid))?.to_string())
}

/// Every connected display, in the system's order.
pub fn list(mtm: MainThreadMarker) -> Vec<Display> {
    NSScreen::screens(mtm)
        .iter()
        .filter_map(|screen| Some(Display { id: id_of(&screen)?, name: screen.localizedName().to_string() }))
        .collect()
}

struct WatcherIvars {
    window: Retained<NSWindow>,
    /// Where the window was before it was moved for fullscreen, and when
    /// it was moved.
    home: Cell<Option<(NSRect, Instant)>>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements; no Drop impl.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[ivars = WatcherIvars]
    struct Watcher;

    impl Watcher {
        // Sent once the animation out of fullscreen has finished, whichever
        // way it was left. Moving the window any earlier fights the animation.
        #[unsafe(method(didExitFullScreen:))]
        fn did_exit_fullscreen(&self, _notification: &NSNotification) {
            if let Some((home, _)) = self.ivars().home.take() {
                self.ivars().window.setFrame_display(home, true);
            }
        }
    }

    unsafe impl NSObjectProtocol for Watcher {}
);

/// The app's window, as AppKit sees it.
pub struct WindowPlace {
    watcher: Retained<Watcher>,
}

impl WindowPlace {
    pub fn new(handle: &impl HasWindowHandle) -> Option<Self> {
        let mtm = MainThreadMarker::new()?;
        let RawWindowHandle::AppKit(handle) = handle.window_handle().ok()?.as_raw() else {
            return None;
        };
        // SAFETY: an AppKit window handle holds a valid NSView, and this is the main thread.
        let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
        let window = view.window()?;
        let this = Watcher::alloc(mtm).set_ivars(WatcherIvars { window: window.clone(), home: Cell::new(None) });
        // SAFETY: `this` was just allocated with its ivars set, and NSObject's init has no other
        // preconditions.
        let watcher: Retained<Watcher> = unsafe { msg_send![super(this), init] };
        // SAFETY: the watcher implements the selector with a notification argument. The centre
        // does not retain it and drops the registration when it is freed.
        unsafe {
            NSNotificationCenter::defaultCenter().addObserver_selector_name_object(
                &watcher,
                sel!(didExitFullScreen:),
                Some(NSWindowDidExitFullScreenNotification),
                Some(&window),
            );
        }
        Some(Self { watcher })
    }

    fn window(&self) -> &NSWindow {
        &self.watcher.ivars().window
    }

    /// Move the window onto a display ahead of entering fullscreen. Does
    /// nothing when the display is not connected or the window is already
    /// on it, which leaves fullscreen to use the window's own display.
    pub fn move_to(&self, display: &str) {
        let window = self.window();
        let Some(target) = NSScreen::screens(self.watcher.mtm()).iter().find(|s| id_of(s).as_deref() == Some(display))
        else {
            return;
        };
        if window.screen().and_then(|s| id_of(&s)).as_deref() == Some(display) {
            return;
        }
        let home = window.frame();
        // Centred, and no larger than the display, so the window is wholly
        // on it: a window counts as on the display that holds most of it.
        let area = target.visibleFrame();
        let size = NSSize::new(home.size.width.min(area.size.width), home.size.height.min(area.size.height));
        let origin = NSPoint::new(
            area.origin.x + (area.size.width - size.width) / 2.0,
            area.origin.y + (area.size.height - size.height) / 2.0,
        );
        // Keep the first home if a second move comes before the window is back.
        let ivars = self.watcher.ivars();
        ivars.home.set(ivars.home.take().or(Some((home, Instant::now()))));
        window.setFrame_display(NSRect::new(origin, size), true);
    }

    /// Put the window back if it was moved for a fullscreen that never
    /// came. macOS refuses fullscreen without saying so in some states (a
    /// locked screen, for one), which would leave the window stranded on
    /// the other display. Called once a frame.
    pub fn settle(&self) {
        let ivars = self.watcher.ivars();
        let Some((home, moved)) = ivars.home.get() else {
            return;
        };
        // The style bit is set from the start of the animation in to the
        // end of the animation out.
        let fullscreen = self.window().styleMask().contains(NSWindowStyleMask::FullScreen);
        if !fullscreen && moved.elapsed() > Duration::from_secs(3) {
            ivars.home.set(None);
            self.window().setFrame_display(home, true);
        }
    }

    /// Hold the window above other apps' windows, or stop. Called once a
    /// frame and compared with the window's real level, because entering
    /// and leaving fullscreen reset it. A fullscreen window has a space to
    /// itself and stays at the normal level.
    pub fn keep_on_top(&self, on: bool) {
        let window = self.window();
        let fullscreen = window.styleMask().contains(NSWindowStyleMask::FullScreen);
        let level = if on && !fullscreen { NSFloatingWindowLevel } else { NSNormalWindowLevel };
        if window.level() != level {
            window.setLevel(level);
        }
    }

    /// One line on where the window is, for `--window-info`.
    pub fn describe(&self) -> String {
        let window = self.window();
        let frame = window.frame();
        let screen = window.screen().map_or("no display".to_string(), |s| {
            let f = s.frame();
            format!("{} ({}x{})", s.localizedName(), f.size.width, f.size.height)
        });
        format!(
            "window {}x{} at {},{} on {screen}, level {}",
            frame.size.width,
            frame.size.height,
            frame.origin.x,
            frame.origin.y,
            window.level()
        )
    }
}
