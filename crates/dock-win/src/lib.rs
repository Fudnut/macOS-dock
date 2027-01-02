//! Windows 11 platform integration layer for macOS-dock.

pub mod actions;
pub mod appbar;
pub mod icons;
pub mod jump_list;
pub mod monitors;
pub mod pins;
pub mod preview;
pub mod sysinfo;
pub mod taskbar;
pub mod tray_host;
pub mod windows_enum;

use std::ffi::OsStr;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::SystemInformation::{GetSystemDirectoryW, GetWindowsDirectoryW};

/// Keep a single STA alive for the calling thread's shell and audio objects.
pub fn initialize_com() -> windows::core::Result<impl Drop> {
    // This guard must be dropped on the initializing thread.
    struct Apartment(std::marker::PhantomData<*mut ()>);
    impl Drop for Apartment {
        fn drop(&mut self) {
            // SAFETY: An `Apartment` exists only after `CoInitializeEx` succeeded, and its raw
            // pointer marker makes it `!Send`, so this is the one matching call on the same thread.
            unsafe { CoUninitialize() };
        }
    }
    // SAFETY: The reserved argument is `None`, and the call takes no other pointer. On success the
    // `Apartment` below balances it.
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()? };
    Ok(Apartment(std::marker::PhantomData))
}

fn windows_file(directory: unsafe fn(Option<&mut [u16]>) -> u32, name: &str) -> Option<PathBuf> {
    let mut buf = [0u16; 1024];
    // SAFETY: The only callers pass `GetWindowsDirectoryW` and `GetSystemDirectoryW`. Both write at
    // most the length of the slice, which is all of `buf`.
    let len = unsafe { directory(Some(&mut buf)) } as usize;
    if len == 0 || len >= buf.len() {
        return None;
    }
    let dir = PathBuf::from(std::ffi::OsString::from_wide(&buf[..len]));
    dir.is_absolute().then(|| dir.join(name))
}

fn explorer_path() -> Option<PathBuf> {
    windows_file(GetWindowsDirectoryW, "explorer.exe")
}

fn system_file(name: &str) -> Option<PathBuf> {
    windows_file(GetSystemDirectoryW, name)
}

pub fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

pub fn from_wide_slice(slice: &[u16]) -> String {
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    String::from_utf16_lossy(&slice[..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_tools_have_absolute_system_paths() {
        for file in [explorer_path(), system_file("taskmgr.exe")] {
            let path = file.unwrap();
            assert!(path.is_absolute() && path.is_file());
        }
    }

    #[test]
    fn reads_primary_monitor_and_system_status() {
        let _com = initialize_com().unwrap();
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
        let _com = initialize_com().unwrap();
        let _wins = windows_enum::list_running_windows();
        let pins = pins::import_windows_taskbar_pins();
        assert!(!pins.is_empty(), "expected at least fallback pins");
        let _bars = taskbar::find_explorer_taskbars();
    }
}
