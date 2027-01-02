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
use windows::Win32::Foundation::{ERROR_ALREADY_EXISTS, GetLastError};
use windows::Win32::System::Threading::CreateMutexW;
use windows::core::{Owned, w};

fn main() {
    let _ = env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .try_init();

    enable_per_monitor_dpi();
    install_panic_restore();

    let mut edge_override = None;
    let mut style_override = None;
    let mut no_hide_taskbar = false;

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().unwrap_or_default().to_ascii_lowercase();
        match arg.as_str() {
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
            "--edge" => {
                edge_override = match value().as_str() {
                    "top" => Some(DockEdge::Top),
                    "bottom" => Some(DockEdge::Bottom),
                    "left" => Some(DockEdge::Left),
                    "right" => Some(DockEdge::Right),
                    _ => None,
                };
            }
            "--style" => {
                style_override = match value().as_str() {
                    "unified" => Some(DockStyle::Unified),
                    "islands" => Some(DockStyle::Islands),
                    _ => None,
                };
            }
            _ => {}
        }
    }

    // Enforce single running instance.
    // SAFETY: The name is a static NUL-terminated string, and the security attributes are `None`,
    // so Windows uses the defaults. Nothing else owns or closes the new handle.
    let mutex = unsafe {
        CreateMutexW(None, true, w!("Local\\MacosDockSingleInstance")).map(|h| Owned::new(h))
    };
    // SAFETY: `GetLastError` takes no arguments and reads only the error value of this thread.
    if mutex.is_err() || unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        return;
    }
    if let Err(e) = app::DockApp::run(edge_override, style_override, no_hide_taskbar) {
        log::error!("macOS-dock exited with error: {e:?}");
        emergency_restore_all(&DockConfig::config_dir());
    }
}
