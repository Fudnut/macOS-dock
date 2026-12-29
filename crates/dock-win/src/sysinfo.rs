//! Live Windows 11 system state: dark/light theme, Core Audio volume & mute, network status,
//! local clock/date formatting, and Start-with-Windows registry entry.

use chrono::Local;
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, eMultimedia, eRender};
use windows::Win32::Networking::NetworkListManager::{INetworkListManager, NetworkListManager};
use windows::Win32::System::Com::{
    CLSCTX_ALL, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, KEY_SET_VALUE, REG_DWORD, REG_SZ, REG_VALUE_TYPE, RRF_RT_REG_DWORD,
    RegCloseKey, RegDeleteValueW, RegGetValueW, RegOpenKeyExW, RegSetValueExW,
};
use windows::core::{PCWSTR, w};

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
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?;
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eMultimedia).ok()?;
        device.Activate(CLSCTX_ALL, None).ok()
    }
}

/// Reads current master audio volume (`0..=100`) and mute state via Windows Core Audio.
pub fn read_audio_status() -> (u8, bool) {
    let Some(vol) = default_audio_volume() else {
        return (50, false);
    };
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
    unsafe {
        let muted = vol.GetMute().map(|b| b.as_bool()).unwrap_or(false);
        let _ = vol.SetMute(!muted, std::ptr::null());
    }
}

/// Queries Windows Network List Manager for internet/network connectivity.
pub fn is_network_online() -> bool {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let Ok(nlm): Result<INetworkListManager, _> =
            CoCreateInstance(&NetworkListManager, None, CLSCTX_INPROC_SERVER)
        else {
            return true;
        };
        nlm.IsConnected().map(|v| v.as_bool()).unwrap_or(true)
    }
}

/// Polls a full `SystemStatus` snapshot for the dock's status/clock area.
pub fn read_system_status(clock_24h: bool) -> SystemStatus {
    let now = Local::now();
    let time_text = if clock_24h {
        now.format("%H:%M").to_string()
    } else {
        now.format("%-I:%M %p").to_string()
    };
    let date_text = now.format("%a %b %-d").to_string();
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

/// Enables or disables automatic startup at Windows sign-in (`HKCU\...\Run`).
pub fn set_start_with_windows(enable: bool) -> Result<(), String> {
    let subkey = to_wide(RUN_SUBKEY);
    let val_name = to_wide(RUN_VALUE_NAME);
    unsafe {
        let mut hkey = windows::Win32::System::Registry::HKEY::default();
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            Some(0),
            KEY_SET_VALUE,
            &mut hkey,
        )
        .ok()
        .map_err(|e| format!("open Run key: {e}"))?;

        let result = if enable {
            let exe = std::env::current_exe().map_err(|e| format!("current_exe: {e}"))?;
            let quoted = format!("\"{}\"", exe.display());
            let wide = to_wide(&quoted);
            let bytes =
                std::slice::from_raw_parts(wide.as_ptr().cast::<u8>(), wide.len() * size_of::<u16>());
            RegSetValueExW(hkey, PCWSTR(val_name.as_ptr()), Some(0), REG_SZ, Some(bytes))
                .ok()
                .map_err(|e| format!("set Run value: {e}"))
        } else {
            let _ = RegDeleteValueW(hkey, PCWSTR(val_name.as_ptr()));
            Ok(())
        };

        let _ = RegCloseKey(hkey);
        let _ = w!("unused");
        result
    }
}
