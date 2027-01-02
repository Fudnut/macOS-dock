//! Native Windows 11 Settings window with DPI-aware layout, crisp non-truncated labels,
//! clean themed trackbars, and instant live updates to the running dock.

use std::cell::RefCell;

use dock_core::config::{DockConfig, DockStyle};
use dock_core::geometry::DockEdge;
use dock_core::magnify::MagnifyStrength;
use dock_win::monitors::primary_monitor;
use dock_win::{set_window_attribute, to_wide};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::DWMWA_USE_IMMERSIVE_DARK_MODE;
use windows::Win32::Graphics::Gdi::{
    ANSI_CHARSET, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, CreateSolidBrush,
    FONT_WEIGHT, FW_NORMAL, FW_SEMIBOLD, HBRUSH, HDC, HFONT, OPAQUE, OUT_DEFAULT_PRECIS,
    SetBkColor, SetBkMode, SetTextColor,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::{
    ICC_BAR_CLASSES, INITCOMMONCONTROLSEX, InitCommonControlsEx, TBM_SETPOS, TBM_SETRANGE,
    TBS_HORZ, TBS_NOTICKS, TRACKBAR_CLASSW, WC_BUTTONW, WC_STATICW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, BM_GETCHECK, BM_SETCHECK, BS_AUTOCHECKBOX, BS_AUTORADIOBUTTON, BS_GROUPBOX,
    BS_PUSHBUTTON, CreateWindowExW, DefWindowProcW, HMENU, IDC_ARROW, LoadCursorW, RegisterClassW,
    SW_SHOW, SendMessageW, SetWindowTextW, ShowWindow, WINDOW_EX_STYLE, WINDOW_STYLE, WM_COMMAND,
    WM_CTLCOLORBTN, WM_CTLCOLORSTATIC, WM_DESTROY, WM_HSCROLL, WM_SETFONT, WNDCLASSW, WS_CAPTION,
    WS_CHILD, WS_GROUP, WS_OVERLAPPED, WS_SYSMENU, WS_VISIBLE,
};
use windows::core::{Owned, PCWSTR, Result, w};

use crate::app::apply_dock_action;
use crate::menu::{DockAction, Flag, Size};

const TBM_GETPOS: u32 = 0x0400; // WM_USER
const SS_CENTER: u32 = 0x0001;

const BG_COLOR: COLORREF = COLORREF(0x00F4F4F4);
const TEXT_COLOR: COLORREF = COLORREF(0x001A1A1A);

struct Slider {
    name: &'static str,
    label: HWND,
    bar: HWND,
    field: Size,
}

struct Settings {
    hwnd: HWND,
    scale: f32,
    font: Owned<HFONT>,
    bold_font: Owned<HFONT>,
    actions: Vec<DockAction>,
    sliders: Vec<Slider>,
}

thread_local! {
    static SETTINGS: RefCell<Option<Settings>> = const { RefCell::new(None) };
    // SAFETY: The call takes only a color. The window class keeps the brush for the life of the
    // process, so nothing deletes it.
    static BG_BRUSH: HBRUSH = unsafe { CreateSolidBrush(BG_COLOR) };
}

fn on_command(id: usize, button: HWND) {
    let action = SETTINGS.with_borrow(|settings| {
        let action = settings.as_ref()?.actions.get(id.checked_sub(1)?)?;
        Some(match action {
            DockAction::SetFlag(field, _) => {
                // SAFETY: `BM_GETCHECK` has no parameters and returns the state as a value.
                let state = unsafe { SendMessageW(button, BM_GETCHECK, None, None) };
                DockAction::SetFlag(*field, state.0 == 1)
            }
            action => action.clone(),
        })
    });
    if let Some(action) = action {
        apply_dock_action(action);
    }
}

fn slider_text(name: &str, pos: isize) -> String {
    format!("{name}: {pos} px")
}

fn on_slider_scroll(bar: HWND) {
    let action = SETTINGS.with_borrow(|settings| {
        let mut sliders = settings.as_ref()?.sliders.iter();
        let slider = sliders.find(|slider| slider.bar == bar)?;
        // SAFETY: `TBM_GETPOS` has no parameters. `text` is NUL-terminated and outlives the call
        // that reads it, and the label belongs to this thread.
        let pos = unsafe {
            let pos = SendMessageW(bar, TBM_GETPOS, None, None).0;
            let text = to_wide(&slider_text(slider.name, pos));
            let _ = SetWindowTextW(slider.label, PCWSTR(text.as_ptr()));
            pos
        };
        Some(DockAction::SetSize(slider.field, pos as f32))
    });
    if let Some(action) = action {
        apply_dock_action(action);
    }
}

unsafe extern "system" fn settings_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let control = HWND(lparam.0 as *mut _);
    match msg {
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            let hdc = HDC(wparam.0 as *mut _);
            // SAFETY: For these messages `wparam` is the device context of the control, and it is
            // valid until this procedure returns.
            unsafe {
                // OPAQUE + matching BG_COLOR ensures msctls_trackbar32 erases its background & thumb cleanly!
                SetBkMode(hdc, OPAQUE);
                SetBkColor(hdc, BG_COLOR);
                SetTextColor(hdc, TEXT_COLOR);
            }
            return LRESULT(BG_BRUSH.with(|brush| brush.0 as isize));
        }
        WM_COMMAND => on_command(wparam.0 & 0xFFFF, control),
        WM_HSCROLL => on_slider_scroll(control),
        WM_DESTROY => SETTINGS.set(None),
        // SAFETY: These are the unchanged arguments that Windows passed to this window procedure
        // for the current message.
        _ => return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
    LRESULT(0)
}

fn dp(v: i32, scale: f32) -> i32 {
    ((v as f32) * scale).round() as i32
}

impl Settings {
    fn control(
        &self,
        class: PCWSTR,
        text: &str,
        style: u32,
        rect: [i32; 4],
        id: usize,
        font: &HFONT,
    ) -> Result<HWND> {
        let text = to_wide(text);
        let [x, y, width, height] = rect.map(|v| dp(v, self.scale));
        // SAFETY: `class` is a static string, and `text` is NUL-terminated and outlives the
        // creation call. `id` is a control ID and not a pointer, because the style has `WS_CHILD`.
        // `SETTINGS` keeps the fonts until the settings window is destroyed.
        unsafe {
            let control = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                PCWSTR(text.as_ptr()),
                WS_CHILD | WS_VISIBLE | WINDOW_STYLE(style),
                x,
                y,
                width,
                height,
                Some(self.hwnd),
                Some(HMENU(id as *mut _)),
                None,
                None,
            )?;
            let font = WPARAM(font.0 as usize);
            SendMessageW(control, WM_SETFONT, Some(font), Some(LPARAM(1)));
            Ok(control)
        }
    }

    fn label(&self, text: &str, style: u32, rect: [i32; 4]) -> Result<HWND> {
        self.control(WC_STATICW, text, style, rect, 0, &self.font)
    }

    fn group_box(&self, text: &str, rect: [i32; 4]) -> Result<()> {
        let style = BS_GROUPBOX as u32 | WS_GROUP.0;
        self.control(WC_BUTTONW, text, style, rect, 0, &self.bold_font)?;
        Ok(())
    }

    fn button(
        &mut self,
        style: i32,
        text: &str,
        rect: [i32; 4],
        checked: bool,
        action: DockAction,
    ) -> Result<()> {
        self.actions.push(action);
        let id = self.actions.len();
        let button = self.control(WC_BUTTONW, text, style as u32, rect, id, &self.font)?;
        let checked = WPARAM(usize::from(checked));
        // SAFETY: `BM_SETCHECK` takes the state as a number and no pointer.
        unsafe { SendMessageW(button, BM_SETCHECK, Some(checked), None) };
        Ok(())
    }

    fn add_radios(&mut self, config: &DockConfig) -> Result<()> {
        const RADIO: i32 = BS_AUTORADIOBUTTON;
        self.group_box("Screen Position", [16, 12, 488, 60])?;
        for (edge, x) in [
            (DockEdge::Top, 34),
            (DockEdge::Bottom, 152),
            (DockEdge::Left, 278),
            (DockEdge::Right, 394),
        ] {
            let on = config.edge == edge;
            let action = DockAction::SetEdge(edge);
            self.button(RADIO, edge.label(), [x, 36, 96, 24], on, action)?;
        }

        self.group_box("Layout Style", [16, 82, 238, 76])?;
        for (style, y) in [(DockStyle::Unified, 106), (DockStyle::Islands, 130)] {
            let on = config.style == style;
            let action = DockAction::SetStyle(style);
            self.button(RADIO, style.label(), [32, y, 206, 22], on, action)?;
        }

        self.group_box("Magnification", [266, 82, 238, 76])?;
        for (strength, label, rect) in [
            (MagnifyStrength::Off, "Off", [282, 106, 68, 22]),
            (MagnifyStrength::Subtle, "Subtle", [358, 106, 96, 22]),
            (MagnifyStrength::Full, "Full (macOS)", [282, 130, 160, 22]),
        ] {
            let on = config.magnification == strength;
            self.button(RADIO, label, rect, on, DockAction::SetMagnify(strength))?;
        }
        Ok(())
    }

    fn add_sliders(&mut self, config: &mut DockConfig) -> Result<()> {
        let sliders: [(&str, isize, isize, Size); 3] = [
            ("Icon Size", 32, 72, |c| &mut c.icon_size),
            ("Edge Gap", 0, 16, |c| &mut c.edge_gap),
            ("Corner Radius", 8, 28, |c| &mut c.corner_radius),
        ];
        for ((name, min, max, field), y) in sliders.into_iter().zip([168, 202, 236]) {
            let pos = *field(config) as isize;
            let label = self.label(&slider_text(name, pos), 0, [20, y + 6, 176, 22])?;
            let style = TBS_HORZ | TBS_NOTICKS;
            let rect = [204, y, 300, 30];
            let bar = self.control(TRACKBAR_CLASSW, "", style, rect, 0, &self.font)?;
            let range = LPARAM(min | (max << 16));
            // SAFETY: `TBM_SETRANGE` and `TBM_SETPOS` take packed numbers and no pointers.
            unsafe {
                SendMessageW(bar, TBM_SETRANGE, Some(WPARAM(1)), Some(range));
                SendMessageW(bar, TBM_SETPOS, Some(WPARAM(1)), Some(LPARAM(pos)));
            }
            self.sliders.push(Slider {
                name,
                label,
                bar,
                field,
            });
        }
        Ok(())
    }

    fn add_checks(&mut self, config: &mut DockConfig) -> Result<()> {
        self.group_box("Behavior && Windows 11 Integration", [16, 276, 488, 274])?;
        let rows: [(&str, Flag); 8] = [
            ("Hide Windows 11 taskbar (with crash guard)", |c| {
                &mut c.hide_windows_taskbar
            }),
            ("Reserve screen space along dock edge", |c| {
                &mut c.reserve_space
            }),
            ("Auto-hide dock (reveal when cursor hits edge)", |c| {
                &mut c.auto_hide
            }),
            ("Hide automatically in fullscreen apps/games", |c| {
                &mut c.hide_on_fullscreen
            }),
            ("Show Start && Search buttons", |c| &mut c.show_start_search),
            ("Show System Tray, Volume, Network && Clock", |c| {
                &mut c.show_tray_and_clock
            }),
            ("Show Downloads && Recycle Bin shortcuts", |c| {
                &mut c.show_places
            }),
            ("Show live window hover previews", |c| {
                &mut c.show_hover_previews
            }),
        ];
        let last_row: [(&str, Flag); 3] = [
            ("24-hour clock", |c| &mut c.clock_24h),
            ("Glass shimmer", |c| &mut c.shimmer),
            ("Start on login", |c| &mut c.start_with_windows),
        ];
        let rows = rows.into_iter().zip((302..).step_by(26));
        let rows = rows.map(|(check, y)| (check, [32, y, 458, 22]));
        let last_row = last_row.into_iter().zip([32, 192, 352]);
        let last_row = last_row.map(|(check, x)| (check, [x, 514, 142, 22]));
        for ((label, field), rect) in rows.chain(last_row) {
            let on = *field(config);
            let action = DockAction::SetFlag(field, on);
            self.button(BS_AUTOCHECKBOX, label, rect, on, action)?;
        }
        Ok(())
    }

    fn add_actions(&mut self) -> Result<()> {
        let reimport = "Re-import Windows Taskbar Pins";
        let quit = "Restore Taskbar && Quit";
        for (label, x, action) in [
            (reimport, 16, DockAction::ReimportPins),
            (quit, 266, DockAction::Quit),
        ] {
            self.button(BS_PUSHBUTTON, label, [x, 562, 238, 34], false, action)?;
        }
        let version = concat!(
            "macOS Dock v",
            env!("CARGO_PKG_VERSION"),
            "  •  ",
            env!("DOCK_BUILD_LABEL")
        );
        self.label(version, SS_CENTER, [16, 606, 488, 20])?;
        Ok(())
    }
}

fn create_ui_font(height: i32, weight: FONT_WEIGHT) -> Owned<HFONT> {
    // SAFETY: All arguments are numbers, except the face name, which is a static NUL-terminated
    // string. Nothing else owns the new font.
    unsafe {
        Owned::new(CreateFontW(
            height,
            0,
            0,
            0,
            weight.0 as i32,
            0,
            0,
            0,
            ANSI_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            CLEARTYPE_QUALITY,
            0,
            w!("Segoe UI"),
        ))
    }
}

fn create_window(scale: f32) -> Result<HWND> {
    let title = to_wide(concat!(
        "macOS Dock Settings — v",
        env!("CARGO_PKG_VERSION")
    ));
    // SAFETY: The class name is static, `title` is a NUL-terminated local, and `settings_wndproc`
    // has the `WNDPROC` signature and lives as long as the process. `icc`, `cls` and `frame` are
    // live locals for the calls that use them, and `icc` has its true size.
    unsafe {
        let icc = INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_BAR_CLASSES,
        };
        let _ = InitCommonControlsEx(&icc);

        let hinst = GetModuleHandleW(None)?;
        let cls = WNDCLASSW {
            lpfnWndProc: Some(settings_wndproc),
            hInstance: hinst.into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: BG_BRUSH.with(|b| *b),
            lpszClassName: w!("MacosDockSettingsWindow"),
            ..Default::default()
        };
        let _ = RegisterClassW(&cls);

        let style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU;
        let mut frame = RECT {
            left: 0,
            top: 0,
            right: dp(520, scale),
            bottom: dp(636, scale),
        };
        let _ = AdjustWindowRectEx(&mut frame, style, false, WINDOW_EX_STYLE(0));
        let (width, height) = (frame.right - frame.left, frame.bottom - frame.top);

        // Center nicely on the primary monitor
        let (x, y) = primary_monitor().map_or((220, 140), |m| {
            (
                m.work.left + (m.work.width() - width) / 2,
                m.work.top + (m.work.height() - height) / 2,
            )
        });
        // Create hidden first so controls & SETTINGS are fully ready before first paint!
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            cls.lpszClassName,
            PCWSTR(title.as_ptr()),
            style,
            x,
            y,
            width,
            height,
            None,
            None,
            Some(hinst.into()),
            None,
        )
    }
}

fn create_settings(config: &mut DockConfig, light_theme: bool) -> Result<HWND> {
    let scale = primary_monitor().map_or(1.0, |m| m.scale().max(1.0));
    let hwnd = create_window(scale)?;
    set_window_attribute(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, (!light_theme).into());
    let mut settings = Settings {
        hwnd,
        scale,
        font: create_ui_font(-dp(14, scale), FW_NORMAL),
        bold_font: create_ui_font(-dp(14, scale), FW_SEMIBOLD),
        actions: Vec::new(),
        sliders: Vec::new(),
    };
    settings.add_radios(config)?;
    settings.add_sliders(config)?;
    settings.add_checks(config)?;
    settings.add_actions()?;
    SETTINGS.set(Some(settings));
    Ok(hwnd)
}

/// Opens (or brings to front) the native Dock Settings window.
pub fn open_settings_window(mut config: DockConfig, light_theme: bool) {
    let open = SETTINGS.with_borrow(|settings| settings.as_ref().map(|s| s.hwnd));
    let hwnd = match open.map_or_else(|| create_settings(&mut config, light_theme), Ok) {
        Ok(hwnd) => hwnd,
        Err(e) => {
            log::warn!("Could not open the settings window: {e}");
            return;
        }
    };
    // SAFETY: `hwnd` was created on this thread and is passed by value.
    unsafe {
        let _ = ShowWindow(hwnd, SW_SHOW);
    }
    dock_win::actions::focus_window(hwnd.0 as isize);
}
