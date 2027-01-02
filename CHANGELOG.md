# Changelog

All notable changes to **macOS-dock for Windows 11** are documented in this file.

## [0.1.16] - 2027-01-03

### Fixed
- The Search button opens the full Search panel again. Windows now shows an empty panel for the request that the dock used before.
- The Windows taskbar comes back when the dock closes while Search is open. Before, it stayed hidden.

## [0.1.15] - 2027-01-02

### Fixed
- The Islands style on the left or right edge now reserves enough space for its side islands, and auto-hide moves them fully off the screen.
- The dock now reserves its screen space at every start and after Windows rebuilds the taskbar, and keeps it while a full-screen app is open.
- Other apps can reserve screen space at a screen edge while the dock runs.
- Auto-hide no longer keeps the dock open when the pointer is on a second monitor next to the dock edge.
- A double-click on a tray icon no longer sends an extra click to its app.
- A tray icon comes back at once when its app restarts after a crash.
- A tray icon is now less likely to be missing when its app starts at the same time as the dock.
- Older icons without transparency data now show their correct shape.
- App names that contain `&` now show correctly in the app menu.
- **Open file location** now selects the file when its path contains spaces.
- The start options `--edge`, `--style` and `--no-hide-taskbar` no longer change the saved settings.

### Changed
- The code is about a quarter smaller, with one path for the dock menu and the Settings window.

## [0.1.14] - 2027-01-02

### Fixed
- The dock now starts on PCs that do not have the Microsoft Visual C++ runtime. Before, Windows said that `VCRUNTIME140.dll` was not found.

## [0.1.13] - 2027-01-02

### Added
- Drag a dock app to change its order. The new order is saved. To pin an app that is open but not pinned, drop it between the pinned apps.
- Right-click the dock and open **Tray Icons** to choose which tray icons show in the dock. The others go under the arrow.

### Fixed
- The close button (×) on a window preview now also closes windows that run as administrator, such as Task Manager.

## [0.1.12] - 2027-01-02

### Fixed
- Icons on a full dock now shrink to fit, so they do not cover the tray. This applies to all four edges and both styles.
- Alt+F4 on the tray popup now hides it, so that you can open it again.
- The Settings window keeps its background when you open it more than once.

### Changed
- The code now passes stricter Rust checks, which `check.ps1` runs together with the tests. This does not change how the dock works.

## [0.1.11] - 2027-01-01

### Fixed
- Speaker and Network now open Quick Settings on the local PC when Remote Desktop has focus. Start, Search and Calendar also open locally. No changes to Remote Desktop settings are needed.

## [0.1.10] - 2027-01-01

### Added
- Right-click a dock app to open pinned or recent files and run tasks from its Windows Jump List. The usual dock commands remain available below the list.

## [0.1.9] - 2026-12-30

### Fixed
- **Stable Multi-Window Hover Previews (`crates/dock-core/src/geometry.rs`, `crates/dock-win/src/preview.rs`, `crates/macos-dock/src/app.rs`):** Added a unit-tested diagonal aiming corridor (`point_in_preview_corridor`, covering the gap bridge and triangle from the hovered icon to the full preview card span on all 4 edges) plus a 450 ms dismiss grace timer and 320 ms app-switch delay—eliminating abrupt preview dismissal when moving across the gap or diagonally toward leftmost/rightmost cards for multi-window apps (File Explorer, Command Prompt, PowerShell).
- **Preview Card DPI Scaling, Capacity & State Sync (`crates/dock-win/src/preview.rs`):** Scaled preview card dimensions and fonts by monitor DPI, increased visible window previews from 4 to 6 (auto-fitting monitor width), added `WM_MOUSELEAVE` hover clearing, and synced visibility state after clicking a card or `×`.
- **Dock Settings Foreground Focus (`crates/macos-dock/src/settings_ui.rs`):** Used `focus_window()` when opening Dock Settings so it reliably appears on top of overlapping windows.

## [0.1.8] - 2026-12-30

### Added
- **Version & Build Number in Settings (`crates/macos-dock/build.rs`, `crates/macos-dock/src/settings_ui.rs`):** Displays the exact version (`v0.1.8`) in the Settings title bar and the version + build number footer at the bottom of the Settings window.

### Fixed
- **Taskbar Guard & Windows 11 Search Input Box Inside Desktop/MSI Job Objects (`crates/dock-guard/src/main.rs`, `crates/dock-win/src/taskbar.rs`):** On Windows 11, normal desktop processes (including `explorer.exe` and apps launched from the MSI installer or `CREATE_BREAKAWAY_FROM_JOB`) sit inside a benign outer desktop/PCA job without `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`. Updated `can_watch_independently()` to inspect active job limits via `QueryInformationJobObject`—still refusing to arm (fail-closed) inside any `KILL_ON_JOB_CLOSE` or unqueryable job while allowing the guard to arm normally on Windows 11 so Explorer's taskbar hides cleanly and `SearchboxTaskbarMode` switches to `1` for the full top Search input field (also re-enforced in `re_enforce()`).

## [0.1.7] - 2026-12-30

### Fixed
- Restored app icons and the overflow arrow on Windows 11 systems that send extended tray messages. Version 0.1.6 rejected these messages before the dock could display the icons.
- Kept the tray message and window ownership checks. The arrow appears when more than six visible app icons are available.

## [0.1.6] - 2026-12-30

### Security and reliability
- Validated tray messages and refreshed the tray connection when Explorer restarts.
- Kept the Windows taskbar visible when the recovery guard cannot run independently.
- Preserved unreadable or invalid settings and improved matching for pinned apps with similar names.
- Resolved Windows tools by their system paths and fixed repeated COM initialization.
- Hardened portable installation and removal, protected unrelated files and limited startup cleanup to the installed copy.
- Replaced the clock dependency with the Windows local time API.

## [0.1.5] - 2026-12-30

### Fixed
- **Focusing Open Windows Behind Overlapping Apps (`crates/dock-win/src/actions.rs`):** Upgraded `focus_window()` to temporarily share the foreground input queue via `AttachThreadInput` + `BringWindowToTop` + `SetForegroundWindow` (respecting `GetLastActivePopup`), with `SwitchToThisWindow` and Z-order fallback when the foreground app is elevated—so clicking any dock icon reliably raises and focuses open windows sitting behind other windows.
- **File Explorer Pin Matching (`crates/dock-core/src/model.rs`):** Matched Windows 11's pinned File Explorer (`Microsoft.Windows.Explorer`) to running `explorer.exe` folder windows, preventing duplicate unpinned folder icons and allowing the pinned File Explorer icon to focus/cycle open folders.

## [0.1.4] - 2026-12-30

### Fixed
- **Restoring Minimized Elevated Windows (`crates/dock-win/src/actions.rs`):** Added a `SwitchToThisWindow(hwnd, true)` fallback inside `focus_window()` when `ShowWindow(SW_RESTORE)` / `SetForegroundWindow` is blocked by Windows UIPI—fixing clicking the dock icon or hover preview card for minimized elevated apps like **Task Manager**, admin Terminal, and Registry Editor.

## [0.1.3] - 2026-12-30

### Fixed
- **Missing System Tray Icons & Overflow Chevron on Startup (`crates/dock-win/src/tray_host.rs`, `crates/macos-dock/src/app.rs`):** Moved the startup `TaskbarCreated` broadcast out of blocking `SendMessageTimeoutW` (which ran before the proxy thread entered `GetMessageW` and dropped background apps' `WM_COPYDATA` replies) onto a 350 ms one-shot timer using non-blocking `SendNotifyMessageW(HWND_BROADCAST, ...)`, reliably discovering all background tray icons and showing the `∨` overflow chevron immediately on launch.

## [0.1.2] - 2026-12-30

### Added
- **Clickable Tray Overflow Icon Grid (`crates/macos-dock/src/tray_popup.rs`):** Replaced the nested text submenu for hidden tray icons with a rounded Direct2D icon grid popup featuring live app tooltips—left-click opens, double-click triggers default action, right-click opens the app's native context menu, and clicking outside or pressing `Esc` dismisses cleanly.

### Fixed
- **Cross-Process Click-Through (`crates/macos-dock/src/app.rs`, `gfx.rs`):** Replaced reliance on `WM_NCHITTEST` (`HTTRANSPARENT`) with a dynamic kernel-level `SetWindowRgn` enclosing strictly the visible glass pill(s), active magnified icon bulge, and floating hover caption, plus true `SW_HIDE` when auto-hidden. Fixes other apps' minimize/maximize/close (`— ☐ ×`) buttons and browser tab close (`×`) buttons being blocked near the dock edge.
- **Settings Window Truncation & Slider Rendering (`crates/macos-dock/src/settings_ui.rs`):** Made the Settings window DPI-scaled and centered on the primary monitor, expanded all behavior checkboxes to full width (with `24-hour clock`, `Glass shimmer`, and `Start on login` on a dedicated bottom row), initialized the background brush before creating controls, and switched trackbars to `TBS_NOTICKS` with `OPAQUE` background erase to eliminate black slider boxes and ghost thumbs.

## [0.1.1] - 2026-12-30

### Fixed
- **Missing Windows 11 Search Input Field (`crates/dock-win/src/taskbar.rs`, `crates/dock-core/src/guard_state.rs`, `crates/dock-guard/src/main.rs`):** When Windows 11 uses `SearchboxTaskbarMode ≥ 2` (Search box embedded in Explorer's taskbar), hiding `Shell_TrayWnd` caused `Win+S` to open Recent Searches without a visible text field. The dock now saves `original_searchbox_mode` to `shell-state.json`, switches `SearchboxTaskbarMode` to `1` while the taskbar is hidden (rendering the full search input box at the top of the flyout), and unconditionally restores your original mode on clean exit or crash recovery.

## [0.1.0] - 2026-12-29

### Added
- Native Rust Windows 11 macOS-style Liquid Glass dock (`Windows.UI.Composition` `CreateHostBackdropBrush` + Direct2D/DirectWrite) supporting **Top**, **Bottom**, **Left**, and **Right** screen edges.
- Per-visual GPU sprite renderer (`128×128` cached icon surfaces) for locked 60 fps **1.80× fisheye wave magnification** with outward pop-out lift and ~0.5% idle CPU (background Recycle Bin polling & dirty-checked window refresh).
- Switchable **Unified Single Pill** and **3 Floating Islands** layouts, drag-to-reorder pinned apps, drag-and-drop pinning, and automatic read-only Windows 11 taskbar pin import.
- Real `Shell_TrayWnd` proxy System Tray host, live Core Audio Volume/Mute (with mouse-wheel control), Network status, Clock & Date, Downloads, Recycle Bin, and live DWM thumbnail hover previews.
- Crash-safe Windows 11 taskbar hider protected by standalone out-of-job `macos-dock-guard.exe` watchdog.
- WiX v5 per-user `.msi` installer (`packaging/msi/Product.wxs`), portable `.zip` installer scripts, and `packaging/build-release.ps1`.
