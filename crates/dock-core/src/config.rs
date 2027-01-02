//! Persistent TOML configuration for macOS-dock.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::geometry::DockEdge;
use crate::magnify::MagnifyStrength;

const MAX_VISIBLE_TRAY_ICONS: usize = 6;

/// Visual layout style of the dock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DockStyle {
    /// Single continuous macOS-style floating glass pill containing everything.
    #[default]
    Unified,
    /// Three floating glass islands: Left (Start/Search), Middle (Apps/Places), Right (Tray/Status/Clock).
    Islands,
}

impl DockStyle {
    pub const fn label(self) -> &'static str {
        match self {
            DockStyle::Unified => "Unified Pill (macOS)",
            DockStyle::Islands => "3 Floating Islands",
        }
    }
}

/// Persisted custom pin entry managed by the dock itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedEntry {
    pub id: String,
    pub name: String,
    pub kind: PinnedKind,
    #[serde(default)]
    pub exe: Option<String>,
    #[serde(default)]
    pub aumid: Option<String>,
    #[serde(default)]
    pub icon_path: Option<String>,
    #[serde(default)]
    pub icon_index: i32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PinnedKind {
    Link {
        path: String,
    },
    Exe {
        path: String,
        #[serde(default)]
        args: String,
    },
    Packaged {
        aumid: String,
    },
}

/// Complete user configuration saved as `config.toml`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DockConfig {
    /// Which screen edge the dock is anchored to (`bottom`, `top`, `left`, `right`).
    pub edge: DockEdge,
    /// Single macOS glass pill (`unified`) or three floating islands (`islands`).
    pub style: DockStyle,
    /// Base icon size at rest in logical px (32..=72).
    pub icon_size: f32,
    /// Icon magnification strength on hover.
    pub magnification: MagnifyStrength,
    /// Distance of the dock pill from the screen edge in logical px (0..=16).
    pub edge_gap: f32,
    /// Corner radius of the glass pill in logical px (8..=28).
    pub corner_radius: f32,
    /// Subtle living glass shimmer animation on the dock surface.
    pub shimmer: bool,
    /// Reserve screen space via Win32 AppBar so maximized windows do not cover the dock.
    pub reserve_space: bool,
    /// Automatically slide the dock off-screen when the cursor leaves and reveal on edge touch.
    pub auto_hide: bool,
    /// Automatically hide the dock when a fullscreen application or game is active.
    pub hide_on_fullscreen: bool,
    /// Hide the native Windows 11 taskbar while macOS-dock is running (protected by watchdog guard).
    pub hide_windows_taskbar: bool,
    /// Show Start & Search controls on the dock.
    pub show_start_search: bool,
    /// Show live system tray icons, volume/network indicators, and clock/date.
    pub show_tray_and_clock: bool,
    /// Show Recycle Bin and Downloads shortcuts after a separator.
    pub show_places: bool,
    /// Show live DWM thumbnail window previews when hovering running apps.
    pub show_hover_previews: bool,
    /// Use 24-hour clock format (if false, uses 12-hour AM/PM).
    pub clock_24h: bool,
    /// Launch macOS-dock automatically when signing into Windows.
    pub start_with_windows: bool,
    /// Whether initial pins have already been imported from the Windows taskbar.
    pub pins_imported: bool,
    /// User-ordered list of pinned apps.
    pub pinned_apps: Vec<PinnedEntry>,
    pub tray_icons: BTreeMap<String, bool>,
}

impl Default for DockConfig {
    fn default() -> Self {
        Self {
            edge: DockEdge::Bottom,
            style: DockStyle::Unified,
            icon_size: 46.0,
            magnification: MagnifyStrength::Full,
            edge_gap: 6.0,
            corner_radius: 18.0,
            shimmer: true,
            reserve_space: true,
            auto_hide: false,
            hide_on_fullscreen: true,
            hide_windows_taskbar: true,
            show_start_search: true,
            show_tray_and_clock: true,
            show_places: true,
            show_hover_previews: true,
            clock_24h: false,
            start_with_windows: false,
            pins_imported: false,
            pinned_apps: Vec::new(),
            tray_icons: BTreeMap::new(),
        }
    }
}

impl DockConfig {
    /// Clamp numeric settings to safe visual ranges.
    pub fn sanitize(&mut self) {
        self.icon_size = self.icon_size.clamp(32.0, 72.0);
        self.edge_gap = self.edge_gap.clamp(0.0, 16.0);
        self.corner_radius = self.corner_radius.clamp(8.0, 28.0);
    }

    pub fn shows_tray_icon(&self, id: &str, index: usize) -> bool {
        self.tray_icons
            .get(id)
            .copied()
            .unwrap_or(index < MAX_VISIBLE_TRAY_ICONS)
    }

    pub fn choose_tray_icon(&mut self, present: &[&str], id: &str, shown: bool) {
        let mut current = BTreeMap::new();
        for (i, p) in present.iter().enumerate().filter(|(_, p)| !p.is_empty()) {
            *current.entry(p.to_string()).or_insert(false) |= self.shows_tray_icon(p, i);
        }
        self.tray_icons.extend(current);
        self.tray_icons.insert(id.to_string(), shown);
    }

    /// Returns the configuration directory (`%APPDATA%\macOS-dock` or `MACOS_DOCK_CONFIG_DIR`).
    pub fn config_dir() -> PathBuf {
        if let Some(dir) = std::env::var_os("MACOS_DOCK_CONFIG_DIR")
            && !dir.is_empty()
        {
            return PathBuf::from(dir);
        }
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join("macOS-dock")
    }

    pub fn config_path_in(dir: &Path) -> PathBuf {
        dir.join("config.toml")
    }

    pub fn load_from(dir: &Path) -> Result<Self, String> {
        let path = Self::config_path_in(dir);
        let raw = match std::fs::read_to_string(&path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(format!("Cannot read {} ({e})", path.display())),
        };
        let mut cfg: Self =
            toml::from_str(&raw).map_err(|_| format!("Invalid settings in {}", path.display()))?;
        if !cfg.icon_size.is_finite() || !cfg.edge_gap.is_finite() || !cfg.corner_radius.is_finite()
        {
            return Err(format!("Invalid dimensions in {}", path.display()));
        }
        cfg.sanitize();
        Ok(cfg)
    }

    pub fn load() -> Result<Self, String> {
        Self::load_from(&Self::config_dir())
    }

    pub fn save_to(&self, dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("create config dir: {e}"))?;
        let mut clean = self.clone();
        clean.sanitize();
        let text = toml::to_string_pretty(&clean).map_err(|e| format!("serialize config: {e}"))?;
        let path = Self::config_path_in(dir);
        let tmp = dir.join("config.toml.tmp");
        std::fs::write(&tmp, text).map_err(|e| format!("write temp config: {e}"))?;
        std::fs::rename(&tmp, &path).map_err(|e| format!("replace config: {e}"))
    }

    pub fn save(&self) -> Result<(), String> {
        self.save_to(&Self::config_dir())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_config_toml() {
        let dir = std::env::temp_dir().join(format!("macos-dock-cfg-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut cfg = DockConfig {
            edge: DockEdge::Top,
            style: DockStyle::Islands,
            icon_size: 52.0,
            auto_hide: true,
            hide_windows_taskbar: true,
            ..Default::default()
        };
        cfg.pinned_apps.push(PinnedEntry {
            id: "notepad".into(),
            name: "Notepad".into(),
            kind: PinnedKind::Exe {
                path: r"C:\Windows\System32\notepad.exe".into(),
                args: String::new(),
            },
            exe: Some(r"c:\windows\system32\notepad.exe".into()),
            aumid: None,
            icon_path: None,
            icon_index: 0,
        });
        cfg.choose_tray_icon(&["a.exe"], "a.exe", false);
        cfg.save_to(&dir).expect("save config");
        let loaded = DockConfig::load_from(&dir).expect("load config");
        assert_eq!(loaded, cfg);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tray_choice_keeps_the_other_icons_in_place() {
        let mut cfg = DockConfig::default();
        assert!(cfg.shows_tray_icon("f", 5));
        assert!(!cfg.shows_tray_icon("g", 6));
        cfg.choose_tray_icon(
            &["a", "b", "c", "d", "e", "f", "g", "h", "a", ""],
            "g",
            true,
        );
        assert!(cfg.shows_tray_icon("g", 6));
        assert!(cfg.shows_tray_icon("a", 7));
        assert!(!cfg.shows_tray_icon("h", 0));
        assert_eq!(cfg.tray_icons.get("a"), Some(&true));
        assert!(!cfg.tray_icons.contains_key(""));
    }

    #[test]
    fn only_missing_config_uses_defaults() {
        let dir = std::env::temp_dir().join(format!("dock-invalid-config-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let path = DockConfig::config_path_in(&dir);
        assert_eq!(DockConfig::load_from(&dir).unwrap(), DockConfig::default());
        std::fs::create_dir(&path).unwrap();
        assert!(DockConfig::load_from(&dir).is_err());
        std::fs::remove_dir(&path).unwrap();
        for raw in ["pinned_apps = [", "icon_size = nan"] {
            std::fs::write(&path, raw).unwrap();
            assert!(DockConfig::load_from(&dir).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), raw);
        }
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn sanitize_clamps_out_of_range_values() {
        let mut cfg = DockConfig {
            icon_size: 999.0,
            edge_gap: -10.0,
            corner_radius: 100.0,
            ..Default::default()
        };
        cfg.sanitize();
        assert_eq!(cfg.icon_size, 72.0);
        assert_eq!(cfg.edge_gap, 0.0);
        assert_eq!(cfg.corner_radius, 28.0);
    }
}
