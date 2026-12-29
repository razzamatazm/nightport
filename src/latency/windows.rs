use windows::core::HSTRING;
use windows::Win32::Graphics::Gdi::{EnumDisplaySettingsW, DEVMODEW, ENUM_CURRENT_SETTINGS};
use windows::Win32::UI::HiDpi::{
    GetDpiForSystem, SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

use super::Display;

/// Every connected display. Windows are placed in the points of the main
/// display's scale, so that is what these are in.
pub fn displays() -> Vec<Display> {
    // Without this the sizes come back already scaled. The window made later asks for the same.
    // SAFETY: a plain setting, which fails harmlessly if it has been made before.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    // SAFETY: takes nothing.
    let scale = f64::from(unsafe { GetDpiForSystem() }) / 96.0;
    crate::app::monitors()
        .into_iter()
        .map(|(device, info)| {
            let mut mode = DEVMODEW { dmSize: size_of::<DEVMODEW>() as u16, ..Default::default() };
            // SAFETY: the structure states its size, and the name outlives the call. One that
            // fails leaves the rate at zero.
            let _ = unsafe { EnumDisplaySettingsW(&HSTRING::from(device), ENUM_CURRENT_SETTINGS, &mut mode) };
            let area = info.rcMonitor;
            Display {
                x: f64::from(area.left) / scale,
                y: f64::from(area.top) / scale,
                width: f64::from(area.right - area.left) / scale,
                height: f64::from(area.bottom - area.top) / scale,
                refresh: f64::from(mode.dmDisplayFrequency),
            }
        })
        .collect()
}
