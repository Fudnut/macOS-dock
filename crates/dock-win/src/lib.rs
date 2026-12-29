//! Windows 11 platform integration layer for macOS-dock.

pub mod actions;
pub mod appbar;
pub mod icons;
pub mod monitors;
pub mod pins;
pub mod preview;
pub mod sysinfo;
pub mod taskbar;
pub mod tray_host;
pub mod windows_enum;

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;

pub fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

pub fn from_wide_slice(slice: &[u16]) -> String {
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    String::from_utf16_lossy(&slice[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_primary_monitor_and_system_status() {
        monitors::enable_per_monitor_dpi();
        let mon = monitors::primary_monitor().expect("primary monitor");
        assert!(mon.rect.width() > 0 && mon.rect.height() > 0);
        assert!(mon.dpi >= 96);

        let status = sysinfo::read_system_status(false);
        assert!(!status.time_text.is_empty());
        assert!(!status.date_text.is_empty());
        assert!(status.volume_percent <= 100);
    }

    #[test]
    fn enumerates_windows_and_pins_without_mutating_desktop() {
        let _wins = windows_enum::list_running_windows();
        let pins = pins::import_windows_taskbar_pins();
        assert!(!pins.is_empty(), "expected at least fallback pins");
        let _bars = taskbar::find_explorer_taskbars();
    }
}

