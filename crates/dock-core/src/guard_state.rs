//! Shared crash-recovery state written to `shell-state.json` BEFORE hiding Windows 11 taskbars.
//!
//! Both `macos-dock.exe` and `macos-dock-guard.exe` read and write this exact format so the
//! watchdog guard can unconditionally restore Explorer's taskbar if the dock crashes or is killed.

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

pub const STATE_FILE_NAME: &str = "shell-state.json";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HiddenWindowRecord {
    pub handle: isize,
    pub class: String,
    pub pid: u32,
    /// Process creation timestamp (Win32 FILETIME as u64) to guard against PID reuse.
    pub process_start_time: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellStateFile {
    pub version: u32,
    pub host_pid: u32,
    pub pending_restore: bool,
    /// User's original Explorer taskbar auto-hide flag prior to macOS-dock enabling auto-hide.
    pub original_autohide: Option<bool>,
    /// User's original Windows 11 `SearchboxTaskbarMode` DWORD when switched from taskbar search box (`>= 2`) to flyout search box (`1`).
    #[serde(default)]
    pub original_searchbox_mode: Option<u32>,
    pub hidden_windows: Vec<HiddenWindowRecord>,
}

impl ShellStateFile {
    pub const CURRENT_VERSION: u32 = 1;

    pub fn path_in(dir: &Path) -> PathBuf {
        dir.join(STATE_FILE_NAME)
    }

    pub fn load_from(dir: &Path) -> Option<Self> {
        let text = std::fs::read_to_string(Self::path_in(dir)).ok()?;
        serde_json::from_str(&text).ok()
    }

    pub fn save_to(&self, dir: &Path) -> Result<(), String> {
        std::fs::create_dir_all(dir).map_err(|e| format!("create state dir: {e}"))?;
        let text =
            serde_json::to_string_pretty(self).map_err(|e| format!("serialize state: {e}"))?;
        let path = Self::path_in(dir);
        let tmp = dir.join("shell-state.json.tmp");
        std::fs::write(&tmp, text).map_err(|e| format!("write temp state: {e}"))?;
        std::fs::rename(&tmp, &path)
            .or_else(|_| {
                std::fs::copy(&tmp, &path).map(|_| ()).inspect(|_| {
                    let _ = std::fs::remove_file(&tmp);
                })
            })
            .map_err(|e| format!("replace state: {e}"))
    }

    pub fn clear_in(dir: &Path) {
        let _ = std::fs::remove_file(Self::path_in(dir));
    }
}

/// Checks whether a Win32 class name is an Explorer taskbar window on Windows 11.
pub fn is_taskbar_class(class: &str) -> bool {
    class == "Shell_TrayWnd" || class == "Shell_SecondaryTrayWnd"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_state_roundtrip_and_clear() {
        let dir =
            std::env::temp_dir().join(format!("macos-dock-state-test-{}", std::process::id()));
        let state = ShellStateFile {
            version: ShellStateFile::CURRENT_VERSION,
            host_pid: 4242,
            pending_restore: true,
            original_autohide: Some(false),
            original_searchbox_mode: Some(2),
            hidden_windows: vec![HiddenWindowRecord {
                handle: 0x1234,
                class: "Shell_TrayWnd".into(),
                pid: 999,
                process_start_time: 133_000_000_000,
            }],
        };
        state.save_to(&dir).expect("save state");
        assert_eq!(ShellStateFile::load_from(&dir), Some(state));
        ShellStateFile::clear_in(&dir);
        assert_eq!(ShellStateFile::load_from(&dir), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn taskbar_class_matching_is_exact() {
        assert!(is_taskbar_class("Shell_TrayWnd"));
        assert!(is_taskbar_class("Shell_SecondaryTrayWnd"));
        assert!(!is_taskbar_class("Shell_TrayWnd2"));
        assert!(!is_taskbar_class("CabinetWClass"));
    }
}
