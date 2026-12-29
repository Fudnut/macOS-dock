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
