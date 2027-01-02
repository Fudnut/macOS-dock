//! `macos-dock`: Lightweight native Windows 11 macOS-style Liquid Glass Dock & Taskbar Replacement.
//!
//! Features:
//! - Dockable to ALL 4 screen edges: Top, Bottom, Left, and Right
//! - Switchable Unified macOS Single Pill & 3 Floating Islands layouts
//! - True Windows 11 Composition Liquid Glass (`CreateHostBackdropBrush` + Direct2D/DirectWrite)
//! - Raised-cosine bell magnification with spring physics, launch bounce & drag-to-reorder
//! - Real Windows 11 System Tray (`Shell_TrayWnd` proxy), live Clock/Date, Volume/Network controls
//! - Live DWM Thumbnail window hover previews
//! - Crash-safe Windows 11 taskbar hiding protected by `macos-dock-guard.exe`

#![windows_subsystem = "windows"]

mod app;
mod gfx;
mod menu;
mod settings_ui;
mod tray_popup;

use dock_core::config::{DockConfig, DockStyle};
use dock_core::geometry::DockEdge;
use dock_win::monitors::enable_per_monitor_dpi;
use dock_win::taskbar::{emergency_restore_all, install_panic_restore};
use windows::Win32::Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError};
use windows::Win32::System::Threading::CreateMutexW;
use windows::core::w;

fn main() {
    let _ = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .try_init();

    enable_per_monitor_dpi();
    install_panic_restore();

    let args: Vec<String> = std::env::args().collect();
    let mut edge_override = None;
    let mut style_override = None;
    let mut no_hide_taskbar = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--uninstall" => {
                emergency_restore_all(&DockConfig::config_dir());
                if let Err(e) = dock_win::sysinfo::set_start_with_windows(false) {
                    log::error!("Failed to clear startup entry: {e}");
                    std::process::exit(1);
                }
                return;
            }
            "--restore-taskbar" => {
                emergency_restore_all(&DockConfig::config_dir());
                return;
            }
            "--no-hide-taskbar" => no_hide_taskbar = true,
            "--edge" if i + 1 < args.len() => {
                edge_override = match args[i + 1].to_ascii_lowercase().as_str() {
                    "top" => Some(DockEdge::Top),
                    "bottom" => Some(DockEdge::Bottom),
                    "left" => Some(DockEdge::Left),
                    "right" => Some(DockEdge::Right),
                    _ => None,
                };
                i += 1;
            }
            "--style" if i + 1 < args.len() => {
                style_override = match args[i + 1].to_ascii_lowercase().as_str() {
                    "unified" => Some(DockStyle::Unified),
                    "islands" => Some(DockStyle::Islands),
                    _ => None,
                };
                i += 1;
            }
            _ => {}
        }
        i += 1;
    }

    // Enforce single running instance.
    // SAFETY: The name is a static NUL-terminated string, and the security attributes are `None`,
    // so Windows uses the defaults.
    let mutex = unsafe { CreateMutexW(None, true, w!("Local\\MacosDockSingleInstance")) };
    if let Ok(h) = mutex {
        // SAFETY: `GetLastError` takes no arguments and reads only the error value of this thread.
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            // SAFETY: `h` is the handle that `CreateMutexW` returned above. This path returns at
            // once, so the close at the end does not run.
            unsafe {
                let _ = CloseHandle(h);
            }
            return;
        }
        let res = app::DockApp::run(edge_override, style_override, no_hide_taskbar);
        if let Err(e) = res {
            log::error!("macOS-dock exited with error: {e:?}");
            emergency_restore_all(&DockConfig::config_dir());
        }
        // SAFETY: `h` is still open, because the early return above is the only other close.
        // Nothing uses it after this.
        unsafe {
            let _ = CloseHandle(h);
        }
    }
}
