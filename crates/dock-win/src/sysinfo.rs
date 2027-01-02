//! Live Windows 11 system state: dark/light theme, Core Audio volume & mute, network status,
//! local clock/date formatting, and Start-with-Windows registry entry.

use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_UNSUPPORTED_TYPE, SYSTEMTIME,
};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, eMultimedia, eRender};
use windows::Win32::Networking::NetworkListManager::{INetworkListManager, NetworkListManager};
use windows::Win32::System::Com::{CLSCTX_ALL, CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, REG_DWORD, REG_SZ, REG_VALUE_TYPE,
    RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegCloseKey, RegDeleteValueW, RegGetValueW, RegOpenKeyExW,
    RegSetValueExW,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::core::PCWSTR;

use crate::to_wide;

/// Live snapshot of system indicators rendered in the dock's right island / status block.
#[derive(Clone, Debug, PartialEq)]
pub struct SystemStatus {
    pub light_theme: bool,
    pub volume_percent: u8,
    pub muted: bool,
    pub online: bool,
    pub time_text: String,
    pub date_text: String,
}

impl Default for SystemStatus {
    fn default() -> Self {
        Self {
            light_theme: false,
            volume_percent: 50,
            muted: false,
            online: true,
            time_text: "12:00".into(),
            date_text: "Jan 1".into(),
        }
    }
}

/// Reads Windows 11's `SystemUsesLightTheme` registry setting.
pub fn is_system_light_theme() -> bool {
    let subkey = to_wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let value = to_wide("SystemUsesLightTheme");
    let mut data: u32 = 0;
    let mut size: u32 = size_of::<u32>() as u32;
    let mut kind = REG_VALUE_TYPE(REG_DWORD.0);
    // SAFETY: `data` is 4 bytes and `size` says 4, so Windows cannot write past it. `subkey` and
    // `value` are NUL-terminated and live until the function returns.
    unsafe {
        if RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_DWORD,
            Some(&mut kind),
            Some((&raw mut data).cast()),
            Some(&mut size),
        )
        .is_ok()
        {
            data != 0
        } else {
            false
        }
    }
}

fn default_audio_volume() -> Option<IAudioEndpointVolume> {
    // SAFETY: The class ID is a static constant. Each interface is returned with its own reference,
    // and its wrapper releases it once.
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eMultimedia)
            .ok()?;
        device.Activate(CLSCTX_ALL, None).ok()
    }
}

/// Reads current master audio volume (`0..=100`) and mute state via Windows Core Audio.
pub fn read_audio_status() -> (u8, bool) {
    let Some(vol) = default_audio_volume() else {
        return (50, false);
    };
    // SAFETY: `vol` is a live endpoint interface that this function got on this thread. Both
    // getters return their result by value through the wrapper.
    unsafe {
        let scalar = vol.GetMasterVolumeLevelScalar().unwrap_or(0.5);
        let muted = vol.GetMute().map(|b| b.as_bool()).unwrap_or(false);
        ((scalar.clamp(0.0, 1.0) * 100.0).round() as u8, muted)
    }
}

/// Adjusts master system volume by `delta_percent` (e.g., `+5` or `-5` from mouse wheel on volume icon).
pub fn step_audio_volume(delta_percent: i32) {
    let Some(vol) = default_audio_volume() else {
        return;
    };
    // SAFETY: `vol` is a live endpoint interface that this function got on this thread. The null
    // event context is optional for both setters.
    unsafe {
        let cur = vol.GetMasterVolumeLevelScalar().unwrap_or(0.5);
        let next = (cur + delta_percent as f32 / 100.0).clamp(0.0, 1.0);
        let _ = vol.SetMasterVolumeLevelScalar(next, std::ptr::null());
        if delta_percent > 0 {
            let _ = vol.SetMute(false, std::ptr::null());
        }
    }
}

/// Toggles master audio mute state.
pub fn toggle_audio_mute() {
    let Some(vol) = default_audio_volume() else {
        return;
    };
    // SAFETY: `vol` is a live endpoint interface that this function got on this thread. The null
    // event context of `SetMute` is optional.
    unsafe {
        let muted = vol.GetMute().map(|b| b.as_bool()).unwrap_or(false);
        let _ = vol.SetMute(!muted, std::ptr::null());
    }
}

/// Queries Windows Network List Manager for internet/network connectivity.
pub fn is_network_online() -> bool {
    // SAFETY: The class ID is a static constant, and `nlm` owns the returned reference until the
    // end of this block.
    unsafe {
        let Ok(nlm): Result<INetworkListManager, _> =
            CoCreateInstance(&NetworkListManager, None, CLSCTX_INPROC_SERVER)
        else {
            return true;
        };
        nlm.IsConnected().map(|v| v.as_bool()).unwrap_or(true)
    }
}

fn clock_text(now: SYSTEMTIME, clock_24h: bool) -> (String, String) {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let (hour, minute) = (now.wHour, now.wMinute);
    let time = if clock_24h {
        format!("{hour:02}:{minute:02}")
    } else {
        let period = if hour < 12 { "AM" } else { "PM" };
        format!("{}:{minute:02} {period}", (hour + 11) % 12 + 1)
    };
    let day = DAYS[now.wDayOfWeek as usize];
    let month = MONTHS[now.wMonth as usize - 1];
    (time, format!("{day} {month} {}", now.wDay))
}

#[test]
fn local_clock_formats_noon_and_midnight() {
    let mut now = SYSTEMTIME {
        wMonth: 1,
        wDay: 1,
        wMinute: 5,
        ..Default::default()
    };
    assert_eq!(
        clock_text(now, false),
        ("12:05 AM".into(), "Sun Jan 1".into())
    );
    assert_eq!(clock_text(now, true).0, "00:05");
    now.wHour = 12;
    assert_eq!(clock_text(now, false).0, "12:05 PM");
    now.wHour = 23;
    assert_eq!(clock_text(now, true).0, "23:05");
}

/// Polls a full `SystemStatus` snapshot for the dock's status/clock area.
pub fn read_system_status(clock_24h: bool) -> SystemStatus {
    // SAFETY: The wrapper gives `GetLocalTime` its own `SYSTEMTIME` to fill and returns it by
    // value.
    let (time_text, date_text) = clock_text(unsafe { GetLocalTime() }, clock_24h);
    let (volume_percent, muted) = read_audio_status();
    SystemStatus {
        light_theme: is_system_light_theme(),
        volume_percent,
        muted,
        online: is_network_online(),
        time_text,
        date_text,
    }
}

const RUN_SUBKEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE_NAME: &str = "macOS-dock";

fn startup_matches(value: &str, path: &str) -> bool {
    value.eq_ignore_ascii_case(path) || value.eq_ignore_ascii_case(&format!("\"{path}\""))
}

#[test]
fn startup_cleanup_only_matches_our_executable() {
    let path = r"C:\Apps\macos-dock.exe";
    assert!(startup_matches(r#""C:\Apps\MACOS-DOCK.exe""#, path));
    assert!(startup_matches(path, path));
    assert!(!startup_matches(r#""C:\Other\macos-dock.exe""#, path));
    assert!(!startup_matches(
        r#""C:\Apps\macos-dock.exe" --custom"#,
        path
    ));
    assert!(!startup_matches("", path));
}

/// Enables or disables automatic startup at Windows sign-in (`HKCU\...\Run`).
pub fn set_start_with_windows(enable: bool) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
    let path = exe.to_str().ok_or("Invalid startup executable path")?;
    let wide = to_wide(&format!("\"{path}\""));
    let subkey = to_wide(RUN_SUBKEY);
    let val_name = to_wide(RUN_VALUE_NAME);
    // SAFETY: `bytes` covers exactly the initialized units of `wide`, and `u8` has no alignment
    // need. `size` is the byte length of `buf`. The strings live until the function returns. `hkey`
    // is used only after a successful open and closed once.
    unsafe {
        let mut hkey = windows::Win32::System::Registry::HKEY::default();
        let access = if enable {
            KEY_SET_VALUE
        } else {
            KEY_QUERY_VALUE | KEY_SET_VALUE
        };
        let opened = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            access,
            &mut hkey,
        );
        if !enable && opened == ERROR_FILE_NOT_FOUND {
            return Ok(());
        }
        opened.ok().map_err(|e| format!("open Run key: {e}"))?;

        let result = if enable {
            let bytes = std::slice::from_raw_parts(
                wide.as_ptr().cast::<u8>(),
                wide.len() * size_of::<u16>(),
            );
            RegSetValueExW(
                hkey,
                PCWSTR(val_name.as_ptr()),
                Some(0),
                REG_SZ,
                Some(bytes),
            )
            .ok()
            .map_err(|e| format!("set Run value: {e}"))
        } else {
            // A different installation may now own the shared Run value.
            let mut buf = vec![0u16; wide.len()];
            let mut size = (buf.len() * size_of::<u16>()) as u32;
            let read = RegGetValueW(
                hkey,
                None,
                PCWSTR(val_name.as_ptr()),
                RRF_RT_REG_SZ,
                None,
                Some(buf.as_mut_ptr().cast()),
                Some(&mut size),
            );
            if matches!(
                read,
                ERROR_FILE_NOT_FOUND | ERROR_MORE_DATA | ERROR_UNSUPPORTED_TYPE
            ) {
                Ok(())
            } else if read.is_err() {
                Err(format!("read Run value: {read:?}"))
            } else if startup_matches(&crate::from_wide_slice(&buf), path) {
                RegDeleteValueW(hkey, PCWSTR(val_name.as_ptr()))
                    .ok()
                    .map_err(|e| format!("delete Run value: {e}"))
            } else {
                Ok(())
            }
        };

        let _ = RegCloseKey(hkey);
        result
    }
}
