//! Native Win32 popup context menus for Dock Apps, Dock Settings/Positioning, and Tray Overflow.

use dock_core::config::{DockConfig, DockStyle};
use dock_core::geometry::DockEdge;
use dock_core::magnify::MagnifyStrength;
use dock_core::model::DockApp;
use dock_win::to_wide;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, HMENU, MENU_ITEM_FLAGS, MF_CHECKED, MF_GRAYED,
    MF_POPUP, MF_SEPARATOR, MF_STRING, SetForegroundWindow, TPM_LEFTALIGN, TPM_NONOTIFY,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenuEx,
};
use windows::core::PCWSTR;

/// Actions returned from the app context menu.
pub enum AppMenuAction {
    OpenOrFocus,
    NewInstance,
    TogglePin,
    MoveTo(usize),
    OpenFileLocation,
    CloseAll,
}

pub type Flag = fn(&mut DockConfig) -> &mut bool;
pub type Size = fn(&mut DockConfig) -> &mut f32;

/// Actions of the dock background context menu and the settings window.
#[derive(Clone)]
pub enum DockAction {
    SetEdge(DockEdge),
    SetStyle(DockStyle),
    SetMagnify(MagnifyStrength),
    SetFlag(Flag, bool),
    SetSize(Size, f32),
    SetTrayIcon { id: String, shown: bool },
    ReimportPins,
    OpenTaskManager,
    OpenSettings,
    Quit,
}

struct Menu<T> {
    handle: HMENU,
    actions: Vec<T>,
}

impl<T> Menu<T> {
    fn new() -> Option<Self> {
        // SAFETY: The call takes no arguments. The result owns the new menu until `drop`.
        let handle = unsafe { CreatePopupMenu().ok()? };
        let actions = Vec::new();
        Some(Self { handle, actions })
    }

    fn submenu(&self, label: &str) -> Option<HMENU> {
        // SAFETY: The call takes no arguments. `append` makes the new menu a submenu of this menu,
        // which then owns it.
        let submenu = unsafe { CreatePopupMenu().ok()? };
        append(self.handle, MF_POPUP, submenu.0 as usize, label);
        Some(submenu)
    }

    fn add(&mut self, parent: HMENU, label: &str, checked: bool, action: T) {
        self.actions.push(action);
        let flags = if checked { MF_CHECKED } else { MF_STRING };
        append(parent, flags, self.actions.len(), label);
    }

    fn item(&mut self, label: &str, action: T) {
        self.add(self.handle, label, false, action);
    }

    fn heading(&self, text: &str) {
        append(self.handle, MF_GRAYED, 0, &menu_label(text));
    }

    fn separator(&self) {
        append(self.handle, MF_SEPARATOR, 0, "");
    }

    fn track(mut self, hwnd: HWND, (x, y): (i32, i32)) -> Option<T> {
        let flags = TPM_RETURNCMD | TPM_NONOTIFY | TPM_LEFTALIGN | TPM_RIGHTBUTTON;
        // SAFETY: This function owns the menu, so it is destroyed only after `TrackPopupMenuEx`
        // returned. The `None` parameter is optional.
        let id = unsafe {
            let _ = SetForegroundWindow(hwnd);
            TrackPopupMenuEx(self.handle, flags.0, x, y, hwnd, None).0 as usize
        };
        self.actions.drain(..).nth(id.checked_sub(1)?)
    }
}

impl<T> Drop for Menu<T> {
    fn drop(&mut self) {
        // SAFETY: Only `new` makes this object, and it owns the menu, so the menu and its submenus
        // are destroyed once.
        unsafe {
            let _ = DestroyMenu(self.handle);
        }
    }
}

fn append(menu: HMENU, flags: MENU_ITEM_FLAGS, id: usize, label: &str) {
    let wide = to_wide(label);
    // SAFETY: `wide` is NUL-terminated and outlives the call, and Windows copies the text into the
    // menu. No caller passes `MF_BITMAP` or `MF_OWNERDRAW`, so the pointer is read as a string, or
    // ignored for a separator.
    unsafe {
        let _ = AppendMenuW(menu, flags, id, PCWSTR(wide.as_ptr()));
    }
}

enum AppChoice {
    Jump(usize),
    Action(AppMenuAction),
}

/// Shows the right-click context menu for an application icon.
pub fn show_app_menu(
    hwnd: HWND,
    app: &DockApp,
    edge: DockEdge,
    pins: usize,
    at: (i32, i32),
) -> Option<AppMenuAction> {
    use AppChoice::{Action, Jump};
    let mut menu = Menu::new()?;
    let jumps = dock_win::jump_list::entries(app);
    let mut group = None;
    for (i, entry) in jumps.iter().enumerate() {
        if group != Some(&entry.group) {
            menu.heading(&entry.group);
            group = Some(&entry.group);
        }
        menu.item(&menu_label(&entry.label), Jump(i));
    }
    if !jumps.is_empty() {
        menu.separator();
    }
    menu.heading(&app.name);
    menu.separator();

    if app.is_running() {
        menu.item("Show / Focus Window", Action(AppMenuAction::OpenOrFocus));
        if app.launch.is_some() {
            menu.item("Open New Window", Action(AppMenuAction::NewInstance));
        }
    } else {
        menu.item("Open", Action(AppMenuAction::OpenOrFocus));
    }

    menu.separator();
    if let Some(pin) = app.pin_index {
        menu.item("Unpin from Dock", Action(AppMenuAction::TogglePin));
        let (earlier, later) = if edge.is_vertical() {
            ("Move Up", "Move Down")
        } else {
            ("Move Left", "Move Right")
        };
        if pin > 0 {
            menu.item(earlier, Action(AppMenuAction::MoveTo(pin - 1)));
        }
        if pin + 1 < pins {
            menu.item(later, Action(AppMenuAction::MoveTo(pin + 1)));
        }
    } else if app.launch.is_some() {
        menu.item("Keep in Dock (Pin)", Action(AppMenuAction::TogglePin));
    }

    if app.exe.is_some() {
        menu.item(
            "Open File Location",
            Action(AppMenuAction::OpenFileLocation),
        );
    }

    if app.is_running() {
        menu.separator();
        let label = match app.windows.len() {
            1 => "Close Window".to_string(),
            n => format!("Close All {n} Windows"),
        };
        menu.item(&label, Action(AppMenuAction::CloseAll));
    }

    match menu.track(hwnd, at)? {
        Action(action) => Some(action),
        Jump(i) => {
            if let Err(error) = jumps[i].invoke(hwnd) {
                log::warn!("Could not open Jump List entry: {}", error.code());
            }
            None
        }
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

/// Shows the right-click Dock menu (Screen Edge Top/Bottom/Left/Right, Style, Settings, Quit).
pub fn show_dock_menu(
    hwnd: HWND,
    mut config: DockConfig,
    tray: Vec<TrayMenuItem>,
    at: (i32, i32),
) -> Option<DockAction> {
    let mut menu = Menu::new()?;
    let edges = menu.submenu("Position on Screen")?;
    for edge in [
        DockEdge::Top,
        DockEdge::Bottom,
        DockEdge::Left,
        DockEdge::Right,
    ] {
        let checked = config.edge == edge;
        menu.add(edges, edge.label(), checked, DockAction::SetEdge(edge));
    }
    let styles = menu.submenu("Dock Style")?;
    for style in [DockStyle::Unified, DockStyle::Islands] {
        let checked = config.style == style;
        menu.add(styles, style.label(), checked, DockAction::SetStyle(style));
    }
    let strengths = menu.submenu("Magnification")?;
    for strength in [
        MagnifyStrength::Off,
        MagnifyStrength::Subtle,
        MagnifyStrength::Full,
    ] {
        let checked = config.magnification == strength;
        let action = DockAction::SetMagnify(strength);
        menu.add(strengths, strength.label(), checked, action);
    }

    menu.separator();
    let flags: [(&str, Flag); 5] = [
        ("Hide Windows Taskbar", |c| &mut c.hide_windows_taskbar),
        ("Reserve Screen Space", |c| &mut c.reserve_space),
        ("Auto-Hide Dock", |c| &mut c.auto_hide),
        ("Hide in Fullscreen Apps", |c| &mut c.hide_on_fullscreen),
        ("Show System Tray && Clock", |c| &mut c.show_tray_and_clock),
    ];
    for (label, flag) in flags {
        let on = *flag(&mut config);
        menu.add(menu.handle, label, on, DockAction::SetFlag(flag, !on));
    }
    if !tray.is_empty() {
        let icons = menu.submenu("Tray Icons")?;
        for TrayMenuItem { id, label, shown } in tray {
            let action = DockAction::SetTrayIcon { id, shown: !shown };
            menu.add(icons, &menu_label(&label), shown, action);
        }
    }

    menu.separator();
    menu.item("Task Manager", DockAction::OpenTaskManager);
    menu.item("Dock Settings...", DockAction::OpenSettings);
    menu.separator();
    menu.item("Restore Windows Taskbar && Quit", DockAction::Quit);
    menu.track(hwnd, at)
}
