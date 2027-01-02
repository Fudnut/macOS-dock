//! Per-monitor DPI awareness and monitor geometry enumeration.

use dock_core::geometry::Rect;
use windows::Win32::Foundation::{LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTOPRIMARY, MONITORINFO,
    MONITORINFOEXW, MonitorFromPoint,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForMonitor, MDT_EFFECTIVE_DPI,
    SetProcessDpiAwarenessContext,
};
use windows::core::BOOL;

use crate::from_wide_slice;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MonitorInfo {
    pub handle: isize,
    pub rect: Rect,
    pub work: Rect,
    pub dpi: u32,
    pub primary: bool,
    pub name: String,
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

fn rect_of(r: RECT) -> Rect {
    Rect::new(r.left, r.top, r.right, r.bottom)
}

fn query_dpi(hmon: HMONITOR) -> u32 {
    let (mut dx, mut dy) = (96u32, 96u32);
    // SAFETY: `dx` and `dy` are live locals for the two results. `hmon` is passed by value, and a
    // monitor that is gone gives an error.
    unsafe {
        if GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok() && dx > 0 {
            dx
        } else {
            96
        }
    }
}

pub fn primary_monitor() -> Option<MonitorInfo> {
    // SAFETY: `cbSize` is the size of `MONITORINFOEXW`, and `mi` is a full structure of that type
    // with `monitorInfo` at offset 0, so Windows writes only inside `mi`.
    unsafe {
        let hmon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        if hmon.is_invalid() {
            return None;
        }
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if !GetMonitorInfoW(hmon, &mut mi.monitorInfo as *mut MONITORINFO).as_bool() {
            return None;
        }
        Some(MonitorInfo {
            handle: hmon.0 as isize,
            rect: rect_of(mi.monitorInfo.rcMonitor),
            work: rect_of(mi.monitorInfo.rcWork),
            dpi: query_dpi(hmon),
            primary: mi.monitorInfo.dwFlags & 1 != 0,
            name: from_wide_slice(&mi.szDevice),
        })
    }
}

unsafe extern "system" fn enum_monitors_cb(
    hmon: HMONITOR,
    _hdc: HDC,
    _rc: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    // SAFETY: `lparam` is the pointer to the `Vec` from `all_monitors`, which does not touch it
    // until the enumeration ends. `mi` is a full `MONITORINFOEXW` and `cbSize` is its size, so
    // Windows writes only inside `mi`.
    unsafe {
        let out = &mut *(lparam.0 as *mut Vec<MonitorInfo>);
        let mut mi = MONITORINFOEXW::default();
        mi.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        if GetMonitorInfoW(hmon, &mut mi.monitorInfo as *mut MONITORINFO).as_bool() {
            out.push(MonitorInfo {
                handle: hmon.0 as isize,
                rect: rect_of(mi.monitorInfo.rcMonitor),
                work: rect_of(mi.monitorInfo.rcWork),
                dpi: query_dpi(hmon),
                primary: mi.monitorInfo.dwFlags & 1 != 0,
                name: from_wide_slice(&mi.szDevice),
            });
        }
    }
    BOOL(1)
}

pub fn all_monitors() -> Vec<MonitorInfo> {
    let mut out = Vec::new();
    // SAFETY: `EnumDisplayMonitors` calls `enum_monitors_cb` only before it returns, on this
    // thread, so the pointer to `out` stays valid. The callback casts it back to the same `Vec`
    // type.
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(enum_monitors_cb),
            LPARAM(&mut out as *mut Vec<MonitorInfo> as isize),
        );
    }
    out
}

/// Returns current cursor position in screen device pixels.
pub fn cursor_pos() -> Option<(i32, i32)> {
    let mut pt = POINT::default();
    // SAFETY: `pt` is a live local `POINT`, and `GetCursorPos` writes only that structure.
    unsafe {
        windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt)
            .ok()
            .map(|_| (pt.x, pt.y))
    }
}
