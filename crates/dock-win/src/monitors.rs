//! Per-monitor DPI awareness and primary monitor geometry.

use dock_core::geometry::Rect;
use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
    SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonitorInfo {
    pub rect: Rect,
    pub work: Rect,
    pub dpi: u32,
}

impl MonitorInfo {
    pub fn scale(&self) -> f32 {
        (self.dpi as f32 / 96.0).max(0.5)
    }
}

/// Enables Per-Monitor DPI Awareness v2 for the entire process. Call once early in `main`.
pub fn enable_per_monitor_dpi() {
    // SAFETY: The call takes only a predefined context constant and no pointer. Windows returns an
    // error if the awareness is already set.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

pub fn primary_monitor() -> Option<MonitorInfo> {
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let (mut dpi, mut dpi_y) = (96, 96);
    // SAFETY: `info` has its true `cbSize`, and `dpi` and `dpi_y` are live locals for the results.
    // The monitor handle is passed by value, and a monitor that is gone gives an error.
    unsafe {
        let monitor = MonitorFromPoint(POINT::default(), MONITOR_DEFAULTTOPRIMARY);
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return None;
        }
        if GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut dpi_y).is_err() {
            dpi = 96;
        }
    }
    let [rect, work] =
        [info.rcMonitor, info.rcWork].map(|r| Rect::new(r.left, r.top, r.right, r.bottom));
    Some(MonitorInfo { rect, work, dpi })
}

/// Returns current cursor position in screen device pixels.
pub fn cursor_pos() -> Option<(i32, i32)> {
    let mut pt = POINT::default();
    // SAFETY: `pt` is a live local `POINT`, and `GetCursorPos` writes only that structure.
    unsafe { GetCursorPos(&mut pt) }.ok()?;
    Some((pt.x, pt.y))
}
