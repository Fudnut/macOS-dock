//! Live Windows 11 system state: dark/light theme, Core Audio volume & mute, network status,
//! local clock/date formatting, and Start-with-Windows registry entry.

use windows::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_MORE_DATA, ERROR_SUCCESS, ERROR_UNSUPPORTED_TYPE, SYSTEMTIME,
};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, eMultimedia, eRender};
use windows::Win32::Networking::NetworkListManager::{INetworkListManager, NetworkListManager};
use windows::Win32::System::Com::{CLSCTX_ALL, CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW, RegGetValueW, RegSetKeyValueW,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::core::{PCWSTR, w};

use crate::{from_wide_slice, registry_dword, to_wide};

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
fn is_system_light_theme() -> bool {
    registry_dword(
        w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
        w!("SystemUsesLightTheme"),
    )
    .is_some_and(|light| light != 0)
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
fn read_audio_status() -> (u8, bool) {
    let Some(vol) = default_audio_volume() else {
        return (50, false);
    };
    // SAFETY: `vol` is a live endpoint interface that this function got on this thread. Both
    // getters return their result by value through the wrapper.
    unsafe {
        let scalar = vol.GetMasterVolumeLevelScalar().unwrap_or(0.5);
        let muted = vol.GetMute().is_ok_and(|b| b.as_bool());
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
        let muted = vol.GetMute().is_ok_and(|b| b.as_bool());
        let _ = vol.SetMute(!muted, std::ptr::null());
    }
}

/// Queries Windows Network List Manager for internet/network connectivity.
fn is_network_online() -> bool {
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

const RUN_SUBKEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const RUN_VALUE: PCWSTR = w!("macOS-dock");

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
    let command = to_wide(&format!("\"{path}\""));
    let mut size = size_of_val(&command[..]) as u32;
    // SAFETY: `size` is the byte length of `command`, and of `current`, which has the same number
    // of units. The key and value names are static strings.
    unsafe {
        if enable {
            let data = Some(command.as_ptr().cast());
            return RegSetKeyValueW(
                HKEY_CURRENT_USER,
                RUN_SUBKEY,
                RUN_VALUE,
                REG_SZ.0,
                data,
                size,
            )
            .ok()
            .map_err(|e| format!("set Run value: {e}"));
        }
        // A different installation may now own the shared Run value.
        let mut current = vec![0u16; command.len()];
        match RegGetValueW(
            HKEY_CURRENT_USER,
            RUN_SUBKEY,
            RUN_VALUE,
            RRF_RT_REG_SZ,
            None,
            Some(current.as_mut_ptr().cast()),
            Some(&mut size),
        ) {
            ERROR_SUCCESS if startup_matches(&from_wide_slice(&current), path) => {
                RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN_SUBKEY, RUN_VALUE)
                    .ok()
                    .map_err(|e| format!("delete Run value: {e}"))
            }
            ERROR_SUCCESS | ERROR_FILE_NOT_FOUND | ERROR_MORE_DATA | ERROR_UNSUPPORTED_TYPE => {
                Ok(())
            }
            error => Err(format!("read Run value: {error:?}")),
        }
    }
}
