//! Native Win32 popup context menus for Dock Apps, Dock Settings/Positioning, and Tray Overflow.

use dock_core::config::{DockConfig, DockStyle};
use dock_core::geometry::DockEdge;
use dock_core::magnify::MagnifyStrength;
use dock_core::model::DockApp;
use dock_win::to_wide;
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
    SetTrayIcon { id: String, shown: bool },
    OpenTaskManager,
    OpenSettings,
    QuitAndRestore,
}

struct PopupMenu(HMENU);

impl PopupMenu {
    fn new() -> Option<Self> {
        // SAFETY: The call takes no arguments. The result owns the new menu until `drop`.
        unsafe { CreatePopupMenu().ok().map(Self) }
    }

    fn add_submenu(&self, label: &str) -> Option<HMENU> {
        // SAFETY: The call takes no arguments. `append_str` makes the new menu a submenu of this
        // menu, which then owns it.
        let submenu = unsafe { CreatePopupMenu().ok()? };
        append_str(self.0, MF_POPUP, submenu.0 as usize, label);
        Some(submenu)
    }
}

impl Drop for PopupMenu {
    fn drop(&mut self) {
        // SAFETY: Only `new` makes this object, and it owns the menu, so the menu and its submenus
        // are destroyed once.
        unsafe {
            let _ = DestroyMenu(self.0);
        }
    }
}

fn append_str(
    menu: HMENU,
    flags: windows::Win32::UI::WindowsAndMessaging::MENU_ITEM_FLAGS,
    id: usize,
    label: &str,
) {
    let wide = to_wide(label);
    // SAFETY: `wide` is NUL-terminated and outlives the call, and Windows copies the text into the
    // menu. All callers pass `MF_STRING` or `MF_POPUP` flags, so the pointer is read as a string.
    unsafe {
        let _ = AppendMenuW(menu, flags, id, PCWSTR(wide.as_ptr()));
    }
}

fn append_sep(menu: HMENU) {
    // SAFETY: A separator has no text, so Windows ignores the null string pointer. `menu` is passed
    // by value.
    unsafe {
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
    }
}

fn track_menu(hwnd: HWND, menu: PopupMenu, screen_x: i32, screen_y: i32) -> u32 {
    // SAFETY: This function owns `menu`, so it is destroyed only after `TrackPopupMenuEx` returned.
    // The `None` parameter is optional.
    unsafe {
        let _ = SetForegroundWindow(hwnd);
        let cmd = TrackPopupMenuEx(
            menu.0,
            (TPM_RETURNCMD | TPM_NONOTIFY | TPM_LEFTALIGN | TPM_RIGHTBUTTON).0,
            screen_x,
            screen_y,
            hwnd,
            None,
        );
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
    let popup = PopupMenu::new()?;
    let menu = popup.0;
    const FIRST_JUMP: usize = 100;
    let jumps = dock_win::jump_list::entries(app);
    let mut group = None;
    for (i, entry) in jumps.iter().enumerate() {
        if group != Some(&entry.group) {
            append_str(menu, MF_STRING | MF_GRAYED, 0, &menu_label(&entry.group));
            group = Some(&entry.group);
        }
        append_str(menu, MF_STRING, FIRST_JUMP + i, &menu_label(&entry.label));
    }
    if !jumps.is_empty() {
        append_sep(menu);
    }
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

    match track_menu(hwnd, popup, screen_x, screen_y) {
        1 => Some(AppMenuAction::OpenOrFocus),
        2 => Some(AppMenuAction::NewInstance),
        3 => Some(AppMenuAction::TogglePin),
        4 => Some(AppMenuAction::MoveEarlier),
        5 => Some(AppMenuAction::MoveLater),
        6 => Some(AppMenuAction::OpenFileLocation),
        7 => Some(AppMenuAction::CloseAll),
        cmd if cmd as usize >= FIRST_JUMP => {
            if let Some(entry) = jumps.get(cmd as usize - FIRST_JUMP)
                && let Err(error) = entry.invoke(hwnd)
            {
                log::warn!("Could not open Jump List entry: {}", error.code());
            }
            None
        }
        _ => None,
    }
}

fn menu_label(text: &str) -> String {
    let mut label: String = text.chars().take(56).collect();
    if label.len() < text.len() {
        label.push('…');
    }
    label.replace(['\t', '\r', '\n'], " ").replace('&', "&&")
}

#[test]
fn jump_labels_are_literal_and_bounded() {
    assert_eq!(menu_label("A&B\tfile"), "A&&B file");
    assert_eq!(menu_label(&"界".repeat(57)), "界".repeat(56) + "…");
}

pub struct TrayMenuItem {
    pub id: String,
    pub label: String,
    pub shown: bool,
}

const FIRST_TRAY_ITEM: usize = 200;

fn append_tray_submenu(popup: &PopupMenu, tray: &[TrayMenuItem]) -> Option<()> {
    if tray.is_empty() {
        return Some(());
    }
    let submenu = popup.add_submenu("Tray Icons")?;
    for (i, item) in tray.iter().enumerate() {
        let mut f = MF_STRING;
        if item.shown {
            f |= MF_CHECKED;
        }
        append_str(submenu, f, FIRST_TRAY_ITEM + i, &menu_label(&item.label));
    }
    Some(())
}

/// Shows the right-click Dock menu (Screen Edge Top/Bottom/Left/Right, Style, Settings, Quit).
pub fn show_dock_menu(
    hwnd: HWND,
    cfg: &DockConfig,
    tray: &[TrayMenuItem],
    screen_x: i32,
    screen_y: i32,
) -> Option<DockMenuAction> {
    let popup = PopupMenu::new()?;
    let menu = popup.0;
    let edge_sub = popup.add_submenu("Position on Screen")?;
    let style_sub = popup.add_submenu("Dock Style")?;
    let mag_sub = popup.add_submenu("Magnification")?;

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

    append_sep(menu);

    let chk = |on: bool| {
        if on {
            MF_STRING | MF_CHECKED
        } else {
            MF_STRING
        }
    };
    append_str(
        menu,
        chk(cfg.hide_windows_taskbar),
        40,
        "Hide Windows Taskbar",
    );
    append_str(menu, chk(cfg.reserve_space), 41, "Reserve Screen Space");
    append_str(menu, chk(cfg.auto_hide), 42, "Auto-Hide Dock");
    append_str(
        menu,
        chk(cfg.hide_on_fullscreen),
        43,
        "Hide in Fullscreen Apps",
    );
    append_str(
        menu,
        chk(cfg.show_tray_and_clock),
        44,
        "Show System Tray && Clock",
    );
    append_tray_submenu(&popup, tray)?;
    append_sep(menu);
    append_str(menu, MF_STRING, 50, "Task Manager");
    append_str(menu, MF_STRING, 51, "Dock Settings...");
    append_sep(menu);
    append_str(menu, MF_STRING, 99, "Restore Windows Taskbar && Quit");

    match track_menu(hwnd, popup, screen_x, screen_y) {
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
        cmd => {
            let item = tray.get((cmd as usize).checked_sub(FIRST_TRAY_ITEM)?)?;
            Some(DockMenuAction::SetTrayIcon {
                id: item.id.clone(),
                shown: !item.shown,
            })
        }
    }
}
