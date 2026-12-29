# macOS-dock for Windows 11

A lightweight, native Rust macOS-style Liquid Glass dock and taskbar replacement built specifically for **Windows 11**.

## Key Features

- **All 4 Screen Edges (`Top`, `Bottom`, `Left`, `Right`)**
  - Icons grow inward away from the active edge (upward on Bottom, **downward on Top**, rightward on Left, leftward on Right).
  - Tooltips, live hover previews, and menus automatically orient inward.
- **Switchable Layouts**
  - **Unified Single Pill (macOS style)** — one continuous frosted glass pill containing Start/Search, Apps & Places, and System Tray/Clock.
  - **3 Floating Islands** — Left (Start + Search), Middle (Apps + Downloads + Recycle Bin), Right (System Tray + Volume/Network + Clock/Date + Settings).
- **Native Windows 11 Composition Liquid Glass**
  - Built directly on `Windows.UI.Composition` (`CreateHostBackdropBrush` + `DWMWA_USE_HOSTBACKDROPBRUSH`), rounded-rectangle geometric clips, directional specular sheen, subtle hardware shimmer, and Direct2D 1.1 / DirectWrite rendering.
  - Automatically adapts to Windows 11 Light & Dark themes.
- **Smooth macOS Magnification & Drag-to-Reorder**
  - Raised-cosine bell magnification with critically-damped spring physics, launch bounce animation, drag-to-reorder pinned apps, and drag-and-drop `.exe`/`.lnk` pinning directly onto the dock.
  - Click-through transparent headroom (`WM_NCHITTEST`) so pixels outside the glass pill and magnified icons pass through to windows underneath.
- **Full System Tray, Clock & Controls**
  - Real `Shell_TrayWnd` proxy tray host that captures live background tray app icons (Discord, Steam, OneDrive, VPNs, etc.) with working left, double, and right clicks plus an overflow menu — while forwarding every message untouched to Explorer.
  - Live Core Audio Volume/Mute indicator (**scroll wheel** over the speaker icon adjusts system volume; middle-click mutes; left-click opens Windows Quick Settings `Win+A`).
  - Live Network indicator, Clock & Date (click opens Windows Notification Center `Win+N`), Start (`Win`) & Search (`Win+S`) buttons, Downloads, and live empty/full Recycle Bin.
- **Live DWM Window Hover Previews**
  - Hardware-composited live window thumbnails (`DwmRegisterThumbnail`) when hovering running apps, with click-to-focus and close (`×`) button.
- **Crash-Safe Windows 11 Taskbar Hiding + Watchdog Guard**
  - Hides `Shell_TrayWnd` and `Shell_SecondaryTrayWnd` without DLL injection or elevation, while reserving your chosen edge (Top, Bottom, Left, or Right) via Win32 `SHAppBarMessage`.
  - Refuses to hide Explorer's taskbar unless the standalone watchdog binary (`macos-dock-guard.exe`) is running out-of-job and confirmed. If `macos-dock.exe` crashes or is terminated in Task Manager, the guard automatically restores Explorer's taskbar and original auto-hide setting within ~1 second.

## Download & Install (Windows 11 x64)

Download the latest ready-to-install release from the [GitHub Releases](https://github.com/Fudnut/macOS-dock/releases/latest) page:

- **Windows Installer (`macOS-dock-0.1.0-x64.msi`)** — Double-click to install per-user (no admin prompt needed), adds Start Menu & Desktop shortcuts, registers in **Settings → Apps**, and launches automatically.
- **Portable ZIP (`macOS-dock-0.1.0-windows-x64.zip`)** — Extract anywhere and run `macos-dock.exe` directly, or double-click `Install-macOS-Dock.cmd`.

> **SmartScreen note:** Because these binaries are not yet Authenticode code-signed, Windows SmartScreen may show "Windows protected your PC" on first run — click **More info → Run anyway** (or verify against `SHA256SUMS.txt`).

## Building from Source

Requires Windows 11 (x64), Rust stable (`x86_64-pc-windows-msvc`), and Visual Studio C++ Build Tools / Windows 11 SDK.

```powershell
# Build both macos-dock.exe and macos-dock-guard.exe (must sit in the same directory)
cargo build --release

# Run the dock
.\target\release\macos-dock.exe
```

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

| Crate | Purpose |
| --- | --- |
| `crates/dock-core` | Pure TOML config, 4-edge geometry transforms, raised-cosine magnification & spring physics, app roster merge/reorder model, crash state schema, and `Shell_NotifyIcon` wire protocol parser |
| `crates/dock-guard` | Zero-CPU standalone crash-recovery watchdog binary (`macos-dock-guard.exe`) |
| `crates/dock-win` | Windows 11 Win32 layer: crash-safe taskbar hider, 4-edge AppBar, taskbar pin importer, live window tracker, high-DPI icon extractor, `Shell_TrayWnd` proxy tray host, Core Audio/network/theme info, and DWM hover previews |
| `crates/macos-dock` | Main application (`macos-dock.exe`): WinRT Composition Liquid Glass + Direct2D renderer, interactive dock controller, native context menus, and live Settings UI |

## License

MIT License. See [LICENSE](LICENSE) and [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).
