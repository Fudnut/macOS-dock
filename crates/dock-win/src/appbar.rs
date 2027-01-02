//! Native Win32 AppBar (`SHAppBarMessage`) supporting all 4 edges (Top, Bottom, Left, Right).
//!
//! Reserves a clean screen-edge band with Windows so maximized windows stop neatly at the dock
//! without overlapping it. Removes the band automatically when dropped, hidden, or in auto-hide mode.

use dock_core::geometry::{DockEdge, Rect};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::Shell::{
    ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, APPBARDATA, SHAppBarMessage,
};
use windows::Win32::UI::WindowsAndMessaging::WM_USER;

pub const WM_APPBAR_NOTIFY: u32 = WM_USER + 0x51;

#[derive(Debug)]
pub struct AppBarBand {
    owner: HWND,
    registered: bool,
    current_edge: DockEdge,
    current_thickness: i32,
    current_monitor: Rect,
}

impl AppBarBand {
    pub fn new(owner: HWND) -> Self {
        Self {
            owner,
            registered: false,
            current_edge: DockEdge::Bottom,
            current_thickness: 0,
            current_monitor: Rect::default(),
        }
    }

    pub fn is_registered(&self) -> bool {
        self.registered
    }

    /// Registers or updates the AppBar reservation along `edge` of `monitor` with `thickness` device px.
    /// If `reserve` is false, removes any active reservation.
    pub fn apply(&mut self, reserve: bool, monitor: Rect, edge: DockEdge, thickness: i32) {
        if !reserve || thickness <= 0 {
            self.remove();
            return;
        }
        if self.registered
            && self.current_edge == edge
            && self.current_thickness == thickness
            && self.current_monitor == monitor
        {
            return;
        }

        if !self.registered {
            let mut abd = APPBARDATA {
                cbSize: size_of::<APPBARDATA>() as u32,
                hWnd: self.owner,
                uCallbackMessage: WM_APPBAR_NOTIFY,
                ..Default::default()
            };
            // SAFETY: `abd` is a live local with its true `cbSize`. `self.owner` is the window that
            // gets the `WM_APPBAR_NOTIFY` messages, and that message carries no pointers.
            let ok = unsafe { SHAppBarMessage(ABM_NEW, &mut abd) };
            if ok == 0 {
                log::warn!("SHAppBarMessage(ABM_NEW) returned 0");
                return;
            }
            self.registered = true;
        }

        let rc = match edge {
            DockEdge::Top => RECT {
                left: monitor.left,
                top: monitor.top,
                right: monitor.right,
                bottom: monitor.top + thickness,
            },
            DockEdge::Bottom => RECT {
                left: monitor.left,
                top: monitor.bottom - thickness,
                right: monitor.right,
                bottom: monitor.bottom,
            },
            DockEdge::Left => RECT {
                left: monitor.left,
                top: monitor.top,
                right: monitor.left + thickness,
                bottom: monitor.bottom,
            },
            DockEdge::Right => RECT {
                left: monitor.right - thickness,
                top: monitor.top,
                right: monitor.right,
                bottom: monitor.bottom,
            },
        };

        let mut abd = APPBARDATA {
            cbSize: size_of::<APPBARDATA>() as u32,
            hWnd: self.owner,
            uEdge: edge.appbar_edge(),
            rc,
            ..Default::default()
        };

        // SAFETY: Both calls use the local `abd`, which has its true `cbSize` and is borrowed only
        // for each call. Windows writes the position only into `abd.rc`.
        unsafe {
            SHAppBarMessage(ABM_QUERYPOS, &mut abd);
            // Adjust thickness cleanly after Explorer suggests available edge position.
            match edge {
                DockEdge::Top => abd.rc.bottom = abd.rc.top + thickness,
                DockEdge::Bottom => abd.rc.top = abd.rc.bottom - thickness,
                DockEdge::Left => abd.rc.right = abd.rc.left + thickness,
                DockEdge::Right => abd.rc.left = abd.rc.right - thickness,
            }
            SHAppBarMessage(ABM_SETPOS, &mut abd);
        }

        self.current_edge = edge;
        self.current_thickness = thickness;
        self.current_monitor = monitor;
    }

    pub fn remove(&mut self) {
        if !self.registered {
            return;
        }
        let mut abd = APPBARDATA {
            cbSize: size_of::<APPBARDATA>() as u32,
            hWnd: self.owner,
            ..Default::default()
        };
        // SAFETY: `abd` is a live local with its true `cbSize`. `ABM_REMOVE` needs only `hWnd`,
        // which `apply` registered earlier, and Windows checks it.
        unsafe {
            SHAppBarMessage(ABM_REMOVE, &mut abd);
        }
        self.registered = false;
        self.current_thickness = 0;
    }
}

impl Drop for AppBarBand {
    fn drop(&mut self) {
        self.remove();
    }
}
