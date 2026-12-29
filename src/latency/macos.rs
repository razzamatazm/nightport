use super::Display;

mod cg {
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct Rect {
        pub x: f64,
        pub y: f64,
        pub width: f64,
        pub height: f64,
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    extern "C" {
        pub fn CGGetOnlineDisplayList(max: u32, displays: *mut u32, count: *mut u32) -> i32;
        pub fn CGDisplayBounds(display: u32) -> Rect;
        pub fn CGDisplayCopyDisplayMode(display: u32) -> *mut std::ffi::c_void;
        pub fn CGDisplayModeGetRefreshRate(mode: *mut std::ffi::c_void) -> f64;
        pub fn CGDisplayModeRelease(mode: *mut std::ffi::c_void);
    }
}

/// Every connected display. The online list, because the active list comes
/// back empty in a process that has not opened a window yet.
pub fn displays() -> Vec<Display> {
    let mut ids = [0u32; 16];
    let mut count = 0u32;
    // SAFETY: the list pointer is valid for the 16 entries passed as the maximum, and the count
    // pointer for one.
    if unsafe { cg::CGGetOnlineDisplayList(ids.len() as u32, ids.as_mut_ptr(), &mut count) } != 0 {
        return Vec::new();
    }
    ids[..count as usize]
        .iter()
        .map(|&id| {
            // SAFETY: `id` came from the online display list. The mode is checked for null before
            // use and released once, here.
            unsafe {
                let b = cg::CGDisplayBounds(id);
                let mode = cg::CGDisplayCopyDisplayMode(id);
                let refresh = if mode.is_null() {
                    0.0
                } else {
                    let r = cg::CGDisplayModeGetRefreshRate(mode);
                    cg::CGDisplayModeRelease(mode);
                    r
                };
                Display { x: b.x, y: b.y, width: b.width, height: b.height, refresh }
            }
        })
        .collect()
}
