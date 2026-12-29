//! Native Win32 popup context menus for Dock Apps, Dock Settings/Positioning, and Tray Overflow.

use dock_core::config::{DockConfig, DockStyle};
use dock_core::geometry::DockEdge;
use dock_core::magnify::MagnifyStrength;
use dock_core::model::DockApp;
use dock_win::to_wide;
use dock_win::tray_host::TrayIconEntry;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, HMENU, MF_CHECKED, MF_DISABLED, MF_GRAYED, MF_POPUP,
    MF_SEPARATOR, MF_STRING, SetForegroundWindow, TPM_LEFTALIGN, TPM_NONOTIFY, TPM_RETURNCMD,
    TPM_RIGHTBUTTON, TrackPopupMenuEx,
};
use windows::core::PCWSTR;

/// Actions returned from the app context menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppMenuAction {
    OpenOrFocus,
    NewInstance,
    TogglePin,
    MoveEarlier,
    MoveLater,
    OpenFileLocation,
    CloseAll,
}

/// Actions returned from the dock background/settings context menu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DockMenuAction {
    SetEdge(DockEdge),
    SetStyle(DockStyle),
    SetMagnify(MagnifyStrength),
    ToggleAutoHide,
    ToggleReserveSpace,
    ToggleHideTaskbar,
    ToggleHideFullscreen,
    ToggleTrayAndClock,
    OpenTaskManager,
    OpenSettings,
    QuitAndRestore,
}

fn append_str(menu: HMENU, flags: windows::Win32::UI::WindowsAndMessaging::MENU_ITEM_FLAGS, id: usize, label: &str) {
    let wide = to_wide(label);
    unsafe {
        let _ = AppendMenuW(menu, flags, id, PCWSTR(wide.as_ptr()));
    }
}

fn append_sep(menu: HMENU) {
    unsafe {
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    }
}

fn track_menu(hwnd: HWND, menu: HMENU, screen_x: i32, screen_y: i32) -> u32 {
    unsafe {
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenuEx(
            menu,
            (TPM_RETURNCMD | TPM_NONOTIFY | TPM_LEFTALIGN | TPM_RIGHTBUTTON).0,
            screen_x,
            screen_y,
            hwnd,
            None,
        );
        let _ = DestroyMenu(menu);
        cmd.0 as u32
    }
}

/// Shows the right-click context menu for an application icon.
pub fn show_app_menu(
    hwnd: HWND,
    app: &DockApp,
    edge: DockEdge,
    can_move_earlier: bool,
    can_move_later: bool,
    screen_x: i32,
    screen_y: i32,
) -> Option<AppMenuAction> {
    let menu = unsafe { CreatePopupMenu().ok()? };
    append_str(menu, MF_STRING | MF_DISABLED | MF_GRAYED, 0, &app.name);
    append_sep(menu);

    if app.is_running() {
        append_str(menu, MF_STRING, 1, "Show / Focus Window");
        if app.launch.is_some() {
            append_str(menu, MF_STRING, 2, "Open New Window");
        }
    } else {
        append_str(menu, MF_STRING, 1, "Open");
    }

    append_sep(menu);
    if app.pinned {
        append_str(menu, MF_STRING, 3, "Unpin from Dock");
        let (prev_lbl, next_lbl) = if edge.is_vertical() {
            ("Move Up", "Move Down")
        } else {
            ("Move Left", "Move Right")
        };
        if can_move_earlier {
            append_str(menu, MF_STRING, 4, prev_lbl);
        }
        if can_move_later {
            append_str(menu, MF_STRING, 5, next_lbl);
        }
    } else if app.launch.is_some() {
        append_str(menu, MF_STRING, 3, "Keep in Dock (Pin)");
    }

    if app.exe.is_some() {
        append_str(menu, MF_STRING, 6, "Open File Location");
    }

    if app.is_running() {
        append_sep(menu);
        let close_lbl = if app.windows.len() > 1 {
            format!("Close All {} Windows", app.windows.len())
        } else {
            "Close Window".into()
        };
        append_str(menu, MF_STRING, 7, &close_lbl);
    }

    match track_menu(hwnd, menu, screen_x, screen_y) {
        1 => Some(AppMenuAction::OpenOrFocus),
        2 => Some(AppMenuAction::NewInstance),
        3 => Some(AppMenuAction::TogglePin),
        4 => Some(AppMenuAction::MoveEarlier),
        5 => Some(AppMenuAction::MoveLater),
        6 => Some(AppMenuAction::OpenFileLocation),
        7 => Some(AppMenuAction::CloseAll),
        _ => None,
    }
}

/// Shows the right-click Dock menu (Screen Edge Top/Bottom/Left/Right, Style, Settings, Quit).
pub fn show_dock_menu(
    hwnd: HWND,
    cfg: &DockConfig,
    screen_x: i32,
    screen_y: i32,
) -> Option<DockMenuAction> {
    let menu = unsafe { CreatePopupMenu().ok()? };
    let edge_sub = unsafe { CreatePopupMenu().ok()? };
    let style_sub = unsafe { CreatePopupMenu().ok()? };
    let mag_sub = unsafe { CreatePopupMenu().ok()? };

    for (id, edge) in [
        (10, DockEdge::Top),
        (11, DockEdge::Bottom),
        (12, DockEdge::Left),
        (13, DockEdge::Right),
    ] {
        let mut f = MF_STRING;
        if cfg.edge == edge {
            f |= MF_CHECKED;
        }
        append_str(edge_sub, f, id, edge.label());
    }

    for (id, style) in [(20, DockStyle::Unified), (21, DockStyle::Islands)] {
        let mut f = MF_STRING;
        if cfg.style == style {
            f |= MF_CHECKED;
        }
        append_str(style_sub, f, id, style.label());
    }

    for (id, mag) in [
        (30, MagnifyStrength::Off),
        (31, MagnifyStrength::Subtle),
        (32, MagnifyStrength::Full),
    ] {
        let mut f = MF_STRING;
        if cfg.magnification == mag {
            f |= MF_CHECKED;
        }
        append_str(mag_sub, f, id, mag.label());
    }

    append_str(menu, MF_POPUP, edge_sub.0 as usize, "Position on Screen");
    append_str(menu, MF_POPUP, style_sub.0 as usize, "Dock Style");
    append_str(menu, MF_POPUP, mag_sub.0 as usize, "Magnification");
    append_sep(menu);

    let chk = |on: bool| if on { MF_STRING | MF_CHECKED } else { MF_STRING };
    append_str(menu, chk(cfg.hide_windows_taskbar), 40, "Hide Windows Taskbar");
    append_str(menu, chk(cfg.reserve_space), 41, "Reserve Screen Space");
    append_str(menu, chk(cfg.auto_hide), 42, "Auto-Hide Dock");
    append_str(menu, chk(cfg.hide_on_fullscreen), 43, "Hide in Fullscreen Apps");
    append_str(menu, chk(cfg.show_tray_and_clock), 44, "Show System Tray && Clock");
    append_sep(menu);
    append_str(menu, MF_STRING, 50, "Task Manager");
    append_str(menu, MF_STRING, 51, "Dock Settings...");
    append_sep(menu);
    append_str(menu, MF_STRING, 99, "Restore Windows Taskbar && Quit");

    match track_menu(hwnd, menu, screen_x, screen_y) {
        10 => Some(DockMenuAction::SetEdge(DockEdge::Top)),
        11 => Some(DockMenuAction::SetEdge(DockEdge::Bottom)),
        12 => Some(DockMenuAction::SetEdge(DockEdge::Left)),
        13 => Some(DockMenuAction::SetEdge(DockEdge::Right)),
        20 => Some(DockMenuAction::SetStyle(DockStyle::Unified)),
        21 => Some(DockMenuAction::SetStyle(DockStyle::Islands)),
        30 => Some(DockMenuAction::SetMagnify(MagnifyStrength::Off)),
        31 => Some(DockMenuAction::SetMagnify(MagnifyStrength::Subtle)),
        32 => Some(DockMenuAction::SetMagnify(MagnifyStrength::Full)),
        40 => Some(DockMenuAction::ToggleHideTaskbar),
        41 => Some(DockMenuAction::ToggleReserveSpace),
        42 => Some(DockMenuAction::ToggleAutoHide),
        43 => Some(DockMenuAction::ToggleHideFullscreen),
        44 => Some(DockMenuAction::ToggleTrayAndClock),
        50 => Some(DockMenuAction::OpenTaskManager),
        51 => Some(DockMenuAction::OpenSettings),
        99 => Some(DockMenuAction::QuitAndRestore),
        _ => None,
    }
}

/// Shows the tray overflow menu listing extra background tray icons that didn't fit on the strip.
/// Returns `(entry_index, is_right_click)` if the user selects an action.
pub fn show_tray_overflow_menu(
    hwnd: HWND,
    overflow: &[TrayIconEntry],
    screen_x: i32,
    screen_y: i32,
) -> Option<(usize, bool)> {
    if overflow.is_empty() {
        return None;
    }
    let menu = unsafe { CreatePopupMenu().ok()? };
    append_str(menu, MF_STRING | MF_DISABLED | MF_GRAYED, 0, "Hidden Tray Icons");
    append_sep(menu);

    for (i, icon) in overflow.iter().enumerate() {
        let name = if icon.tip.trim().is_empty() {
            format!("Tray App #{}", i + 1)
        } else {
            icon.tip.lines().next().unwrap_or("Tray App").to_string()
        };
        let sub = unsafe { CreatePopupMenu().ok()? };
        append_str(sub, MF_STRING, 1000 + i * 2, "Open (Left Click)");
        append_str(sub, MF_STRING, 1000 + i * 2 + 1, "Context Menu (Right Click)");
        append_str(menu, MF_POPUP, sub.0 as usize, &name);
    }

    let cmd = track_menu(hwnd, menu, screen_x, screen_y) as usize;
    if cmd >= 1000 {
        let idx = (cmd - 1000) / 2;
        let right = (cmd - 1000) % 2 == 1;
        if idx < overflow.len() {
            return Some((idx, right));
        }
    }
    None
}
