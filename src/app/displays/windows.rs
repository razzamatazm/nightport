//! A window goes fullscreen on the display it is on, so it is moved to the
//! chosen display first, and put back where it was once fullscreen has ended.

use std::cell::Cell;
use std::time::{Duration, Instant};

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use windows::core::BOOL;
use windows::Win32::Devices::Display::{
    DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes, QueryDisplayConfig,
    DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
    DISPLAYCONFIG_SOURCE_DEVICE_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME, QDC_ONLY_ACTIVE_PATHS,
};
use windows::Win32::Foundation::{ERROR_SUCCESS, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MonitorFromWindow, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
    MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowLongW, GetWindowPlacement, GetWindowRect, SetWindowPlacement, SetWindowPos, ShowWindow, GWL_EXSTYLE,
    GWL_STYLE, HWND_NOTOPMOST, HWND_TOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SW_SHOWMAXIMIZED,
    SW_SHOWNOACTIVATE, WINDOWPLACEMENT, WS_CAPTION, WS_EX_TOPMOST,
};

pub struct Display {
    /// The system's path for the display on its connector. Unlike its place
    /// in the list or its display number, this is the same after a replug
    /// or a restart.
    pub id: String,
    pub name: String,
    /// What the window system calls it for now, such as `\\\\.\\DISPLAY1`.
    device: String,
}

fn text(chars: &[u16]) -> String {
    String::from_utf16_lossy(chars.split(|c| *c == 0).next().unwrap_or_default())
}

/// Every connected display, in the system's order.
pub fn list() -> Vec<Display> {
    let (mut path_count, mut mode_count) = (0, 0);
    // SAFETY: the counts are valid places to write to. The arrays are as long as the counts
    // passed with them, which come back as the number filled in.
    let paths = unsafe {
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut path_count, &mut mode_count) != ERROR_SUCCESS {
            return Vec::new();
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); path_count as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); mode_count as usize];
        let read = QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut path_count,
            paths.as_mut_ptr(),
            &mut mode_count,
            modes.as_mut_ptr(),
            None,
        );
        if read != ERROR_SUCCESS {
            return Vec::new();
        }
        paths.truncate(path_count as usize);
        paths
    };
    let mut all: Vec<Display> = Vec::new();
    for path in paths {
        let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                adapterId: path.sourceInfo.adapterId,
                id: path.sourceInfo.id,
            },
            ..Default::default()
        };
        let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME {
            header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                r#type: DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
                size: size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32,
                adapterId: path.targetInfo.adapterId,
                id: path.targetInfo.id,
            },
            ..Default::default()
        };
        // SAFETY: each header states the size of the structure it heads and which one it is.
        let read = unsafe {
            DisplayConfigGetDeviceInfo((&raw mut source).cast()) == 0
                && DisplayConfigGetDeviceInfo((&raw mut target).cast()) == 0
        };
        // A display that mirrors another shares its picture, and so is no second place to go.
        let device = text(&source.viewGdiDeviceName);
        if !read || all.iter().any(|d| d.device == device) {
            continue;
        }
        let name = Some(text(&target.monitorFriendlyDeviceName)).filter(|name| !name.is_empty());
        // A laptop's own panel has no name to give.
        let name = name.unwrap_or_else(|| format!("Display {}", device.trim_start_matches(|c: char| !c.is_numeric())));
        all.push(Display { id: text(&target.monitorDevicePath), name, device });
    }
    all
}

/// What the window system calls a monitor, and where it is.
fn info(monitor: HMONITOR) -> Option<(String, MONITORINFO)> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: the structure begins with the plain one and states its own, larger size.
    let read = unsafe { GetMonitorInfoW(monitor, (&raw mut info).cast()) };
    read.as_bool().then(|| (text(&info.szDevice), info.monitorInfo))
}

/// Every monitor there is a picture on, by what the window system calls it.
pub fn monitors() -> Vec<(String, MONITORINFO)> {
    unsafe extern "system" fn add(monitor: HMONITOR, _: HDC, _: *mut RECT, all: LPARAM) -> BOOL {
        // SAFETY: `all` is the list passed below, which nothing else touches during the call.
        unsafe { &mut *(all.0 as *mut Vec<HMONITOR>) }.push(monitor);
        true.into()
    }
    let mut all: Vec<HMONITOR> = Vec::new();
    // SAFETY: the callback has the signature asked for, and `all` outlives the call, during
    // which alone it is used.
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(add), LPARAM(&raw mut all as isize)) };
    all.into_iter().filter_map(info).collect()
}

/// Where a window was before it was moved for fullscreen.
#[derive(Clone, Copy)]
struct Home {
    placement: WINDOWPLACEMENT,
    moved: Instant,
    /// The window has been seen fullscreen since.
    arrived: bool,
}

/// The app's window, as the window system sees it.
pub struct WindowPlace {
    window: HWND,
    home: Cell<Option<Home>>,
}

impl WindowPlace {
    pub fn new(handle: &impl HasWindowHandle) -> Option<Self> {
        let RawWindowHandle::Win32(handle) = handle.window_handle().ok()?.as_raw() else {
            return None;
        };
        Some(Self { window: HWND(handle.hwnd.get() as *mut _), home: Cell::new(None) })
    }

    /// The display the window is mostly on.
    fn display(&self) -> Option<(String, MONITORINFO)> {
        // SAFETY: takes any window handle; for one that is gone it gives a monitor all the same.
        info(unsafe { MonitorFromWindow(self.window, MONITOR_DEFAULTTONEAREST) })
    }

    fn rect(&self) -> RECT {
        let mut rect = RECT::default();
        // SAFETY: a valid place to write to. A window that is gone leaves it empty.
        let _ = unsafe { GetWindowRect(self.window, &mut rect) };
        rect
    }

    /// A fullscreen window has no title bar; ours has one at any other time.
    fn fullscreen(&self) -> bool {
        // SAFETY: a read that takes any window handle.
        unsafe { GetWindowLongW(self.window, GWL_STYLE) as u32 & WS_CAPTION.0 == 0 }
    }

    /// Move the window onto a display ahead of entering fullscreen. Does
    /// nothing when the display is not connected or the window is already
    /// on it, which leaves fullscreen to use the window's own display.
    pub fn move_to(&self, display: &str) {
        let Some(target) = list().into_iter().find(|d| d.id == display) else {
            return;
        };
        let Some((_, area)) = monitors().into_iter().find(|(device, _)| *device == target.device) else {
            return;
        };
        if self.display().is_none_or(|(device, _)| device == target.device) {
            return;
        }
        let mut placement = WINDOWPLACEMENT { length: size_of::<WINDOWPLACEMENT>() as u32, ..Default::default() };
        // SAFETY: the structure states its size, and the window is this thread's own.
        if unsafe { GetWindowPlacement(self.window, &mut placement) }.is_err() {
            return;
        }
        // Keep the first home if a second move comes before the window is back.
        let first = self.home.take().map_or(placement, |home| home.placement);
        self.home.set(Some(Home { placement: first, moved: Instant::now(), arrived: false }));
        // SAFETY: calls that take any window handle, on the thread that owns this one.
        unsafe {
            if placement.showCmd == SW_SHOWMAXIMIZED.0 as u32 {
                let _ = ShowWindow(self.window, SW_SHOWNOACTIVATE);
            }
            // Centred, and no larger than the display, so the window is wholly on it.
            let (rect, area) = (self.rect(), area.rcWork);
            let width = (rect.right - rect.left).min(area.right - area.left);
            let height = (rect.bottom - rect.top).min(area.bottom - area.top);
            let x = area.left + (area.right - area.left - width) / 2;
            let y = area.top + (area.bottom - area.top - height) / 2;
            let _ = SetWindowPos(self.window, None, x, y, width, height, SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }

    /// Put the window back once a fullscreen it was moved for has ended, or
    /// has not come within a few seconds. Called once a frame.
    pub fn settle(&self) {
        let Some(mut home) = self.home.get() else {
            return;
        };
        if self.fullscreen() {
            home.arrived = true;
            self.home.set(Some(home));
        } else if home.arrived || home.moved.elapsed() > Duration::from_secs(3) {
            self.home.set(None);
            // The first call can cross to a display with another scale, which resizes the window
            // on the way. The second then puts it right.
            for _ in 0..2 {
                // SAFETY: the placement is one this window had, and states its size.
                let _ = unsafe { SetWindowPlacement(self.window, &home.placement) };
            }
        }
    }

    /// Hold the window above other apps' windows, or stop. Called once a
    /// frame and compared with the window's real level. A fullscreen window
    /// stays at the normal level, or nothing could be switched to over it.
    pub fn keep_on_top(&self, on: bool) {
        let want = on && !self.fullscreen();
        // SAFETY: calls that take any window handle, on the thread that owns this one.
        unsafe {
            let above = GetWindowLongW(self.window, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0;
            if above != want {
                let after = if want { HWND_TOPMOST } else { HWND_NOTOPMOST };
                let _ = SetWindowPos(self.window, Some(after), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
            }
        }
    }

    /// One line on where the window is, for `--window-info`.
    pub fn describe(&self) -> String {
        let rect = self.rect();
        let screen = self.display().map_or("no display".to_string(), |(device, info)| {
            let name = list().into_iter().find(|d| d.device == device).map_or(device, |d| d.name);
            let area = info.rcMonitor;
            format!("{name} ({}x{})", area.right - area.left, area.bottom - area.top)
        });
        // SAFETY: a read that takes any window handle.
        let above = unsafe { GetWindowLongW(self.window, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0 };
        format!(
            "window {}x{} at {},{} on {screen}, {}{}",
            rect.right - rect.left,
            rect.bottom - rect.top,
            rect.left,
            rect.top,
            if above { "above other windows" } else { "normal level" },
            if self.fullscreen() { ", fullscreen" } else { "" }
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_ends_at_its_terminator() {
        assert_eq!(text(&[72, 105, 0, 88]), "Hi");
        assert_eq!(text(&[0; 4]), "");
        assert_eq!(text(&[72, 105]), "Hi");
    }
}
