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
    band: Option<(Rect, DockEdge, i32)>,
}

impl AppBarBand {
    pub fn new(owner: HWND) -> Self {
        Self { owner, band: None }
    }

    fn data(&self) -> APPBARDATA {
        APPBARDATA {
            cbSize: size_of::<APPBARDATA>() as u32,
            hWnd: self.owner,
            uCallbackMessage: WM_APPBAR_NOTIFY,
            ..Default::default()
        }
    }

    /// Registers or updates the AppBar reservation along `edge` of `monitor` with `thickness` device px.
    /// If `reserve` is false, removes any active reservation.
    pub fn apply(&mut self, reserve: bool, monitor: Rect, edge: DockEdge, thickness: i32) {
        if !reserve {
            self.remove();
            return;
        }
        let band = Some((monitor, edge, thickness));
        if self.band == band {
            return;
        }

        let mut abd = self.data();
        // SAFETY: `abd` is a live local with its true `cbSize`. `self.owner` is the window that
        // gets the `WM_APPBAR_NOTIFY` messages, and that message carries no pointers.
        if self.band.is_none() && unsafe { SHAppBarMessage(ABM_NEW, &mut abd) } == 0 {
            log::warn!("SHAppBarMessage(ABM_NEW) returned 0");
            return;
        }

        let limit = |rc: &mut RECT| match edge {
            DockEdge::Top => rc.bottom = rc.top + thickness,
            DockEdge::Bottom => rc.top = rc.bottom - thickness,
            DockEdge::Left => rc.right = rc.left + thickness,
            DockEdge::Right => rc.left = rc.right - thickness,
        };
        abd.uEdge = edge.appbar_edge();
        abd.rc = RECT {
            left: monitor.left,
            top: monitor.top,
            right: monitor.right,
            bottom: monitor.bottom,
        };
        limit(&mut abd.rc);
        // SAFETY: Both calls use the local `abd`, which has its true `cbSize` and is borrowed only
        // for each call. Windows writes the position only into `abd.rc`.
        unsafe {
            SHAppBarMessage(ABM_QUERYPOS, &mut abd);
            // Adjust thickness cleanly after Explorer suggests available edge position.
            limit(&mut abd.rc);
            SHAppBarMessage(ABM_SETPOS, &mut abd);
        }
        self.band = band;
    }

    pub fn remove(&mut self) {
        if self.band.take().is_some() {
            // SAFETY: The argument is a live temporary with its true `cbSize`. `ABM_REMOVE` needs
            // only `hWnd`, which `apply` registered earlier, and Windows checks it.
            unsafe {
                SHAppBarMessage(ABM_REMOVE, &mut self.data());
            }
        }
    }
}

impl Drop for AppBarBand {
    fn drop(&mut self) {
        self.remove();
    }
}
