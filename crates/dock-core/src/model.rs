//! Pure dock roster model: merging pinned apps, running windows, places, click decisions, and drag reordering.

use std::path::PathBuf;

use crate::config::{PinnedEntry, PinnedKind};
use crate::magnify::SlotKind;

/// How to launch an application.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LaunchTarget {
    Link(PathBuf),
    Exe { path: PathBuf, args: String },
    Packaged(String),
}

/// Where to extract an icon bitmap from.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum IconSource {
    File(PathBuf),
    Resource { file: PathBuf, index: i32 },
    Packaged(String),
    Shell(String),
    Window(isize),
}

/// A live top-level desktop window discovered on Windows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningWindow {
    pub hwnd: isize,
    pub title: String,
    pub exe: Option<String>,
    pub aumid: Option<String>,
    pub minimized: bool,
}

/// Special system shortcuts shown after the separator.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Place {
    Downloads,
    RecycleBin,
}

impl Place {
    pub const fn name(self) -> &'static str {
        match self {
            Place::Downloads => "Downloads",
            Place::RecycleBin => "Recycle Bin",
        }
    }
}

/// An application shown on the dock (pinned, running, or both).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DockApp {
    /// Stable identity key for caching & animations.
    pub id: String,
    pub name: String,
    pub pinned: bool,
    pub pin_index: Option<usize>,
    pub launch: Option<LaunchTarget>,
    pub icon: IconSource,
    pub fallback_icon: Option<IconSource>,
    pub windows: Vec<RunningWindow>,
    pub is_foreground: bool,
    pub exe: Option<String>,
    pub aumid: Option<String>,
}

impl DockApp {
    pub fn is_running(&self) -> bool {
        !self.windows.is_empty()
    }
}

/// One visual item in the middle dock strip.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DockItem {
    App(Box<DockApp>),
    Separator,
    Place(Place),
}

impl DockItem {
    pub fn slot_kind(&self) -> SlotKind {
        match self {
            DockItem::Separator => SlotKind::Separator,
            DockItem::App(_) | DockItem::Place(_) => SlotKind::Icon,
        }
    }

    pub fn label(&self) -> &str {
        match self {
            DockItem::App(a) => &a.name,
            DockItem::Separator => "",
            DockItem::Place(p) => p.name(),
        }
    }
}

fn norm_exe(path: &str) -> String {
    path.trim().to_ascii_lowercase()
}

fn pretty_exe_name(path: &str) -> String {
    let p = PathBuf::from(path);
    let stem = p
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "App".into());
    let mut chars = stem.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => stem,
    }
}

impl PinnedEntry {
    pub fn launch_target(&self) -> LaunchTarget {
        match &self.kind {
            PinnedKind::Link { path } => LaunchTarget::Link(PathBuf::from(path)),
            PinnedKind::Exe { path, args } => LaunchTarget::Exe {
                path: PathBuf::from(path),
                args: args.clone(),
            },
            PinnedKind::Packaged { aumid } => LaunchTarget::Packaged(aumid.clone()),
        }
    }

    pub fn icon_source(&self) -> IconSource {
        if let Some(ic) = &self.icon_path
            && !ic.is_empty()
        {
            return IconSource::Resource {
                file: PathBuf::from(ic),
                index: self.icon_index,
            };
        }
        match &self.kind {
            PinnedKind::Link { path } => {
                if let Some(exe) = &self.exe {
                    IconSource::File(PathBuf::from(exe))
                } else {
                    IconSource::File(PathBuf::from(path))
                }
            }
            PinnedKind::Exe { path, .. } => IconSource::File(PathBuf::from(path)),
            PinnedKind::Packaged { aumid } => IconSource::Packaged(aumid.clone()),
        }
    }

    pub fn matches_window(&self, win: &RunningWindow) -> bool {
        let pin_id = self.aumid.as_deref().or(match &self.kind {
            PinnedKind::Packaged { aumid } => Some(aumid.as_str()),
            _ => None,
        });
        if let (Some(pa), Some(wa)) = (pin_id, &win.aumid) {
            return !pa.is_empty() && pa.eq_ignore_ascii_case(wa);
        }
        let path = match &self.kind {
            PinnedKind::Exe { path, .. } => Some(path),
            _ => self.exe.as_ref(),
        };
        matches!((path, &win.exe), (Some(pe), Some(we))
            if !pe.is_empty() && pe.eq_ignore_ascii_case(we))
    }
}

fn unpinned_app(win: &RunningWindow, id: String, is_foreground: bool) -> DockApp {
    let name = win
        .exe
        .as_deref()
        .map(pretty_exe_name)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("applicationframehost"))
        .unwrap_or_else(|| {
            if win.title.is_empty() {
                "Window".into()
            } else {
                win.title.clone()
            }
        });
    let (launch, icon, fallback) = if let Some(a) = &win.aumid {
        (
            Some(LaunchTarget::Packaged(a.clone())),
            IconSource::Packaged(a.clone()),
            Some(IconSource::Window(win.hwnd)),
        )
    } else if let Some(e) = &win.exe {
        (
            Some(LaunchTarget::Exe {
                path: PathBuf::from(e),
                args: String::new(),
            }),
            IconSource::File(PathBuf::from(e)),
            Some(IconSource::Window(win.hwnd)),
        )
    } else {
        (None, IconSource::Window(win.hwnd), None)
    };

    DockApp {
        id,
        name,
        pinned: false,
        pin_index: None,
        launch,
        icon,
        fallback_icon: fallback,
        windows: vec![win.clone()],
        is_foreground,
        exe: win.exe.clone(),
        aumid: win.aumid.clone(),
    }
}

/// Merges pinned entries with live running windows and optional places (Downloads / Recycle Bin).
pub fn merge_items(
    pins: &[PinnedEntry],
    windows: &[RunningWindow],
    foreground_hwnd: isize,
    show_places: bool,
) -> Vec<DockItem> {
    let mut apps: Vec<DockApp> = pins
        .iter()
        .enumerate()
        .map(|(idx, p)| DockApp {
            id: p.id.clone(),
            name: p.name.clone(),
            pinned: true,
            pin_index: Some(idx),
            launch: Some(p.launch_target()),
            icon: p.icon_source(),
            fallback_icon: match &p.kind {
                PinnedKind::Link { path } => Some(IconSource::File(PathBuf::from(path))),
                _ => None,
            },
            windows: Vec::new(),
            is_foreground: false,
            exe: p.exe.clone(),
            aumid: p.aumid.clone(),
        })
        .collect();

    // Group unmatched running windows by AUMID or normalized exe path.
    let mut unpinned: Vec<DockApp> = Vec::new();
    for win in windows {
        let is_fg = foreground_hwnd != 0 && win.hwnd == foreground_hwnd;
        if let Some(pin_idx) = pins.iter().position(|p| p.matches_window(win)) {
            let app = &mut apps[pin_idx];
            app.windows.push(win.clone());
            if is_fg {
                app.is_foreground = true;
            }
            continue;
        }

        let group_key = if let Some(a) = &win.aumid {
            format!("aumid:{}", a.to_ascii_lowercase())
        } else if let Some(e) = &win.exe {
            format!("exe:{}", norm_exe(e))
        } else {
            format!("hwnd:{}", win.hwnd)
        };

        if let Some(existing) = unpinned.iter_mut().find(|a| a.id == group_key) {
            existing.windows.push(win.clone());
            if is_fg {
                existing.is_foreground = true;
            }
        } else {
            unpinned.push(unpinned_app(win, group_key, is_fg));
        }
    }

    let mut out: Vec<DockItem> = apps
        .into_iter()
        .chain(unpinned)
        .map(|app| DockItem::App(Box::new(app)))
        .collect();

    if show_places {
        if !out.is_empty() {
            out.push(DockItem::Separator);
        }
        out.push(DockItem::Place(Place::Downloads));
        out.push(DockItem::Place(Place::RecycleBin));
    }
    out
}

/// What a left-click or middle-click on a dock app should do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClickDecision {
    Launch(LaunchTarget),
    Focus(isize),
    Minimize(isize),
    CycleFocus(isize),
    None,
}

pub fn decide_left_click(app: &DockApp, foreground_hwnd: isize) -> ClickDecision {
    if app.windows.is_empty() {
        return app
            .launch
            .clone()
            .map_or(ClickDecision::None, ClickDecision::Launch);
    }
    if app.windows.len() == 1 {
        let w = &app.windows[0];
        if w.hwnd == foreground_hwnd && !w.minimized {
            return ClickDecision::Minimize(w.hwnd);
        }
        return ClickDecision::Focus(w.hwnd);
    }
    // Multiple windows: if one is currently foreground, cycle to the next window; else focus the first.
    if let Some(pos) = app.windows.iter().position(|w| w.hwnd == foreground_hwnd) {
        let next = &app.windows[(pos + 1) % app.windows.len()];
        ClickDecision::CycleFocus(next.hwnd)
    } else {
        ClickDecision::Focus(app.windows[0].hwnd)
    }
}

/// Reorders a pinned item from `from` to `to` in-place.
pub fn reorder_pins(pins: &mut Vec<PinnedEntry>, from: usize, to: usize) -> bool {
    if from >= pins.len() || to >= pins.len() || from == to {
        return false;
    }
    let item = pins.remove(from);
    pins.insert(to, item);
    true
}

pub fn move_app_to_pin(pins: &mut Vec<PinnedEntry>, app: &DockApp, to: usize) -> Option<String> {
    if let Some(from) = app.pin_index {
        return reorder_pins(pins, from, to).then(|| app.id.clone());
    }
    let entry = app_to_pinned_entry(app)?;
    let id = entry.id.clone();
    pins.insert(to, entry);
    Some(id)
}

/// Converts a running unpinned `DockApp` into a `PinnedEntry` so the user can pin it to the dock.
pub fn app_to_pinned_entry(app: &DockApp) -> Option<PinnedEntry> {
    let kind = match app.launch.as_ref()? {
        LaunchTarget::Link(p) => PinnedKind::Link {
            path: p.to_string_lossy().into_owned(),
        },
        LaunchTarget::Exe { path, args } => PinnedKind::Exe {
            path: path.to_string_lossy().into_owned(),
            args: args.clone(),
        },
        LaunchTarget::Packaged(aumid) => PinnedKind::Packaged {
            aumid: aumid.clone(),
        },
    };
    let (icon_path, icon_index) = match &app.icon {
        IconSource::Resource { file, index } => (Some(file.to_string_lossy().into_owned()), *index),
        _ => (None, 0),
    };
    Some(PinnedEntry {
        id: format!("pin:{}", app.id),
        name: app.name.clone(),
        kind,
        exe: app.exe.clone(),
        aumid: app.aumid.clone(),
        icon_path,
        icon_index,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pin(name: &str, exe: &str) -> PinnedEntry {
        PinnedEntry {
            id: name.to_lowercase(),
            name: name.into(),
            kind: PinnedKind::Exe {
                path: exe.into(),
                args: String::new(),
            },
            exe: Some(exe.into()),
            aumid: None,
            icon_path: None,
            icon_index: 0,
        }
    }

    #[test]
    fn matches_by_application_id_or_exact_path_only() {
        let mut entry = pin("Editor", r"C:\Stable\Editor.exe");
        let mut window = RunningWindow {
            hwnd: 1,
            title: "Editor".into(),
            exe: Some(r"C:\Beta\Editor.exe".into()),
            aumid: None,
            minimized: false,
        };
        assert!(!entry.matches_window(&window));
        window.exe = entry.exe.clone();
        assert!(entry.matches_window(&window));
        entry.aumid = Some("Editor.Stable".into());
        window.aumid = Some("Editor.Beta".into());
        assert!(!entry.matches_window(&window));

        let explorer = "Microsoft.Windows.Explorer".to_string();
        entry.kind = PinnedKind::Packaged {
            aumid: explorer.clone(),
        };
        entry.aumid = None;
        entry.exe = None;
        window.exe = Some(r"C:\Other\explorer.exe".into());
        window.aumid = None;
        assert!(!entry.matches_window(&window));
        window.exe = Some(r"C:\Windows\explorer.exe".into());
        window.aumid = Some(explorer);
        assert!(entry.matches_window(&window));
    }

    #[test]
    fn merge_matches_running_window_to_pin_and_adds_places() {
        let pins = vec![pin("Code", r"C:\Apps\Code.exe")];
        let wins = vec![
            RunningWindow {
                hwnd: 10,
                title: "main.rs - VS Code".into(),
                exe: Some(r"c:\apps\code.exe".into()),
                aumid: None,
                minimized: false,
            },
            RunningWindow {
                hwnd: 20,
                title: "Notes".into(),
                exe: Some(r"C:\Windows\notepad.exe".into()),
                aumid: None,
                minimized: false,
            },
        ];
        let items = merge_items(&pins, &wins, 10, true);
        assert_eq!(items.len(), 5); // Code, Notepad, Separator, Downloads, RecycleBin
        match &items[0] {
            DockItem::App(a) => {
                assert!(a.pinned && a.is_running() && a.is_foreground);
                assert_eq!(a.windows.len(), 1);
            }
            _ => panic!("expected pinned app"),
        }
        assert!(matches!(items[2], DockItem::Separator));
    }

    #[test]
    fn click_decision_cycles_and_minimizes() {
        let mut app = DockApp {
            id: "a".into(),
            name: "A".into(),
            pinned: true,
            pin_index: Some(0),
            launch: Some(LaunchTarget::Exe {
                path: PathBuf::from("a.exe"),
                args: String::new(),
            }),
            icon: IconSource::File(PathBuf::from("a.exe")),
            fallback_icon: None,
            windows: vec![],
            is_foreground: false,
            exe: None,
            aumid: None,
        };
        assert!(matches!(
            decide_left_click(&app, 0),
            ClickDecision::Launch(_)
        ));
        app.windows.push(RunningWindow {
            hwnd: 5,
            title: "A".into(),
            exe: None,
            aumid: None,
            minimized: false,
        });
        assert_eq!(decide_left_click(&app, 99), ClickDecision::Focus(5));
        assert_eq!(decide_left_click(&app, 5), ClickDecision::Minimize(5));
        app.windows.push(RunningWindow {
            hwnd: 6,
            title: "A2".into(),
            exe: None,
            aumid: None,
            minimized: false,
        });
        assert_eq!(decide_left_click(&app, 5), ClickDecision::CycleFocus(6));
    }

    #[test]
    fn reorder_pins_moves_cleanly() {
        let mut pins = vec![pin("A", "a.exe"), pin("B", "b.exe"), pin("C", "c.exe")];
        assert!(reorder_pins(&mut pins, 0, 2));
        let names: Vec<_> = pins.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["B", "C", "A"]);
    }

    #[test]
    fn move_app_to_pin_pins_an_unpinned_app_then_moves_it() {
        let mut pins = vec![pin("A", "a.exe"), pin("B", "b.exe")];
        let window = RunningWindow {
            hwnd: 1,
            title: "C".into(),
            exe: Some("c.exe".into()),
            aumid: None,
            minimized: false,
        };
        let mut app = unpinned_app(&window, "exe:c.exe".into(), false);
        let id = move_app_to_pin(&mut pins, &app, 1).unwrap();
        assert_eq!(pins[1].id, id);

        app.id = id.clone();
        app.pin_index = Some(1);
        assert_eq!(move_app_to_pin(&mut pins, &app, 0), Some(id.clone()));
        assert_eq!(pins[0].id, id);
        assert_eq!(pins.len(), 3);
    }
}
