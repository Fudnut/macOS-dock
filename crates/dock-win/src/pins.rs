//! Imports the user's pinned Windows 11 taskbar apps (shortcuts + Store/packaged apps)
//! in the exact Taskband order, read-only.

use std::path::{Path, PathBuf};

use dock_core::config::{PinnedEntry, PinnedKind};
use windows::Win32::Foundation::PROPERTYKEY;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, IPersistFile,
    STGM_READ,
};
use windows::Win32::System::Registry::{
    HKEY_CURRENT_USER, REG_BINARY, REG_VALUE_TYPE, RRF_RT_REG_BINARY, RegGetValueW,
};
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{IShellLinkW, SLGP_RAWPATH, ShellLink};
use windows::core::{GUID, Interface, PCWSTR, w};

use crate::{from_wide_slice, to_wide};

// PKEY_AppUserModel_ID = {9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3}, 5
const PKEY_APPUSERMODEL_ID: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9f4c_2855_9f79_4b39_a8d0_e1d42de1d5f3),
    pid: 5,
};

fn taskbar_pin_folder() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    let p = PathBuf::from(appdata)
        .join("Microsoft")
        .join("Internet Explorer")
        .join("Quick Launch")
        .join("User Pinned")
        .join("TaskBar");
    p.is_dir().then_some(p)
}

fn read_taskband_favorites() -> Vec<u8> {
    let subkey = to_wide(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Taskband");
    let value = to_wide("Favorites");
    let mut size = 0u32;
    let mut kind = REG_VALUE_TYPE(REG_BINARY.0);
    unsafe {
        if RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_BINARY,
            Some(&mut kind),
            None,
            Some(&mut size),
        )
        .is_err()
            || size == 0
        {
            return Vec::new();
        }
        let mut buf = vec![0u8; size as usize];
        if RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_BINARY,
            Some(&mut kind),
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
        .is_ok()
        {
            buf.truncate(size as usize);
            buf
        } else {
            Vec::new()
        }
    }
}

fn utf16_runs(bytes: &[u8]) -> Vec<String> {
    let mut runs = Vec::new();
    for align in 0..2 {
        let mut cur = Vec::new();
        let mut i = align;
        while i + 1 < bytes.len() {
            let u = u16::from_le_bytes([bytes[i], bytes[i + 1]]);
            if u >= 0x20 && !(0xD800..0xE000).contains(&u) && u < 0xFFFE {
                cur.push(u);
            } else {
                if cur.len() >= 4 {
                    runs.push(String::from_utf16_lossy(&cur));
                }
                cur.clear();
            }
            i += 2;
        }
        if cur.len() >= 4 {
            runs.push(String::from_utf16_lossy(&cur));
        }
    }
    runs
}

fn parse_taskband_records(blob: &[u8]) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < blob.len() {
        if blob[pos] != 0x00 {
            break;
        }
        let Some(len_bytes) = blob.get(pos + 1..pos + 5) else {
            break;
        };
        let len = u32::from_le_bytes([len_bytes[0], len_bytes[1], len_bytes[2], len_bytes[3]]) as usize;
        let Some(rec) = blob.get(pos + 5..pos + 5 + len) else {
            break;
        };
        out.push(utf16_runs(rec));
        pos += 5 + len;
    }
    out
}

fn find_aumid(text: &str) -> Option<String> {
    let bang = text.find('!')?;
    let (head, tail) = (&text[..bang], &text[bang + 1..]);
    let app: String = tail
        .chars()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .collect();
    if app.is_empty() {
        return None;
    }
    let head_chars: Vec<char> = head.chars().collect();
    if head_chars.len() < 15 || head_chars[head_chars.len() - 14] != '_' {
        return None;
    }
    let publisher: String = head_chars[head_chars.len() - 13..].iter().collect();
    if !publisher
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    {
        return None;
    }
    let mut start = head_chars.len() - 14;
    while start > 0
        && (head_chars[start - 1].is_ascii_alphanumeric()
            || matches!(head_chars[start - 1], '.' | '-'))
    {
        start -= 1;
    }
    if start == head_chars.len() - 14 {
        return None;
    }
    let prefix: String = head_chars[start..].iter().collect();
    Some(format!("{prefix}!{app}"))
}

#[derive(Default)]
struct LinkInfo {
    target: Option<String>,
    aumid: Option<String>,
    icon_path: Option<String>,
    icon_index: i32,
}

fn expand_env_vars(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '%' {
            let mut name = String::new();
            let mut closed = false;
            for ch in chars.by_ref() {
                if ch == '%' {
                    closed = true;
                    break;
                }
                name.push(ch);
            }
            if closed && !name.is_empty() {
                if let Ok(val) = std::env::var(&name) {
                    out.push_str(&val);
                } else {
                    out.push('%');
                    out.push_str(&name);
                    out.push('%');
                }
            } else {
                out.push('%');
                out.push_str(&name);
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn resolve_lnk(lnk_path: &Path) -> LinkInfo {
    let mut info = LinkInfo::default();
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let Ok(link): Result<IShellLinkW, _> = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
        else {
            return info;
        };
        let Ok(persist): Result<IPersistFile, _> = link.cast() else {
            return info;
        };
        let wide = to_wide(&lnk_path.to_string_lossy());
        if persist.Load(PCWSTR(wide.as_ptr()), STGM_READ).is_err() {
            return info;
        }

        let mut target_buf = [0u16; 1024];
        if link
            .GetPath(&mut target_buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)
            .is_ok()
        {
            let raw = expand_env_vars(&from_wide_slice(&target_buf));
            if !raw.is_empty() {
                info.target = Some(raw);
            }
        }

        let mut icon_buf = [0u16; 1024];
        let mut icon_idx = 0i32;
        if link.GetIconLocation(&mut icon_buf, &mut icon_idx).is_ok() {
            let raw = expand_env_vars(&from_wide_slice(&icon_buf));
            if !raw.is_empty() && !raw.starts_with(r"\\") && Path::new(&raw).exists() {
                info.icon_path = Some(raw);
                info.icon_index = icon_idx;
            }
        }

        if let Ok(store) = link.cast::<IPropertyStore>()
            && let Ok(prop) = store.GetValue(&PKEY_APPUSERMODEL_ID)
        {
            let s = prop.to_string();
            if !s.is_empty() {
                info.aumid = Some(s);
            }
        }
    }
    info
}

fn friendly_aumid_name(aumid: &str) -> String {
    let pkg = aumid.split('_').next().unwrap_or(aumid);
    let tail = pkg.rsplit('.').next().unwrap_or(pkg);
    tail.trim_start_matches("Windows").to_string()
}

/// Imports the current Windows 11 taskbar pins (shortcuts + Store apps) in Taskband order.
pub fn import_windows_taskbar_pins() -> Vec<PinnedEntry> {
    let mut lnk_files: Vec<PathBuf> = Vec::new();
    if let Some(dir) = taskbar_pin_folder()
        && let Ok(entries) = std::fs::read_dir(&dir)
    {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("lnk"))
            {
                lnk_files.push(p);
            }
        }
    }
    lnk_files.sort();

    let mut used = vec![false; lnk_files.len()];
    let mut out = Vec::new();
    let mut seen_aumids: Vec<String> = Vec::new();

    let push_lnk = |path: &Path, out: &mut Vec<PinnedEntry>, seen_aumids: &mut Vec<String>| {
        let name = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "App".into());
        let info = resolve_lnk(path);
        if info.target.is_none() && info.aumid.is_none() {
            return;
        }
        if let Some(ref target) = info.target
            && !Path::new(target).exists()
            && info.aumid.is_none()
        {
            return;
        }
        if let Some(ref a) = info.aumid {
            seen_aumids.push(a.to_ascii_lowercase());
        }
        out.push(PinnedEntry {
            id: format!("lnk:{}", path.to_string_lossy().to_ascii_lowercase()),
            name,
            kind: PinnedKind::Link {
                path: path.to_string_lossy().into_owned(),
            },
            exe: info.target.map(|t| t.to_ascii_lowercase()),
            aumid: info.aumid,
            icon_path: info.icon_path,
            icon_index: info.icon_index,
        });
    };

    // Match Taskband order first.
    let blob = read_taskband_favorites();
    for texts in parse_taskband_records(&blob) {
        let mut best_lnk: Option<(usize, usize)> = None;
        for (idx, p) in lnk_files.iter().enumerate() {
            if used[idx] {
                continue;
            }
            let Some(fname) = p.file_name().map(|s| s.to_string_lossy().to_ascii_lowercase()) else {
                continue;
            };
            if texts
                .iter()
                .any(|t| t.to_ascii_lowercase().ends_with(&fname))
                && best_lnk.is_none_or(|(_, blen)| fname.len() > blen)
            {
                best_lnk = Some((idx, fname.len()));
            }
        }
        if let Some((idx, _)) = best_lnk {
            used[idx] = true;
            push_lnk(&lnk_files[idx], &mut out, &mut seen_aumids);
            continue;
        }
        // Check for a Store/packaged app pinned by AUMID alone.
        for t in &texts {
            if let Some(aumid) = find_aumid(t) {
                let low = aumid.to_ascii_lowercase();
                if !seen_aumids.contains(&low) {
                    seen_aumids.push(low.clone());
                    let name = friendly_aumid_name(&aumid);
                    out.push(PinnedEntry {
                        id: format!("pkg:{low}"),
                        name: if name.is_empty() { aumid.clone() } else { name },
                        kind: PinnedKind::Packaged {
                            aumid: aumid.clone(),
                        },
                        exe: None,
                        aumid: Some(aumid),
                        icon_path: None,
                        icon_index: 0,
                    });
                }
                break;
            }
        }
    }

    // Append any remaining shortcuts not referenced in Taskband.
    for (idx, p) in lnk_files.iter().enumerate() {
        if !used[idx] {
            push_lnk(p, &mut out, &mut seen_aumids);
        }
    }

    // Fallback default pins if the taskbar had none (e.g., fresh Windows account).
    if out.is_empty() {
        let explorer = PathBuf::from(r"C:\Windows\explorer.exe");
        if explorer.exists() {
            out.push(PinnedEntry {
                id: "default:explorer".into(),
                name: "File Explorer".into(),
                kind: PinnedKind::Exe {
                    path: explorer.to_string_lossy().into_owned(),
                    args: String::new(),
                },
                exe: Some(explorer.to_string_lossy().to_ascii_lowercase()),
                aumid: None,
                icon_path: None,
                icon_index: 0,
            });
        }
        let notepad = PathBuf::from(r"C:\Windows\System32\notepad.exe");
        if notepad.exists() {
            out.push(PinnedEntry {
                id: "default:notepad".into(),
                name: "Notepad".into(),
                kind: PinnedKind::Exe {
                    path: notepad.to_string_lossy().into_owned(),
                    args: String::new(),
                },
                exe: Some(notepad.to_string_lossy().to_ascii_lowercase()),
                aumid: None,
                icon_path: None,
                icon_index: 0,
            });
        }
    }

    out
}

/// Helper to pin a dropped `.exe` or `.lnk` file directly onto the dock.
pub fn pinned_entry_from_file(path: &Path) -> Option<PinnedEntry> {
    if !path.exists() {
        return None;
    }
    let ext = path
        .extension()
        .map(|s| s.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let name = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "App".into());
    if ext == "lnk" {
        let info = resolve_lnk(path);
        return Some(PinnedEntry {
            id: format!("lnk:{}", path.to_string_lossy().to_ascii_lowercase()),
            name,
            kind: PinnedKind::Link {
                path: path.to_string_lossy().into_owned(),
            },
            exe: info.target.map(|t| t.to_ascii_lowercase()),
            aumid: info.aumid,
            icon_path: info.icon_path,
            icon_index: info.icon_index,
        });
    }
    if ext == "exe" {
        let s = path.to_string_lossy().into_owned();
        return Some(PinnedEntry {
            id: format!("exe:{}", s.to_ascii_lowercase()),
            name,
            kind: PinnedKind::Exe {
                path: s.clone(),
                args: String::new(),
            },
            exe: Some(s.to_ascii_lowercase()),
            aumid: None,
            icon_path: None,
            icon_index: 0,
        });
    }
    let _ = w!("unused");
    None
}
