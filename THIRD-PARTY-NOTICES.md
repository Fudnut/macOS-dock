# Third-Party Notices & Inspirations

This project draws architectural and Win32 design inspiration from the following
MIT-licensed open-source projects:

1. **RustyFiles** (`https://github.com/gelenmedya/rustyfiles`) — MIT License
   - Switchable 3-island / unified single-pill dock architecture
   - 4-edge coordinate transforms (`Bottom`, `Top`, `Left`, `Right`)
   - Raised-cosine bell magnification with spring presence physics
   - Crash-safe Windows 11 taskbar hiding + independent watchdog guard pattern
   - `Shell_NotifyIcon` wire protocol parsing and click delivery rules

2. **Muelle** (`https://github.com/crafter-station/Muelle`) — MIT License
   - Native Windows 11 `Windows.UI.Composition` Liquid Glass backdrop (`CreateHostBackdropBrush` + `DWMWA_USE_HOSTBACKDROPBRUSH`), rounded-rectangle geometric clip, specular sheen, shimmer sweep, and Direct2D/DirectWrite composition surfaces
   - `Shell_TrayWnd` proxy tray icon capture pattern

## Code use

Measured at version 0.1.16. The total is 7,810 lines of Rust code, without blank lines, comments and tests. The counts are approximate: they are near word-for-word matches, and some are standard Windows code.

| Project | Matching lines | Share of the total |
|---|---|---|
| RustyFiles | 111 | 1.4% |
| Muelle | 87 | 1.1% |

We found 2 flaws in the code from RustyFiles and fixed them in this project:

1. The taskbar search used `EnumWindows`, which does not list the taskbar while Windows Search is open. The taskbar could stay hidden. Fixed in 0.1.16.
2. The call to `GetMonitorInfoW` passed a pointer to only the first part of `MONITORINFOEXW`. We saw no visible effect. Fixed in 0.1.12.
