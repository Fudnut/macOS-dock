# macOS-dock for Windows 11

A lightweight, native Rust macOS-style Liquid Glass dock and crash-safe Windows 11 taskbar replacement.

![macOS Dock for Windows 11 — Liquid Glass and 1.80× Fisheye Wave Magnification, shown as a cursor sweeps left to right across the dock](docs/dock-preview.gif)

## Key Features

- **All 4 Screen Edges (`Top`, `Bottom`, `Left`, `Right`)**
  - Icons swell and bulge outward away from the anchored edge (**downward on Top**, upward on Bottom, rightward on Left, leftward on Right).
  - Floating hover captions, live window previews, tray overflow popups, and menus automatically orient inward.
- **Locked 60 fps GPU Fisheye / Wave Magnification**
  - Native `Windows.UI.Composition` Liquid Glass (`CreateHostBackdropBrush` + `DWMWA_USE_HOSTBACKDROPBRUSH`) with cached `128×128` per-icon GPU `SpriteVisual`s (`~0.5%` idle CPU, `< 1 ms` per animation frame).
  - Smooth raised-cosine bell magnification (`Off`, `Subtle 1.38×`, `Full 1.80×`) with outward pop-out lift, critically-damped spring physics, and launch bounce animation.
  - Icons shrink to fit when the dock is full, so they never cover the tray.
- **Drag to Reorder & Pin**
  - **Drag** an app icon to change its order; the new order is saved. Drop an open, unpinned app between the pinned apps to pin it there.
  - **Drop** an `.exe` or `.lnk` file on the dock to pin it, or right-click an open app and choose **Keep in Dock (Pin)**.
- **App Menus with Jump Lists**
  - Right-click an app to open its pinned and recent files or run its tasks from the Windows Jump List.
  - The same menu opens a new window, shows the file location, moves or unpins the icon, and closes one or all windows.
- **True Cross-Process Click-Through (`SetWindowRgn`)**
  - Tight kernel-level window region wraps only the visible glass pill(s), active magnified icon bulge, and hover caption—so browser tabs (`×`), window controls (`— ☐ ×`), and every underlying app stay 100% hoverable and clickable.
  - Auto-hide truly hides the overlay window (`SW_HIDE`) when collapsed until the cursor hits the screen edge.
- **Switchable Layouts**
  - **Unified Single Pill (macOS style)** — one continuous frosted glass pill containing Start/Search, Apps & Places, and System Tray/Clock.
  - **3 Floating Islands** — Left (Start + Search), Middle (Apps + Downloads + Recycle Bin), Right (System Tray + Volume/Network + Clock/Date + Settings).
- **Full System Tray with Selectable Icons & Overflow Grid**
  - The `Shell_TrayWnd` proxy displays background tray apps and forwards supported, validated messages to the Windows copy of Explorer.
  - **Choose your tray icons:** right-click the dock, open **Tray Icons** and select the icons that show in the dock. The others go under the overflow chevron (`∨`), and your choice is saved.
  - Click the chevron to open a rounded Direct2D **icon grid popup** with live app tooltips: **left-click** to open, **double-click** for default action, **right-click** for the app's native context menu.
  - Click Speaker or Network for Quick Settings, or Clock & Date for notifications and the calendar. These panels, Start and Search open on the local PC even when Remote Desktop has focus.
  - Live volume and mute indicator (**scroll wheel** adjusts volume, middle-click mutes), Network status, Downloads, and live empty/full Recycle Bin.
- **Live DWM Window Hover Previews & DPI-Aware Settings**
  - Hardware-composited live window thumbnails (`DwmRegisterThumbnail`) with click-to-focus and close (`×`), also for windows that run as administrator, such as Task Manager.
  - Native DPI-scaled Settings window with instant live updates for edge, style, magnification, icon size, edge gap, corner radius, auto-hide, fullscreen hide, and startup.
- **Crash-Safe Windows 11 Taskbar Replacement + Watchdog Guard**
  - Hides `Shell_TrayWnd` and `Shell_SecondaryTrayWnd` without DLL injection or elevation, reserves your active edge via Win32 `SHAppBarMessage`, and automatically switches `SearchboxTaskbarMode` while hidden so Windows 11 Search (`Win+S`) keeps its full top input field.
  - Refuses to hide Explorer's taskbar unless `macos-dock-guard.exe` is running out-of-job and confirmed. On clean exit, panic, or Task Manager kill, the guard automatically restores Explorer's taskbar, original auto-hide flag, and original `SearchboxTaskbarMode`.

## Download & Install (Windows 11 x64)

Download the latest release from [GitHub Releases](https://github.com/Fudnut/macOS-dock/releases/latest) or [build it locally](#building-from-source).

- **Windows Installer (`macOS-dock-0.1.16-x64.msi`)** — Per-user WiX installer (no admin prompt needed). Installs to `%LOCALAPPDATA%\Programs\macOS-dock`, adds Start Menu (`macOS Dock` + `Restore Windows Taskbar`) & Desktop shortcuts, registers in **Settings → Apps**, launches on finish, and restores the Windows taskbar if uninstalled.
- **Portable ZIP (`macOS-dock-0.1.16-windows-x64.zip`)** — Extract anywhere and run `macos-dock.exe` directly, or double-click `Install-macOS-Dock.cmd` (`Uninstall-macOS-Dock.cmd` and `Restore-Windows-Taskbar.cmd` included).

> **The v0.1.16 packages are unsigned.** Compare the MSI or ZIP's SHA-256 hash with `SHA256SUMS.txt` from this release. A matching hash confirms file integrity against that list but cannot verify the publisher. If you need publisher verification, leave Windows protection enabled and build from reviewed source.

If the dock cannot read or validate an existing `config.toml`, it leaves the file unchanged and exits with a warning. Correct the file or move it aside to start with defaults.

## Recent Changes

See [CHANGELOG.md](CHANGELOG.md) for the full history.

- **v0.1.16** — The Search button opens the full Search panel again, and the Windows taskbar comes back when the dock closes while Search is open.
- **v0.1.15** — The dock now reserves its screen space reliably on all four edges, other apps can reserve space beside it, and many smaller fixes for tray icons, auto-hide and menus.
- **v0.1.14** — The dock now starts on PCs that do not have the Microsoft Visual C++ runtime (`VCRUNTIME140.dll`).
- **v0.1.13** — Drag dock apps to change their order, choose which tray icons show in the dock, and close Task Manager from its preview.
- **v0.1.12** — Icons on a full dock now shrink to fit beside the tray, the tray popup opens again after Alt+F4, and the Settings window keeps its background.
- **v0.1.11** — Speaker, Network, Start, Search and Calendar now open on the local PC even when Remote Desktop has focus.
- **v0.1.10** — Right-click a dock app to open pinned and recent files or run tasks from its Windows Jump List.
- **v0.1.9** — Fixed hover preview popups disappearing too quickly on mouse movement (especially for multi-window apps like Explorer, CMD, and PowerShell) by adding a diagonal aiming safe corridor + 450 ms dismiss grace timer, DPI-scaled preview cards (up to 6 windows), synced click-hide state, and reliable foreground focus when opening Dock Settings.
- **v0.1.8** — Fixed `macos-dock-guard.exe` failing to arm inside Windows 11's benign outer desktop/PCA job (restoring hidden taskbar + Windows 11 Search top input field when launched from MSI/Explorer while still rejecting `KILL_ON_JOB_CLOSE` jobs), and added the version & build number to the Dock Settings screen.
- **v0.1.7** — Restored missing app icons and the overflow arrow on Windows 11 systems that send extended tray messages.
- **v0.1.6** — Hardened tray handling and installation, improved taskbar recovery, and protected settings and pinned app selection.
- **v0.1.5** — Fixed bringing open (non-minimized) background windows to the front above overlapping apps when clicking their dock icon (`AttachThreadInput` + `BringWindowToTop` + `SetForegroundWindow` + Z-order fallback), and fixed matching pinned File Explorer (`Microsoft.Windows.Explorer`) to running `explorer.exe` folder windows.
- **v0.1.4** — Fixed restoring and focusing minimized elevated apps (such as **Task Manager**) from both dock icons and live hover preview cards using `SwitchToThisWindow` when Windows UIPI blocks `ShowWindow(SW_RESTORE)`.
- **v0.1.3** — Fixed missing system tray icons & overflow dropdown (`∨`) on startup by switching `TrayHost`'s `TaskbarCreated` broadcast to a non-blocking `SendNotifyMessageW` fired after the proxy message loop is running.
- **v0.1.2** — Fixed cross-process click-through (`SetWindowRgn` + `SW_HIDE` when auto-hidden) so browser tabs (`×`) and window `— ☐ ×` buttons are never blocked; replaced the text tray overflow submenu with a clickable Direct2D **icon grid popup** (left-click to open, right-click for native menu); fixed DPI scaling, truncated labels, and black trackbar backgrounds in the Settings window.
- **v0.1.1** — Fixed missing Windows 11 Search input field when Explorer's taskbar is hidden by switching `SearchboxTaskbarMode` (`≥ 2 → 1`) with crash-safe backup and restore in `macos-dock-guard.exe`.
- **v0.1.0** — Initial Windows 11 release: 4-edge Liquid Glass dock, per-visual GPU 60 fps fisheye wave magnification, real System Tray proxy, DWM hover previews, crash-safe taskbar guard, WiX v5 `.msi` installer, and portable `.zip` packager.

## Building from Source

Requires Windows 11 (x64), Rust stable (`x86_64-pc-windows-msvc`), and Visual Studio C++ Build Tools / Windows 11 SDK.

```powershell
# Build both macos-dock.exe and macos-dock-guard.exe (must sit in the same directory)
cargo build --release --workspace

# Run the dock
.\target\release\macos-dock.exe

# Build signed release packages in dist\
.\packaging\build-release.ps1 -Version 0.1.16 -CertificateThumbprint $env:DOCK_SIGNING_THUMBPRINT

# For local testing only, build unsigned packages in dist\unsigned\
.\packaging\build-release.ps1 -Version 0.1.16 -AllowUnsigned
```

Packaging requires WiX v5 and `WixToolset.UI.wixext`. For releases, set `DOCK_SIGNING_THUMBPRINT` to the thumbprint of a code-signing certificate with a private key in `Cert:\CurrentUser\My`. The script uses Windows SDK SignTool to sign, timestamp and verify both executables, the portable setup script and the MSI before publishing them to the output folder.

### Useful Command-Line Flags

```powershell
# Launch docked to the top edge
.\target\release\macos-dock.exe --edge top

# Launch in 3 Floating Islands mode
.\target\release\macos-dock.exe --style islands

# Test without hiding Explorer's taskbar
.\target\release\macos-dock.exe --no-hide-taskbar

# Emergency manual taskbar restore (also available via macos-dock-guard.exe --restore)
.\target\release\macos-dock.exe --restore-taskbar
```

## Workspace Structure

| Crate / Folder | Purpose |
| --- | --- |
| `crates/dock-core` | Pure TOML config, 4-edge geometry transforms, raised-cosine magnification & spring physics, app roster merge/reorder model, crash state schema, and `Shell_NotifyIcon` wire protocol parser |
| `crates/dock-guard` | Zero-CPU standalone crash-recovery watchdog binary (`macos-dock-guard.exe`) |
| `crates/dock-win` | Windows 11 Win32 layer: crash-safe taskbar hider, 4-edge AppBar, taskbar pin importer, live window tracker, high-DPI icon extractor, `Shell_TrayWnd` proxy tray host, Core Audio/network/theme info, and DWM hover previews |
| `crates/macos-dock` | Main application (`macos-dock.exe`): WinRT Composition Liquid Glass per-visual GPU renderer, interactive dock controller, Direct2D tray overflow icon grid, native context menus, and live DPI-aware Settings UI |
| `packaging/` | WiX v5 `.msi` installer definition, multi-size `.ico` generator, portable install/uninstall `.cmd` scripts, and `build-release.ps1` |

## License

MIT License. See [LICENSE](LICENSE) and [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).
